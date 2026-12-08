//! Áudio por aplicativo: lista sessões de áudio, captura cada app com WASAPI process loopback
//! (Windows 10 2004+), mixa só os apps não mutados e codifica em Opus.

use anyhow::{anyhow, Result};
use bytes::Bytes;
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use wasapi::{AudioClient, Direction, SampleType, StreamMode, WaveFormat};
use webrtc::media::Sample;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;
use windows::core::{Interface, PWSTR};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Media::Audio::{
    eRender, AudioSessionStateExpired, IAudioSessionControl2, IAudioSessionManager2,
    IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

use super::{AudioApp, ShareOutputs};

const RATE: usize = 48_000;
const FRAME: usize = 960; // 20 ms
const FRAME_SAMPLES: usize = FRAME * 2; // estéreo intercalado

pub fn raise_timer_resolution() {
    // sleeps de 1 ms precisos para o relógio do mixer
    unsafe {
        windows::Win32::Media::timeBeginPeriod(1);
    }
}

fn werr<E: std::fmt::Display>(e: E) -> anyhow::Error {
    anyhow!("wasapi: {e}")
}

/// Nome do executável (sem extensão) do processo.
fn process_name(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok =
            QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        ok.ok()?;
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        let file = path.rsplit(['\\', '/']).next()?.to_string();
        Some(
            file.strip_suffix(".exe")
                .or_else(|| file.strip_suffix(".EXE"))
                .unwrap_or(&file)
                .to_string(),
        )
    }
}

pub fn process_key(pid: u32) -> Option<String> {
    process_name(pid).map(|n| n.to_lowercase())
}

fn pretty(name: &str) -> String {
    let mut c = name.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn session_pids() -> Vec<u32> {
    let me = std::process::id();
    let mut pids = Vec::new();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let res: windows::core::Result<()> = (|| {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let devices = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            for d in 0..devices.GetCount()? {
                let Ok(dev) = devices.Item(d) else { continue };
                let Ok(mgr) = dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
                    continue;
                };
                let Ok(sessions) = mgr.GetSessionEnumerator() else {
                    continue;
                };
                for i in 0..sessions.GetCount().unwrap_or(0) {
                    let Ok(ctl) = sessions.GetSession(i) else {
                        continue;
                    };
                    if ctl
                        .GetState()
                        .map(|s| s == AudioSessionStateExpired)
                        .unwrap_or(true)
                    {
                        continue;
                    }
                    let Ok(ctl2) = ctl.cast::<IAudioSessionControl2>() else {
                        continue;
                    };
                    let pid = ctl2.GetProcessId().unwrap_or(0);
                    if pid != 0 && pid != me && !pids.contains(&pid) {
                        pids.push(pid);
                    }
                }
            }
            Ok(())
        })();
        if let Err(e) = res {
            log::warn!("sessões de áudio: {e}");
        }
    }
    pids
}

/// Apps com sessão de áudio ativa, agrupados por executável.
pub fn list_audio_apps() -> Vec<AudioApp> {
    let mut apps: Vec<AudioApp> = Vec::new();
    for pid in session_pids() {
        let Some(name) = process_name(pid) else {
            continue;
        };
        let key = name.to_lowercase();
        if let Some(a) = apps.iter_mut().find(|a| a.key == key) {
            a.pids.push(pid);
        } else {
            apps.push(AudioApp {
                key,
                name: pretty(&name),
                pids: vec![pid],
            });
        }
    }
    apps.sort_by(|a, b| a.key.cmp(&b.key));
    apps
}

struct AppCapture {
    buf: Arc<Mutex<VecDeque<f32>>>,
    stop: Arc<AtomicBool>,
    dead: Arc<AtomicBool>,
}

impl Drop for AppCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn spawn_app_capture(pid: u32) -> AppCapture {
    let buf = Arc::new(Mutex::new(VecDeque::with_capacity(RATE)));
    let stop = Arc::new(AtomicBool::new(false));
    let dead = Arc::new(AtomicBool::new(false));
    let (b, s, d) = (buf.clone(), stop.clone(), dead.clone());
    let _ = std::thread::Builder::new()
        .name(format!("tsuushare-audio-{pid}"))
        .spawn(move || {
            if let Err(e) = capture_loop(pid, &b, &s) {
                log::warn!("captura de áudio do pid {pid}: {e}");
            }
            d.store(true, Ordering::SeqCst);
        });
    AppCapture { buf, stop, dead }
}

