//! Lado de quem assiste: decodificação H.264 -> textura egui e Opus -> saída de áudio (cpal).

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam_channel::{unbounded, Receiver, Sender};
use egui::{Color32, ColorImage};
use openh264::formats::YUVSource;
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Último quadro decodificado, pronto para virar textura (a UI faz `take()`).
pub type FrameSlot = Arc<Mutex<Option<ColorImage>>>;

#[derive(Default)]
pub struct WatchStats {
    pub fps: AtomicU32,
    pub width: AtomicU32,
    pub height: AtomicU32,
    pub kbps: AtomicU32,
}

/// Inicia a thread do decodificador de vídeo. Envie access units Annex-B pelo `Sender`.
/// `need_keyframe` é ligado quando o decoder perde sincronia (o leitor RTP manda um PLI).
pub fn spawn_video_decoder(
    slot: FrameSlot,
    ctx: egui::Context,
    stats: Arc<WatchStats>,
    need_keyframe: Arc<AtomicBool>,
) -> Sender<Vec<u8>> {
    let (tx, rx): (Sender<Vec<u8>>, Receiver<Vec<u8>>) = unbounded();
    let _ = std::thread::Builder::new()
        .name("tsuushare-decoder".into())
        .spawn(move || {
            let mut decoder = match openh264::decoder::Decoder::new() {
                Ok(d) => d,
                Err(e) => {
                    log::error!("openh264 decoder: {e}");
                    return;
                }
            };
            let mut frames = 0u32;
            let mut bytes = 0usize;
            let mut t = Instant::now();
            while let Ok(mut au) = rx.recv() {
                // se a UI/rede atrasou, pula direto para o mais recente que ainda decodifica
                // (H.264 precisa de todos os quadros; só descartamos se houver keyframe à frente)
                bytes += au.len();
                while let Ok(next) = rx.try_recv() {
                    bytes += next.len();
                    if contains_idr(&next) {
                        au = next;
                    } else {
                        let _ = decode_one(&mut decoder, &au, &slot, &need_keyframe, &stats, false);
                        au = next;
                    }
                }
                if decode_one(&mut decoder, &au, &slot, &need_keyframe, &stats, true) {
                    frames += 1;
                    ctx.request_repaint();
                }
                let dt = t.elapsed();
                if dt >= Duration::from_secs(1) {
                    stats.fps.store(
                        (frames as f64 / dt.as_secs_f64()).round() as u32,
                        Ordering::Relaxed,
                    );
                    stats.kbps.store(
                        (bytes as f64 * 8.0 / 1000.0 / dt.as_secs_f64()) as u32,
                        Ordering::Relaxed,
                    );
                    frames = 0;
                    bytes = 0;
                    t = Instant::now();
                }
            }
        });
    tx
}

