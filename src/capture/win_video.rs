//! Vídeo: Windows Graphics Capture (monitor ou janela) -> BGRA -> I420 -> H.264 (openh264).

use anyhow::{anyhow, Result};
use bytes::Bytes;
use crossbeam_channel::{bounded, Receiver, RecvTimeoutError, Sender};
use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, UsageType};
use openh264::formats::YUVBuffer;
use openh264::OpenH264API;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use webrtc::media::Sample;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
use windows_capture::capture::{Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
    MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
};
use windows_capture::window::Window;

use super::convert::{bgra_to_i420, target_dims};
use super::{CaptureSource, ShareConfig, ShareOutputs, SourceId};

pub fn window_pid(hwnd: isize) -> Option<u32> {
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(HWND(hwnd as *mut c_void), Some(&mut pid));
    }
    (pid != 0).then_some(pid)
}

pub fn list_monitors() -> Vec<CaptureSource> {
    let Ok(monitors) = Monitor::enumerate() else {
        return Vec::new();
    };
    monitors
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let name = m.name().unwrap_or_else(|_| "Monitor".into());
            let w = m.width().unwrap_or(0);
            let h = m.height().unwrap_or(0);
            let hz = m.refresh_rate().unwrap_or(0);
            CaptureSource {
                id: SourceId::Monitor(i),
                title: format!("Tela {}", i + 1),
                subtitle: format!("{name} · {w}×{h} · {hz} Hz"),
                pid: None,
            }
        })
        .collect()
}

pub fn list_windows() -> Vec<CaptureSource> {
    let me = std::process::id();
    let Ok(windows) = Window::enumerate() else {
        return Vec::new();
    };
    let mut out: Vec<CaptureSource> = windows
        .iter()
        .filter_map(|w| {
            let title = w.title().ok()?.trim().to_string();
            if title.is_empty() {
                return None;
            }
            let hwnd = w.as_raw_hwnd() as isize;
            let pid = window_pid(hwnd);
            if pid == Some(me) {
                return None;
            }
            let process = w.process_name().unwrap_or_default();
            Some(CaptureSource {
                id: SourceId::Window(hwnd),
                title,
                subtitle: process,
                pid,
            })
        })
        .collect();
    out.sort_by(|a, b| a.subtitle.to_lowercase().cmp(&b.subtitle.to_lowercase()));
    out
}

struct RawFrame {
    w: u32,
    h: u32,
    data: Vec<u8>,
}

#[derive(Clone)]
struct Flags {
    tx: Sender<RawFrame>,
    recycle: Receiver<Vec<u8>>,
    min_interval: Duration,
    closed: Arc<AtomicBool>,
}

struct Handler {
    flags: Flags,
    last: Instant,
}

impl GraphicsCaptureApiHandler for Handler {
    type Flags = Flags;
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        Ok(Self {
            flags: ctx.flags,
            last: Instant::now() - Duration::from_secs(1),
        })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        _control: InternalCaptureControl,
    ) -> Result<(), Self::Error> {
        // limita FPS e descarta se o encoder ainda está ocupado (latência mínima, zero fila)
        if self.last.elapsed() < self.flags.min_interval || self.flags.tx.is_full() {
            return Ok(());
        }
        self.last = Instant::now();
        let w = frame.width();
        let h = frame.height();
        let mut buffer = frame.buffer()?;
        let pixels = buffer.as_nopadding_buffer()?;
        let mut data = self.flags.recycle.try_recv().unwrap_or_default();
        data.clear();
        data.extend_from_slice(pixels);
        let _ = self.flags.tx.try_send(RawFrame { w, h, data });
        Ok(())
    }

    fn on_closed(&mut self) -> Result<(), Self::Error> {
        self.flags.closed.store(true, Ordering::SeqCst);
        Ok(())
    }
}

fn make_encoder(cfg: &ShareConfig) -> Result<Encoder> {
    let config = EncoderConfig::new()
        .bitrate(BitRate::from_bps(cfg.bitrate_kbps.max(300) * 1000))
        .max_frame_rate(FrameRate::from_hz(cfg.fps as f32))
        .usage_type(UsageType::ScreenContentRealTime);
    Encoder::with_api_config(OpenH264API::from_source(), config)
        .map_err(|e| anyhow!("openh264: {e}"))
}

macro_rules! start_capture {
    ($item:expr, $flags:expr) => {{
        let settings = Settings::new(
            $item,
            CursorCaptureSettings::WithCursor,
            DrawBorderSettings::Default,
            SecondaryWindowSettings::Default,
            MinimumUpdateIntervalSettings::Default,
            DirtyRegionSettings::Default,
            ColorFormat::Bgra8,
            $flags,
        );
        Handler::start_free_threaded(settings)
            .map_err(|e| anyhow!("falha ao iniciar captura: {e}"))?
    }};
}

