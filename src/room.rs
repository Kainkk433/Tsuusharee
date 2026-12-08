//! Sessão de uma sala: presença (Realtime), sinalização WebRTC, transmitir e assistir.
//!
//! Topologia: quem transmite abre uma PeerConnection por espectador, todas alimentadas pela
//! MESMA trilha (o vídeo é codificado uma única vez).

use anyhow::Result;
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use webrtc::api::API;
use webrtc::ice_transport::ice_candidate::{RTCIceCandidate, RTCIceCandidateInit};
use webrtc::media::io::sample_builder::SampleBuilder;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest;
use webrtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use webrtc::rtp::codecs::h264::H264Packet;
use webrtc::rtp::codecs::opus::OpusPacket;
use webrtc::rtp_transceiver::rtp_codec::RTPCodecType;
use webrtc::rtp_transceiver::rtp_receiver::RTCRtpReceiver;
use webrtc::rtp_transceiver::rtp_sender::RTCRtpSender;
use webrtc::rtp_transceiver::RTCRtpTransceiver;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;
use webrtc::track::track_local::TrackLocal;
use webrtc::track::track_remote::TrackRemote;

use crate::auth::User;
use crate::capture::{self, ShareConfig, ShareOutputs, ShareSession, ShareStats};
use crate::config::Config;
use crate::playback::{self, FrameSlot, WatchStats};
use crate::realtime::{self, Channel, RtEvent};
use crate::rtc;

#[derive(Clone, Debug, Default)]
pub struct PeerInfo {
    pub client_id: String,
    pub user_id: String,
    pub name: String,
    pub avatar: Option<String>,
    pub sharing: bool,
    pub title: Option<String>,
    pub since: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum WatchState {
    #[default]
    Idle,
    Connecting,
    Live,
    Ended,
    Failed,
}

#[derive(Default)]
pub struct RoomView {
    pub connected: bool,
    pub error: Option<String>,
    pub online: Vec<PeerInfo>,
    pub sharing: bool,
    pub share_title: Option<String>,
    pub viewers: usize,
    pub watching: Option<String>,
    pub watch_state: WatchState,
    pub share_stats: Option<Arc<ShareStats>>,
    pub watch_stats: Option<Arc<WatchStats>>,
}

pub enum RoomCmd {
    StartShare(ShareConfig, String),
    StopShare,
    Watch(String),
    StopWatch,
    UpdateToken(String),
    Leave,
}

enum Internal {
    PeerGone(String),
    WatchConnected(String),
    WatchFailed(String),
    WatchTimeout(String),
}

pub struct RoomHandle {
    pub room_id: String,
    pub client_id: String,
    pub cmd: mpsc::UnboundedSender<RoomCmd>,
    pub view: Arc<Mutex<RoomView>>,
    pub frame: FrameSlot,
}

impl RoomHandle {
    pub fn send(&self, c: RoomCmd) {
        let _ = self.cmd.send(c);
    }
}

impl Drop for RoomHandle {
    fn drop(&mut self) {
        let _ = self.cmd.send(RoomCmd::Leave);
    }
}

pub struct SpawnArgs {
    pub cfg: Config,
    pub rt: tokio::runtime::Handle,
    pub api: Arc<API>,
    pub user: User,
    pub access_token: String,
    pub room_id: String,
    pub ctx: egui::Context,
    pub muted: Arc<RwLock<HashSet<String>>>,
    pub volume: Arc<AtomicU32>,
}

pub fn spawn(a: SpawnArgs) -> RoomHandle {
    let client_id = uuid::Uuid::new_v4().to_string();
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (int_tx, int_rx) = mpsc::unbounded_channel();
    let view = Arc::new(Mutex::new(RoomView::default()));
    let frame: FrameSlot = Arc::new(Mutex::new(None));

    let actor = Actor {
        cfg: a.cfg,
        rt: a.rt.clone(),
        api: a.api,
        user: a.user,
        token: a.access_token,
        room_id: a.room_id.clone(),
        client_id: client_id.clone(),
        ctx: a.ctx,
        muted: a.muted,
        volume: a.volume,
        view: view.clone(),
        frame: frame.clone(),
        chan: None,
        presence: HashMap::new(),
        share: None,
        outgoing: HashMap::new(),
        incoming: None,
        int_tx,
    };
    a.rt.spawn(actor.run(cmd_rx, int_rx));

    RoomHandle {
        room_id: a.room_id,
        client_id,
        cmd: cmd_tx,
        view,
        frame,
    }
}

struct ActiveShare {
    session: ShareSession,
    video_track: Arc<TrackLocalStaticSample>,
    audio_track: Option<Arc<TrackLocalStaticSample>>,
    keyframe: Arc<AtomicBool>,
    stats: Arc<ShareStats>,
    title: String,
    since: u64,
}

struct OutPeer {
    pc: Arc<RTCPeerConnection>,
    pending: Vec<RTCIceCandidateInit>,
    has_remote: bool,
}

struct InPeer {
    target: String,
    pc: Option<Arc<RTCPeerConnection>>,
    pending: Vec<RTCIceCandidateInit>,
    has_remote: bool,
}

struct Actor {
    cfg: Config,
    rt: tokio::runtime::Handle,
    api: Arc<API>,
    user: User,
    token: String,
    room_id: String,
    client_id: String,
    ctx: egui::Context,
    muted: Arc<RwLock<HashSet<String>>>,
    volume: Arc<AtomicU32>,
    view: Arc<Mutex<RoomView>>,
    frame: FrameSlot,
    chan: Option<Channel>,
    /// client_id -> metas (cada meta tem phx_ref)
    presence: HashMap<String, Vec<Value>>,
    share: Option<ActiveShare>,
    outgoing: HashMap<String, OutPeer>,
    incoming: Option<InPeer>,
    int_tx: mpsc::UnboundedSender<Internal>,
}

async fn recv_opt(rx: &mut Option<mpsc::UnboundedReceiver<RtEvent>>) -> Option<RtEvent> {
    match rx {
        Some(r) => r.recv().await,
        None => std::future::pending().await,
    }
}

fn now_secs() -> u64 {
    crate::auth::now_secs()
}

impl Actor {
    fn repaint(&self) {
        self.ctx.request_repaint();
    }

