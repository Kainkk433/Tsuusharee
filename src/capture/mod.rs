//! Captura de tela (Windows Graphics Capture) + áudio por aplicativo (WASAPI process loopback),
//! codificação H.264/Opus e envio para as trilhas WebRTC.

pub mod convert;

#[cfg(windows)]
mod win_audio;
#[cfg(windows)]
mod win_video;

use parking_lot::RwLock;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SourceId {
    /// posição na lista de monitores
    Monitor(usize),
    /// HWND
    Window(isize),
}

#[derive(Clone, Debug)]
pub struct CaptureSource {
    pub id: SourceId,
    pub title: String,
    pub subtitle: String,
    pub pid: Option<u32>,
}

/// Um aplicativo que está tocando áudio (pode ter vários processos, ex.: navegador).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioApp {
    /// chave estável em minúsculas (nome do executável sem extensão)
    pub key: String,
    /// nome para exibir
    pub name: String,
    pub pids: Vec<u32>,
}

#[derive(Clone, Debug)]
pub struct ShareConfig {
    pub source: SourceId,
    /// 0 = resolução nativa
    pub max_height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub audio: bool,
}

#[derive(Default)]
pub struct ShareStats {
    pub fps: AtomicU32,
    pub kbps: AtomicU32,
    pub width: AtomicU32,
    pub height: AtomicU32,
    pub audio_streams: AtomicU32,
    /// a fonte foi fechada (ex.: janela fechada) ou houve erro fatal
    pub ended: AtomicBool,
}

/// Recursos que o pipeline de captura usa para entregar mídia.
#[derive(Clone)]
pub struct ShareOutputs {
    pub rt: tokio::runtime::Handle,
    pub video_track: Arc<TrackLocalStaticSample>,
    pub audio_track: Option<Arc<TrackLocalStaticSample>>,
    pub keyframe: Arc<AtomicBool>,
    /// apps mutados na transmissão por `AudioApp::key` (alterável ao vivo)
    pub muted: Arc<RwLock<HashSet<String>>>,
    pub stats: Arc<ShareStats>,
}

pub struct ShareSession {
    stop: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl ShareSession {
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl Drop for ShareSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

// ---------------------------------------------------------------- Windows

#[cfg(windows)]
pub fn list_sources() -> (Vec<CaptureSource>, Vec<CaptureSource>) {
    (win_video::list_monitors(), win_video::list_windows())
}

#[cfg(windows)]
pub fn list_audio_apps() -> Vec<AudioApp> {
    win_audio::list_audio_apps()
}

/// Chave de áudio do processo dono de uma janela (para "só o áudio deste app").
#[cfg(windows)]
pub fn window_audio_key(hwnd: isize) -> Option<String> {
    win_video::window_pid(hwnd).and_then(win_audio::process_key)
}

#[cfg(windows)]
pub fn start(cfg: ShareConfig, out: ShareOutputs) -> anyhow::Result<ShareSession> {
    let stop = Arc::new(AtomicBool::new(false));
    let mut threads = vec![win_video::start(&cfg, out.clone(), stop.clone())?];
    if cfg.audio {
        if let Some(track) = out.audio_track.clone() {
            threads.push(win_audio::start(track, out, stop.clone()));
        }
    }
    Ok(ShareSession { stop, threads })
}

#[cfg(windows)]
pub fn platform_init() {
    win_audio::raise_timer_resolution();
}

// ---------------------------------------------------------------- outros sistemas (só assistir)

#[cfg(not(windows))]
pub fn list_sources() -> (Vec<CaptureSource>, Vec<CaptureSource>) {
    (Vec::new(), Vec::new())
}

#[cfg(not(windows))]
pub fn list_audio_apps() -> Vec<AudioApp> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn window_audio_key(_hwnd: isize) -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn start(_cfg: ShareConfig, _out: ShareOutputs) -> anyhow::Result<ShareSession> {
    anyhow::bail!("compartilhar tela só é suportado no Windows 10 (2004+) / 11")
}

#[cfg(not(windows))]
pub fn platform_init() {}

pub const fn can_share() -> bool {
    cfg!(windows)
}