pub fn start(
    cfg: &ShareConfig,
    out: ShareOutputs,
    stop: Arc<AtomicBool>,
) -> Result<std::thread::JoinHandle<()>> {
    let (tx, rx) = bounded::<RawFrame>(1);
    let (recycle_tx, recycle_rx) = bounded::<Vec<u8>>(3);
    let closed = Arc::new(AtomicBool::new(false));
    let fps = cfg.fps.clamp(5, 144);
    let flags = Flags {
        tx,
        recycle: recycle_rx,
        // pequena folga para não perder frames por jitter do relógio
        min_interval: Duration::from_secs_f64(0.92 / fps as f64),
        closed: closed.clone(),
    };

    // valida a configuração do encoder antes de abrir a captura
    drop(make_encoder(cfg)?);

    let control = match cfg.source {
        SourceId::Monitor(idx) => {
            let monitors = Monitor::enumerate().map_err(|e| anyhow!("{e}"))?;
            let m = monitors
                .into_iter()
                .nth(idx)
                .ok_or_else(|| anyhow!("monitor não encontrado"))?;
            start_capture!(m, flags)
        }
        SourceId::Window(hwnd) => {
            let w = Window::from_raw_hwnd(hwnd as *mut c_void);
            if !w.is_valid() {
                anyhow::bail!("a janela foi fechada");
            }
            start_capture!(w, flags)
        }
    };

    let max_height = cfg.max_height;
    let enc_cfg = cfg.clone();
    let enc_out = out.clone();

    Ok(std::thread::Builder::new()
        .name("tsuushare-video".into())
        .spawn(move || {
            // o encoder nasce e vive nesta thread (não precisa ser Send)
            let encoder = match make_encoder(&enc_cfg) {
                Ok(e) => e,
                Err(e) => {
                    log::error!("{e}");
                    out.stats.ended.store(true, Ordering::SeqCst);
                    let _ = control.stop();
                    return;
                }
            };
            let mut venc = VideoEncoder {
                encoder,
                dims: (0, 0),
                frames_since_key: 0,
                key_interval: fps * 4, // keyframe periódico a cada ~4s
                last_sent: Instant::now(),
                cfg: enc_cfg,
                out: enc_out,
            };
            let mut yuv: Vec<u8> = Vec::new();
            let mut last_yuv: Option<(Vec<u8>, usize, usize)> = None;
            let mut stat_frames = 0u32;
            let mut stat_bytes = 0usize;
            let mut stat_t = Instant::now();

            while !stop.load(Ordering::Relaxed) {
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(frame) => {
                        let (dw, dh) = target_dims(frame.w, frame.h, max_height);
                        let expected = frame.w as usize * frame.h as usize * 4;
                        if frame.data.len() < expected {
                            let _ = recycle_tx.try_send(frame.data);
                            continue;
                        }
                        bgra_to_i420(
                            &frame.data,
                            frame.w as usize,
                            frame.h as usize,
                            dw,
                            dh,
                            &mut yuv,
                        );
                        let _ = recycle_tx.try_send(frame.data);
                        let data = yuv.clone();
                        last_yuv = Some((std::mem::take(&mut yuv), dw, dh));
                        if let Some(n) = venc.encode(data, dw, dh) {
                            stat_frames += 1;
                            stat_bytes += n;
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        // tela parada: WGC não entrega frames. Reenvia o último quadro quando
                        // alguém pede keyframe (novo espectador) ou a cada 1s para manter o fluxo.
                        let want_key = out.keyframe.load(Ordering::SeqCst);
                        if want_key || venc.last_sent.elapsed() > Duration::from_secs(1) {
                            if let Some((data, w, h)) = &last_yuv {
                                if let Some(n) = venc.encode(data.clone(), *w, *h) {
                                    stat_frames += 1;
                                    stat_bytes += n;
                                }
                            }
                        }
                        if closed.load(Ordering::SeqCst) {
                            out.stats.ended.store(true, Ordering::SeqCst);
                            break;
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        out.stats.ended.store(true, Ordering::SeqCst);
                        break;
                    }
                }

                let dt = stat_t.elapsed();
                if dt >= Duration::from_secs(1) {
                    let secs = dt.as_secs_f64();
                    out.stats.fps.store(
                        (stat_frames as f64 / secs).round() as u32,
                        Ordering::Relaxed,
                    );
                    out.stats.kbps.store(
                        (stat_bytes as f64 * 8.0 / 1000.0 / secs) as u32,
                        Ordering::Relaxed,
                    );
                    out.stats.width.store(venc.dims.0 as u32, Ordering::Relaxed);
                    out.stats
                        .height
                        .store(venc.dims.1 as u32, Ordering::Relaxed);
                    stat_frames = 0;
                    stat_bytes = 0;
                    stat_t = Instant::now();
                }
            }

            let _ = control.stop();
        })?)
}

struct VideoEncoder {
    encoder: Encoder,
    dims: (usize, usize),
    frames_since_key: u32,
    key_interval: u32,
    last_sent: Instant,
    cfg: ShareConfig,
    out: ShareOutputs,
}

impl VideoEncoder {
    /// Codifica um quadro I420 e envia para a trilha compartilhada. Retorna bytes enviados.
    fn encode(&mut self, data: Vec<u8>, w: usize, h: usize) -> Option<usize> {
        if self.dims != (w, h) {
            // mudança de resolução: encoder novo começa com IDR
            match make_encoder(&self.cfg) {
                Ok(e) => self.encoder = e,
                Err(e) => {
                    log::error!("{e}");
                    return None;
                }
            }
            self.dims = (w, h);
            self.frames_since_key = 0;
        }
        if self.out.keyframe.swap(false, Ordering::SeqCst)
            || self.frames_since_key >= self.key_interval
        {
            self.encoder.force_intra_frame();
            self.frames_since_key = 0;
        }
        self.frames_since_key += 1;
        let buf = YUVBuffer::from_vec(data, w, h);
        let bits = match self.encoder.encode(&buf) {
            Ok(b) => b.to_vec(),
            Err(e) => {
                log::warn!("encode: {e}");
                return None;
            }
        };
        if bits.is_empty() {
            return Some(0);
        }
        let n = bits.len();
        let elapsed = self.last_sent.elapsed().min(Duration::from_millis(1000));
        self.last_sent = Instant::now();
        let sample = Sample {
            data: Bytes::from(bits),
            duration: elapsed.max(Duration::from_millis(1)),
            ..Default::default()
        };
        let _ = self
            .out
            .rt
            .block_on(self.out.video_track.write_sample(&sample));
        Some(n)
    }
}