    fn set_error(&self, e: impl ToString) {
        self.view.lock().error = Some(e.to_string());
        self.repaint();
    }

    async fn run(
        mut self,
        mut cmd_rx: mpsc::UnboundedReceiver<RoomCmd>,
        mut int_rx: mpsc::UnboundedReceiver<Internal>,
    ) {
        let mut rt_rx: Option<mpsc::UnboundedReceiver<RtEvent>> = None;
        let mut reconnect_at = Some(tokio::time::Instant::now());
        let mut backoff = Duration::from_secs(1);
        let mut tick = tokio::time::interval(Duration::from_millis(500));

        loop {
            tokio::select! {
                _ = async {
                    match reconnect_at {
                        Some(t) => tokio::time::sleep_until(t).await,
                        None => std::future::pending().await,
                    }
                } => {
                    reconnect_at = None;
                    match realtime::join(&self.cfg, &self.token, &self.room_id, &self.client_id).await {
                        Ok((chan, rx)) => {
                            self.chan = Some(chan);
                            rt_rx = Some(rx);
                        }
                        Err(e) => {
                            self.set_error(format!("{e:#}"));
                            reconnect_at = Some(tokio::time::Instant::now() + backoff);
                            backoff = (backoff * 2).min(Duration::from_secs(20));
                        }
                    }
                }
                ev = recv_opt(&mut rt_rx) => {
                    match ev {
                        Some(RtEvent::Joined) => {
                            backoff = Duration::from_secs(1);
                            {
                                let mut v = self.view.lock();
                                v.connected = true;
                                v.error = None;
                            }
                            self.track_presence();
                            self.repaint();
                        }
                        Some(RtEvent::JoinError(e)) => {
                            self.set_error(format!("sem acesso à sala: {e}"));
                            self.view.lock().connected = false;
                            rt_rx = None;
                            self.chan = None;
                            reconnect_at = Some(tokio::time::Instant::now() + backoff);
                            backoff = (backoff * 2).min(Duration::from_secs(20));
                        }
                        Some(RtEvent::Broadcast { event, payload }) => {
                            if event == "signal" {
                                if let Err(e) = self.on_signal(payload).await {
                                    log::warn!("sinal: {e:#}");
                                }
                            }
                        }
                        Some(RtEvent::PresenceState(state)) => {
                            self.presence.clear();
                            self.apply_presence_joins(&state);
                            self.after_presence_change().await;
                        }
                        Some(RtEvent::PresenceDiff(diff)) => {
                            self.apply_presence_leaves(&diff["leaves"]);
                            self.apply_presence_joins(&diff["joins"]);
                            self.after_presence_change().await;
                        }
                        other => {
                            let reason = match other {
                                Some(RtEvent::Closed(r)) => r,
                                _ => "canal encerrado".to_string(),
                            };
                            log::warn!("realtime fechado: {reason}");
                            self.view.lock().connected = false;
                            self.repaint();
                            rt_rx = None;
                            self.chan = None;
                            reconnect_at = Some(tokio::time::Instant::now() + backoff);
                            backoff = (backoff * 2).min(Duration::from_secs(20));
                        }
                    }
                }
                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(RoomCmd::Leave) | None => {
                            self.shutdown().await;
                            return;
                        }
                        Some(c) => self.on_cmd(c).await,
                    }
                }
                Some(i) = int_rx.recv() => self.on_internal(i).await,
                _ = tick.tick() => self.on_tick().await,
            }
        }
    }

    // ------------------------------------------------------------ presença

    fn my_meta(&self) -> Value {
        json!({
            "client_id": self.client_id,
            "user_id": self.user.id,
            "name": self.user.name,
            "avatar": self.user.avatar_url,
            "sharing": self.share.is_some(),
            "title": self.share.as_ref().map(|s| s.title.clone()),
            "since": self.share.as_ref().map(|s| s.since),
        })
    }

    fn track_presence(&self) {
        if let Some(c) = &self.chan {
            c.track(self.my_meta());
        }
    }

    fn apply_presence_joins(&mut self, joins: &Value) {
        if let Some(obj) = joins.as_object() {
            for (key, v) in obj {
                if let Some(metas) = v["metas"].as_array() {
                    self.presence
                        .entry(key.clone())
                        .or_default()
                        .extend(metas.iter().cloned());
                }
            }
        }
    }

    fn apply_presence_leaves(&mut self, leaves: &Value) {
        if let Some(obj) = leaves.as_object() {
            for (key, v) in obj {
                let refs: Vec<&str> = v["metas"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|m| m["phx_ref"].as_str()).collect())
                    .unwrap_or_default();
                if let Some(list) = self.presence.get_mut(key) {
                    list.retain(|m| !refs.contains(&m["phx_ref"].as_str().unwrap_or("")));
                    if list.is_empty() {
                        self.presence.remove(key);
                    }
                }
            }
        }
    }

    async fn after_presence_change(&mut self) {
        let mut online: Vec<PeerInfo> = self
            .presence
            .iter()
            .filter_map(|(key, metas)| {
                let m = metas.last()?;
                Some(PeerInfo {
                    client_id: key.clone(),
                    user_id: m["user_id"].as_str().unwrap_or_default().to_string(),
                    name: m["name"].as_str().unwrap_or("?").to_string(),
                    avatar: m["avatar"].as_str().map(str::to_string),
                    sharing: m["sharing"].as_bool().unwrap_or(false),
                    title: m["title"].as_str().map(str::to_string),
                    since: m["since"].as_u64(),
                })
            })
            .collect();
        online.sort_by(|a, b| {
            b.sharing
                .cmp(&a.sharing)
                .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });

        // limpa peers de quem saiu
        let gone: Vec<String> = self
            .outgoing
            .keys()
            .filter(|k| !self.presence.contains_key(*k))
            .cloned()
            .collect();
        for k in gone {
            self.close_outgoing(&k).await;
        }
        let watching_gone = self.incoming.as_ref().is_some_and(|i| {
            online
                .iter()
                .find(|p| p.client_id == i.target)
                .map(|p| !p.sharing)
                .unwrap_or(true)
        });
        if watching_gone && self.view.lock().watch_state != WatchState::Connecting {
            self.end_watch(WatchState::Ended).await;
        }

        self.view.lock().online = online;
        self.repaint();
    }

    // ------------------------------------------------------------ sinalização

    fn signal(&self, to: &str, kind: &str, extra: Value) {
        if let Some(c) = &self.chan {
            let mut p = json!({ "from": self.client_id, "to": to, "kind": kind });
            if let (Some(obj), Some(ex)) = (p.as_object_mut(), extra.as_object()) {
                for (k, v) in ex {
                    obj.insert(k.clone(), v.clone());
                }
            }
            c.broadcast("signal", p);
        }
    }

    async fn on_signal(&mut self, p: Value) -> Result<()> {
        let to = p["to"].as_str().unwrap_or_default();
        if to != self.client_id && to != "*" {
            return Ok(());
        }
        let from = p["from"].as_str().unwrap_or_default().to_string();
        if from.is_empty() || from == self.client_id {
            return Ok(());
        }
        match p["kind"].as_str().unwrap_or_default() {
            // --- lado de quem transmite
            "watch" => self.on_watch_request(from).await?,
            "unwatch" => self.close_outgoing(&from).await,
            "answer" => {
                if let Some(peer) = self.outgoing.get_mut(&from) {
                    let sdp: RTCSessionDescription = serde_json::from_value(p["sdp"].clone())?;
                    peer.pc.set_remote_description(sdp).await?;
                    peer.has_remote = true;
                    for c in peer.pending.drain(..) {
                        let _ = peer.pc.add_ice_candidate(c).await;
                    }
                }
            }
            // --- lado de quem assiste
            "offer" => self.on_offer(from, p["sdp"].clone()).await?,
            "end" => {
                if self.incoming.as_ref().is_some_and(|i| i.target == from) {
                    self.end_watch(WatchState::Ended).await;
                }
            }
            "busy" => {
                if self.incoming.as_ref().is_some_and(|i| i.target == from) {
                    self.end_watch(WatchState::Failed).await;
                    self.set_error("essa pessoa não está mais transmitindo");
                }
            }
            // --- ambos
            "ice" => {
                let cand: RTCIceCandidateInit = serde_json::from_value(p["candidate"].clone())?;
                if let Some(peer) = self.outgoing.get_mut(&from) {
                    if peer.has_remote {
                        peer.pc.add_ice_candidate(cand).await?;
                    } else {
                        peer.pending.push(cand);
                    }
                } else if let Some(inc) = self.incoming.as_mut().filter(|i| i.target == from) {
                    match (&inc.pc, inc.has_remote) {
                        (Some(pc), true) => pc.add_ice_candidate(cand).await?,
                        _ => inc.pending.push(cand),
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn wire_ice(&self, pc: &Arc<RTCPeerConnection>, remote: &str) {
        let chan = self.chan.clone();
        let me = self.client_id.clone();
        let to = remote.to_string();
        pc.on_ice_candidate(Box::new(move |c: Option<RTCIceCandidate>| {
            let chan = chan.clone();
            let me = me.clone();
            let to = to.clone();
            Box::pin(async move {
                let (Some(c), Some(chan)) = (c, chan) else {
                    return;
                };
                if let Ok(init) = c.to_json() {
                    chan.broadcast(
                        "signal",
                        json!({ "from": me, "to": to, "kind": "ice", "candidate": init }),
                    );
                }
            })
        }));
    }

    async fn on_watch_request(&mut self, from: String) -> Result<()> {
        let Some(share) = &self.share else {
            self.signal(&from, "busy", json!({}));
            return Ok(());
        };
        let video = share.video_track.clone();
        let audio = share.audio_track.clone();
        let keyframe = share.keyframe.clone();

        self.close_outgoing(&from).await;
        let pc = rtc::new_peer(&self.api, &self.cfg).await?;

        let vs = pc
            .add_track(video as Arc<dyn TrackLocal + Send + Sync>)
            .await?;
        spawn_rtcp_reader(vs, Some(keyframe.clone()));
        if let Some(a) = audio {
            let s = pc.add_track(a as Arc<dyn TrackLocal + Send + Sync>).await?;
            spawn_rtcp_reader(s, None);
        }

        self.wire_ice(&pc, &from);
        let int_tx = self.int_tx.clone();
        let remote = from.clone();
        pc.on_peer_connection_state_change(Box::new(move |s: RTCPeerConnectionState| {
            if matches!(
                s,
                RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed
            ) {
                let _ = int_tx.send(Internal::PeerGone(remote.clone()));
            }
            Box::pin(async {})
        }));

        let offer = pc.create_offer(None).await?;
        pc.set_local_description(offer.clone()).await?;
        self.signal(&from, "offer", json!({ "sdp": offer }));
        self.outgoing.insert(
            from,
            OutPeer {
                pc,
                pending: Vec::new(),
                has_remote: false,
            },
        );
        keyframe.store(true, Ordering::SeqCst);
        self.view.lock().viewers = self.outgoing.len();
        self.repaint();
        Ok(())
    }

    async fn on_offer(&mut self, from: String, sdp: Value) -> Result<()> {
        let Some(inc) = self.incoming.as_ref() else {
            return Ok(());
        };
        if inc.target != from {
            return Ok(());
        }
        if let Some(old) = self.incoming.as_mut().and_then(|i| i.pc.take()) {
            let _ = old.close().await;
        }

        let pc = rtc::new_peer(&self.api, &self.cfg).await?;
        self.wire_ice(&pc, &from);

        let stats = Arc::new(WatchStats::default());
        self.view.lock().watch_stats = Some(stats.clone());

        let int_tx = self.int_tx.clone();
        let target = from.clone();
        pc.on_peer_connection_state_change(Box::new(move |s: RTCPeerConnectionState| {
            match s {
                RTCPeerConnectionState::Connected => {
                    let _ = int_tx.send(Internal::WatchConnected(target.clone()));
                }
                RTCPeerConnectionState::Failed => {
                    let _ = int_tx.send(Internal::WatchFailed(target.clone()));
                }
                _ => {}
            }
            Box::pin(async {})
        }));

        let weak = Arc::downgrade(&pc);
        let slot = self.frame.clone();
        let ctx = self.ctx.clone();
        let volume = self.volume.clone();
        pc.on_track(Box::new(
            move |track: Arc<TrackRemote>,
                  _receiver: Arc<RTCRtpReceiver>,
                  _transceiver: Arc<RTCRtpTransceiver>| {
                let weak = weak.clone();
                let slot = slot.clone();
                let ctx = ctx.clone();
                let volume = volume.clone();
                let stats = stats.clone();
                tokio::spawn(async move {
                    match track.kind() {
                        RTPCodecType::Video => read_video(track, weak, slot, ctx, stats).await,
                        RTPCodecType::Audio => read_audio(track, volume).await,
                        _ => {}
                    }
                });
                Box::pin(async {})
            },
        ));

        let offer: RTCSessionDescription = serde_json::from_value(sdp)?;
        pc.set_remote_description(offer).await?;
        let pending = self
            .incoming
            .as_mut()
            .map(|i| std::mem::take(&mut i.pending))
            .unwrap_or_default();
        for c in pending {
            let _ = pc.add_ice_candidate(c).await;
        }
        let answer = pc.create_answer(None).await?;
        pc.set_local_description(answer.clone()).await?;
        self.signal(&from, "answer", json!({ "sdp": answer }));

        if let Some(i) = self.incoming.as_mut() {
            i.pc = Some(pc);
            i.has_remote = true;
        }
        Ok(())
    }

    async fn close_outgoing(&mut self, remote: &str) {
        if let Some(p) = self.outgoing.remove(remote) {
            let _ = p.pc.close().await;
        }
        self.view.lock().viewers = self.outgoing.len();
        self.repaint();
    }

    async fn end_watch(&mut self, state: WatchState) {
        if let Some(inc) = self.incoming.take() {
            if state != WatchState::Ended {
                self.signal(&inc.target, "unwatch", json!({}));
            }
            if let Some(pc) = inc.pc {
                let _ = pc.close().await;
            }
        }
        *self.frame.lock() = None;
        {
            let mut v = self.view.lock();
            v.watch_state = state;
            if state == WatchState::Idle {
                v.watching = None;
            }
            v.watch_stats = None;
        }
        self.repaint();
    }

    // ------------------------------------------------------------ comandos

    async fn on_cmd(&mut self, c: RoomCmd) {
        match c {
            RoomCmd::StartShare(cfg, title) => {
                if let Err(e) = self.start_share(cfg, title).await {
                    self.set_error(format!("não foi possível transmitir: {e:#}"));
                }
            }
            RoomCmd::StopShare => self.stop_share().await,
            RoomCmd::Watch(target) => {
                self.end_watch(WatchState::Idle).await;
                self.incoming = Some(InPeer {
                    target: target.clone(),
                    pc: None,
                    pending: Vec::new(),
                    has_remote: false,
                });
                {
                    let mut v = self.view.lock();
                    v.watching = Some(target.clone());
                    v.watch_state = WatchState::Connecting;
                    v.error = None;
                }
                self.signal(&target, "watch", json!({}));
                let int_tx = self.int_tx.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(15)).await;
                    let _ = int_tx.send(Internal::WatchTimeout(target));
                });
                self.repaint();
            }
            RoomCmd::StopWatch => self.end_watch(WatchState::Idle).await,
            RoomCmd::UpdateToken(t) => {
                self.token = t;
                if let Some(c) = &self.chan {
                    c.set_access_token(&self.token);
                }
            }
            RoomCmd::Leave => {}
        }
    }

    async fn start_share(&mut self, cfg: ShareConfig, title: String) -> Result<()> {
        self.stop_share().await;
        let video_track = rtc::video_track();
        let audio_track = cfg.audio.then(rtc::audio_track);
        let keyframe = Arc::new(AtomicBool::new(true));
        let stats = Arc::new(ShareStats::default());
        let outputs = ShareOutputs {
            rt: self.rt.clone(),
            video_track: video_track.clone(),
            audio_track: audio_track.clone(),
            keyframe: keyframe.clone(),
            muted: self.muted.clone(),
            stats: stats.clone(),
        };
        let session = tokio::task::spawn_blocking(move || capture::start(cfg, outputs)).await??;
        self.share = Some(ActiveShare {
            session,
            video_track,
            audio_track,
            keyframe,
            stats: stats.clone(),
            title: title.clone(),
            since: now_secs(),
        });
        {
            let mut v = self.view.lock();
            v.sharing = true;
            v.share_title = Some(title);
            v.share_stats = Some(stats);
            v.viewers = 0;
            v.error = None;
        }
        self.track_presence();
        self.repaint();
        Ok(())
    }

    async fn stop_share(&mut self) {
        let Some(share) = self.share.take() else {
            return;
        };
        self.signal("*", "end", json!({}));
        let keys: Vec<String> = self.outgoing.keys().cloned().collect();
        for k in keys {
            self.close_outgoing(&k).await;
        }
        let _ = tokio::task::spawn_blocking(move || share.session.stop()).await;
        {
            let mut v = self.view.lock();
            v.sharing = false;
            v.share_title = None;
            v.share_stats = None;
            v.viewers = 0;
        }
        self.track_presence();
        self.repaint();
    }

    async fn on_internal(&mut self, i: Internal) {
        match i {
            Internal::PeerGone(remote) => self.close_outgoing(&remote).await,
            Internal::WatchConnected(t) => {
                if self.incoming.as_ref().is_some_and(|i| i.target == t) {
                    self.view.lock().watch_state = WatchState::Live;
                    self.repaint();
                }
            }
            Internal::WatchFailed(t) => {
                if self.incoming.as_ref().is_some_and(|i| i.target == t) {
                    self.end_watch(WatchState::Failed).await;
                    self.set_error("a conexão com a transmissão falhou (rede/NAT). Configure um servidor TURN se persistir.");
                }
            }
            Internal::WatchTimeout(t) => {
                let stuck = self.incoming.as_ref().is_some_and(|i| i.target == t)
                    && self.view.lock().watch_state == WatchState::Connecting;
                if stuck {
                    self.end_watch(WatchState::Failed).await;
                    self.set_error("a transmissão não respondeu");
                }
            }
        }
    }

    async fn on_tick(&mut self) {
        // fonte encerrada (janela fechada etc.)
        if self
            .share
            .as_ref()
            .is_some_and(|s| s.stats.ended.load(Ordering::SeqCst))
        {
            self.stop_share().await;
            self.set_error("a janela compartilhada foi fechada");
        }
        if self.share.is_some() || self.incoming.is_some() {
            self.repaint(); // atualiza estatísticas
        }
    }

    async fn shutdown(&mut self) {
        self.stop_share().await;
        self.end_watch(WatchState::Idle).await;
        if let Some(c) = &self.chan {
            c.leave();
        }
        self.chan = None;
    }
}

fn spawn_rtcp_reader(sender: Arc<RTCRtpSender>, keyframe: Option<Arc<AtomicBool>>) {
    tokio::spawn(async move {
        let mut buf = vec![0u8; 1500];
        while let Ok((pkts, _)) = sender.read(&mut buf).await {
            if let Some(k) = &keyframe {
                for p in pkts {
                    let any = p.as_any();
                    if any.downcast_ref::<PictureLossIndication>().is_some()
                        || any.downcast_ref::<FullIntraRequest>().is_some()
                    {
                        k.store(true, Ordering::SeqCst);
                    }
                }
            }
        }
    });
}

async fn send_pli(weak: &Weak<RTCPeerConnection>, ssrc: u32) {
    if let Some(pc) = weak.upgrade() {
        let _ = pc
            .write_rtcp(&[Box::new(PictureLossIndication {
                sender_ssrc: 0,
                media_ssrc: ssrc,
            })])
            .await;
    }
}

async fn read_video(
    track: Arc<TrackRemote>,
    weak: Weak<RTCPeerConnection>,
    slot: FrameSlot,
    ctx: egui::Context,
    stats: Arc<WatchStats>,
) {
    let need_key = Arc::new(AtomicBool::new(false));
    let tx = playback::spawn_video_decoder(slot, ctx, stats, need_key.clone());
    let ssrc = track.ssrc();
    let mut sb = SampleBuilder::new(512, H264Packet::default(), 90_000);
    send_pli(&weak, ssrc).await;
    let mut last_pli = Instant::now();

    while let Ok((pkt, _)) = track.read_rtp().await {
        sb.push(pkt);
        while let Some(s) = sb.pop() {
            if s.prev_dropped_packets > 0 {
                need_key.store(true, Ordering::SeqCst);
            }
            if tx.send(s.data.to_vec()).is_err() {
                return;
            }
        }
        if need_key.load(Ordering::SeqCst) && last_pli.elapsed() > Duration::from_millis(400) {
            need_key.store(false, Ordering::SeqCst);
            last_pli = Instant::now();
            send_pli(&weak, ssrc).await;
        }
    }
}

async fn read_audio(track: Arc<TrackRemote>, volume: Arc<AtomicU32>) {
    let tx = playback::spawn_audio_player(volume);
    let mut sb = SampleBuilder::new(64, OpusPacket, 48_000);
    while let Ok((pkt, _)) = track.read_rtp().await {
        sb.push(pkt);
        while let Some(s) = sb.pop() {
            if tx.send(s.data.to_vec()).is_err() {
                return;
            }
        }
    }
}