fn capture_loop(pid: u32, out: &Mutex<VecDeque<f32>>, stop: &AtomicBool) -> Result<()> {
    let _ = wasapi::initialize_mta();
    let mut client = AudioClient::new_application_loopback_client(pid, true).map_err(werr)?;
    let fmt = WaveFormat::new(32, 32, &SampleType::Float, RATE, 2, None);
    let mode = StreamMode::EventsShared {
        autoconvert: true,
        buffer_duration_hns: 200_000,
    };
    client
        .initialize_client(&fmt, &Direction::Capture, &mode)
        .map_err(werr)?;
    let event = client.set_get_eventhandle().map_err(werr)?;
    let capture = client.get_audiocaptureclient().map_err(werr)?;
    client.start_stream().map_err(werr)?;

    let mut raw: VecDeque<u8> = VecDeque::with_capacity(RATE * 8);
    while !stop.load(Ordering::Relaxed) {
        if event.wait_for_event(200).is_err() {
            continue; // app em silêncio
        }
        capture.read_from_device_to_deque(&mut raw).map_err(werr)?;
        let n = raw.len() / 4 * 4;
        if n == 0 {
            continue;
        }
        {
            let bytes = raw.make_contiguous();
            let mut q = out.lock();
            q.extend(
                bytes[..n]
                    .chunks_exact(4)
                    .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])),
            );
            // nunca acumular mais que ~150 ms (latência)
            let max = FRAME_SAMPLES * 8;
            if q.len() > max {
                let extra = q.len() - FRAME_SAMPLES * 2;
                q.drain(..extra);
            }
        }
        raw.drain(..n);
    }
    let _ = client.stop_stream();
    Ok(())
}

/// Thread do mixer: mantém uma captura por processo não mutado, mixa a cada 20 ms e envia Opus.
pub fn start(
    track: Arc<TrackLocalStaticSample>,
    out: ShareOutputs,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("tsuushare-mixer".into())
        .spawn(move || {
            let _ = wasapi::initialize_mta();
            let mut enc = match opus::Encoder::new(
                RATE as u32,
                opus::Channels::Stereo,
                opus::Application::Audio,
            ) {
                Ok(e) => e,
                Err(e) => {
                    log::error!("opus: {e}");
                    return;
                }
            };
            let _ = enc.set_bitrate(opus::Bitrate::Bits(128_000));

            let mut caps: HashMap<u32, AppCapture> = HashMap::new();
            let mut mix = vec![0f32; FRAME_SAMPLES];
            let mut packet = vec![0u8; 4000];
            let period = Duration::from_millis(20);
            let mut next = Instant::now() + period;
            let mut next_reconcile = Instant::now();

            while !stop.load(Ordering::Relaxed) {
                let now = Instant::now();
                if now >= next_reconcile {
                    reconcile(&mut caps, &out);
                    next_reconcile = now + Duration::from_millis(1000);
                }
                if now < next {
                    std::thread::sleep((next - now).min(Duration::from_millis(2)));
                    continue;
                }
                next += period;
                if now > next + Duration::from_millis(200) {
                    next = now + period; // atrasou demais (máquina travou): ressincroniza
                }

                mix.fill(0.0);
                for cap in caps.values() {
                    let mut q = cap.buf.lock();
                    if q.len() >= FRAME_SAMPLES {
                        for (m, s) in mix.iter_mut().zip(q.drain(..FRAME_SAMPLES)) {
                            *m += s;
                        }
                    }
                }
                for m in mix.iter_mut() {
                    // soft clip
                    *m = if m.abs() <= 0.9 {
                        *m
                    } else {
                        m.signum() * (0.9 + 0.1 * ((m.abs() - 0.9) / 0.1).tanh())
                    };
                }
                let n = match enc.encode_float(&mix, &mut packet) {
                    Ok(n) => n,
                    Err(e) => {
                        log::warn!("opus encode: {e}");
                        continue;
                    }
                };
                let sample = Sample {
                    data: Bytes::copy_from_slice(&packet[..n]),
                    duration: period,
                    ..Default::default()
                };
                let _ = out.rt.block_on(track.write_sample(&sample));
            }
            caps.clear();
        })
        .expect("thread do mixer")
}

fn reconcile(caps: &mut HashMap<u32, AppCapture>, out: &ShareOutputs) {
    let apps = list_audio_apps();
    let desired: Vec<u32> = {
        let muted = out.muted.read();
        apps.iter()
            .filter(|a| !muted.contains(&a.key))
            .flat_map(|a| a.pids.iter().copied())
            .collect()
    };
    caps.retain(|pid, c| desired.contains(pid) && !c.dead.load(Ordering::SeqCst));
    for pid in desired {
        caps.entry(pid).or_insert_with(|| spawn_app_capture(pid));
    }
    out.stats
        .audio_streams
        .store(caps.len() as u32, Ordering::Relaxed);
}