/// Procura NAL IDR (tipo 5) num access unit Annex-B.
fn contains_idr(au: &[u8]) -> bool {
    let mut i = 0;
    while i + 3 < au.len() {
        if au[i] == 0 && au[i + 1] == 0 && au[i + 2] == 1 {
            if au[i + 3] & 0x1f == 5 {
                return true;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    false
}

fn decode_one(
    decoder: &mut openh264::decoder::Decoder,
    au: &[u8],
    slot: &FrameSlot,
    need_keyframe: &AtomicBool,
    stats: &WatchStats,
    present: bool,
) -> bool {
    match decoder.decode(au) {
        Ok(Some(yuv)) => {
            if !present {
                return false;
            }
            let (w, h) = yuv.dimensions();
            let mut img = ColorImage::new([w, h], Color32::BLACK);
            let bytes: &mut [u8] = bytemuck::cast_slice_mut(&mut img.pixels);
            yuv.write_rgba8(bytes);
            stats.width.store(w as u32, Ordering::Relaxed);
            stats.height.store(h as u32, Ordering::Relaxed);
            *slot.lock() = Some(img);
            true
        }
        Ok(None) => false,
        Err(e) => {
            log::debug!("decode: {e}");
            need_keyframe.store(true, Ordering::SeqCst);
            false
        }
    }
}

// ------------------------------------------------------------------ áudio

const IN_RATE: f64 = 48_000.0;

/// Inicia a thread de áudio: recebe pacotes Opus, decodifica e toca no dispositivo padrão.
/// `volume` é f32 em bits (0.0..=2.0).
pub fn spawn_audio_player(volume: Arc<AtomicU32>) -> Sender<Vec<u8>> {
    let (tx, rx): (Sender<Vec<u8>>, Receiver<Vec<u8>>) = unbounded();
    let _ = std::thread::Builder::new()
        .name("tsuushare-audio-out".into())
        .spawn(move || {
            if let Err(e) = audio_thread(rx, volume) {
                log::error!("áudio: {e}");
            }
        });
    tx
}

fn audio_thread(rx: Receiver<Vec<u8>>, volume: Arc<AtomicU32>) -> anyhow::Result<()> {
    let ring: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::with_capacity(48_000)));
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| anyhow::anyhow!("sem dispositivo de saída"))?;
    let supported = device.default_output_config()?;
    let format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();

    let stream = match format {
        cpal::SampleFormat::F32 => build_stream::<f32>(&device, &config, ring.clone(), volume)?,
        cpal::SampleFormat::I16 => build_stream::<i16>(&device, &config, ring.clone(), volume)?,
        cpal::SampleFormat::U16 => build_stream::<u16>(&device, &config, ring.clone(), volume)?,
        other => anyhow::bail!("formato de áudio não suportado: {other:?}"),
    };
    stream.play()?;

    let mut decoder = opus::Decoder::new(48_000, opus::Channels::Stereo)?;
    let mut pcm = vec![0f32; 5760 * 2];
    while let Ok(pkt) = rx.recv() {
        let n = match decoder.decode_float(&pkt, &mut pcm, false) {
            Ok(n) => n,
            Err(_) => continue,
        };
        let mut q = ring.lock();
        q.extend(&pcm[..n * 2]);
        // limita latência a ~250 ms
        let max = 48_000 / 4 * 2;
        if q.len() > max {
            let extra = q.len() - 48_000 / 16 * 2;
            q.drain(..extra);
        }
    }
    drop(stream);
    Ok(())
}

fn build_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    ring: Arc<Mutex<VecDeque<f32>>>,
    volume: Arc<AtomicU32>,
) -> anyhow::Result<cpal::Stream>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    let out_ch = config.channels as usize;
    let step = IN_RATE / config.sample_rate.0 as f64;
    let mut pos = 0.0f64;
    let mut primed = false;
    let prebuffer = 48_000 / 25 * 2; // 40 ms

    let stream = device.build_output_stream(
        config,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
            let vol = f32::from_bits(volume.load(Ordering::Relaxed));
            let mut q = ring.lock();
            if !primed {
                if q.len() < prebuffer {
                    for s in data.iter_mut() {
                        *s = T::from_sample(0.0);
                    }
                    return;
                }
                primed = true;
            }
            for frame in data.chunks_mut(out_ch) {
                let i = pos as usize;
                if (i + 1) * 2 + 1 >= q.len() {
                    // underrun: silêncio e volta a acumular
                    primed = false;
                    for s in frame.iter_mut() {
                        *s = T::from_sample(0.0);
                    }
                    continue;
                }
                let f = (pos - i as f64) as f32;
                let l = q[i * 2] * (1.0 - f) + q[(i + 1) * 2] * f;
                let r = q[i * 2 + 1] * (1.0 - f) + q[(i + 1) * 2 + 1] * f;
                let (l, r) = ((l * vol).clamp(-1.0, 1.0), (r * vol).clamp(-1.0, 1.0));
                for (c, s) in frame.iter_mut().enumerate() {
                    let v = match (out_ch, c) {
                        (1, _) => (l + r) * 0.5,
                        (_, 0) => l,
                        (_, 1) => r,
                        _ => 0.0,
                    };
                    *s = T::from_sample(v);
                }
                pos += step;
            }
            let consumed = pos as usize;
            let consumed = consumed.min(q.len() / 2);
            q.drain(..consumed * 2);
            pos -= consumed as f64;
        },
        |e| log::warn!("stream de áudio: {e}"),
        None,
    )?;
    Ok(stream)
}
