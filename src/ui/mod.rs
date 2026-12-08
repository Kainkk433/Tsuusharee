//! Aplicativo egui (estilo Discord).

mod theme;

use egui::{
    pos2, vec2, Align, Align2, Color32, ColorImage, CornerRadius, FontId, Layout, Rect, RichText,
    Sense, TextureHandle, TextureOptions,
};
use parking_lot::{Mutex, RwLock};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::api::{Api, Member, Room};
use crate::auth::{self, Session};
use crate::capture::{self, AudioApp, CaptureSource, ShareConfig, SourceId};
use crate::config::Config;
use crate::room::{self, PeerInfo, RoomCmd, RoomHandle, WatchState};
use theme::*;

enum UiEvent {
    LoggedIn(Session),
    LoginFailed(String),
    SessionRefreshed(Session),
    SessionExpired,
    Rooms(Vec<Room>),
    RoomAdded(Room),
    RoomRemoved(String),
    Members(String, Vec<Member>),
    TokenChanged(String, String),
    Avatar(String, Option<ColorImage>),
    Sources(Vec<CaptureSource>, Vec<CaptureSource>),
    Toast(String, bool),
}

enum Modal {
    AddRoom,
    Invite(String),
    DeleteRoom(String),
    LeaveRoom(String),
    Share,
}

#[derive(PartialEq, Clone, Copy)]
enum ShareTab {
    Apps,
    Screens,
}

const RES_LABELS: [&str; 4] = ["720p", "1080p", "1440p", "Nativa"];
const RES_HEIGHTS: [u32; 4] = [720, 1080, 1440, 0];
const RES_KBPS: [u32; 4] = [2_500, 5_000, 9_000, 12_000];
const FPS_LABELS: [&str; 3] = ["15 FPS", "30 FPS", "60 FPS"];
const FPS_VALUES: [u32; 3] = [15, 30, 60];

struct SharePicker {
    tab: ShareTab,
    monitors: Vec<CaptureSource>,
    windows: Vec<CaptureSource>,
    loading: bool,
    selected: Option<SourceId>,
    res: usize,
    fps: usize,
    audio: bool,
}

enum AvatarState {
    Loading,
    Ready(TextureHandle),
    Failed,
}

struct Toast {
    text: String,
    error: bool,
    at: Instant,
}

pub struct App {
    cfg: Config,
    rt: tokio::runtime::Runtime,
    rtc_api: Arc<webrtc::api::API>,
    tx: Sender<UiEvent>,
    rx: Receiver<UiEvent>,
    ctx: egui::Context,

    session: Option<Session>,
    login_busy: bool,
    login_error: Option<String>,
    refreshing: bool,
    last_refresh_check: Instant,

    rooms: Vec<Room>,
    rooms_loaded: bool,
    selected: Option<String>,
    members: HashMap<String, Vec<Member>>,
    room: Option<RoomHandle>,

    modal: Option<Modal>,
    new_room_name: String,
    join_token: String,
    busy: bool,

    share: SharePicker,
    muted: Arc<RwLock<HashSet<String>>>,
    audio_apps: Arc<Mutex<Vec<AudioApp>>>,
    volume: Arc<AtomicU32>,
    volume_ui: f32,

    video_tex: Option<TextureHandle>,
    avatars: HashMap<String, AvatarState>,
    toasts: Vec<Toast>,
    fullscreen: bool,
    last_mouse_move: Instant,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::apply(&cc.egui_ctx);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .thread_name("tsuushare-rt")
            .build()
            .expect("runtime tokio");
        let rtc_api = rt
            .block_on(async { crate::rtc::build_api() })
            .expect("webrtc api");
        let (tx, rx) = channel();
        let audio_apps = Arc::new(Mutex::new(Vec::new()));
        spawn_audio_app_poller(audio_apps.clone(), cc.egui_ctx.clone());

        let mut app = Self {
            cfg: Config::load(),
            rt,
            rtc_api,
            tx,
            rx,
            ctx: cc.egui_ctx.clone(),
            session: None,
            login_busy: false,
            login_error: None,
            refreshing: false,
            last_refresh_check: Instant::now(),
            rooms: Vec::new(),
            rooms_loaded: false,
            selected: None,
            members: HashMap::new(),
            room: None,
            modal: None,
            new_room_name: String::new(),
            join_token: String::new(),
            busy: false,
            share: SharePicker {
                tab: ShareTab::Apps,
                monitors: Vec::new(),
                windows: Vec::new(),
                loading: false,
                selected: None,
                res: 1,
                fps: 2,
                audio: true,
            },
            muted: Arc::new(RwLock::new(HashSet::new())),
            audio_apps,
            volume: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            volume_ui: 1.0,
            video_tex: None,
            avatars: HashMap::new(),
            toasts: Vec::new(),
            fullscreen: false,
            last_mouse_move: Instant::now(),
        };

        // sessão salva -> renova e entra direto
        if let Some(saved) = auth::load_saved() {
            app.login_busy = true;
            let cfg = app.cfg.clone();
            let tx = app.tx.clone();
            let ctx = app.ctx.clone();
            app.rt.spawn(async move {
                let ev = match auth::refresh(&cfg, &saved.refresh_token).await {
                    Ok(s) => UiEvent::LoggedIn(s),
                    Err(_) => {
                        auth::clear_saved();
                        UiEvent::LoginFailed(String::new())
                    }
                };
                let _ = tx.send(ev);
                ctx.request_repaint();
            });
        }
        app
    }

    // ------------------------------------------------------------------ helpers async

    fn spawn<F>(&self, fut: F)
    where
        F: std::future::Future<Output = UiEvent> + Send + 'static,
    {
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        self.rt.spawn(async move {
            let ev = fut.await;
            let _ = tx.send(ev);
            ctx.request_repaint();
        });
    }

    fn api(&self) -> Option<Api> {
        self.session
            .as_ref()
            .map(|s| Api::new(self.cfg.clone(), s.access_token.clone()))
    }

    fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.toasts.push(Toast {
            text: text.into(),
            error,
            at: Instant::now(),
        });
    }

    fn load_rooms(&self) {
        let Some(api) = self.api() else { return };
        self.spawn(async move {
            match api.list_rooms().await {
                Ok(r) => UiEvent::Rooms(r),
                Err(e) => UiEvent::Toast(format!("Erro ao carregar salas: {e}"), true),
            }
        });
    }

    fn load_members(&self, room_id: &str) {
        let Some(api) = self.api() else { return };
        let id = room_id.to_string();
        self.spawn(async move {
            match api.members(&id).await {
                Ok(m) => UiEvent::Members(id, m),
                Err(e) => UiEvent::Toast(format!("Erro ao carregar membros: {e}"), true),
            }
        });
    }

    fn avatar_tex(&mut self, url: Option<&str>) -> Option<TextureHandle> {
        let url = url?;
        match self.avatars.get(url) {
            Some(AvatarState::Ready(t)) => return Some(t.clone()),
            Some(_) => return None,
            None => {}
        }
        self.avatars.insert(url.to_string(), AvatarState::Loading);
        let u = url.to_string();
        self.spawn(async move {
            let img = async {
                let bytes = reqwest::get(&u).await.ok()?.bytes().await.ok()?;
                let img = image::load_from_memory(&bytes)
                    .ok()?
                    .thumbnail(96, 96)
                    .to_rgba8();
                let (w, h) = img.dimensions();
                Some(ColorImage::from_rgba_unmultiplied(
                    [w as usize, h as usize],
                    img.as_raw(),
                ))
            }
            .await;
            UiEvent::Avatar(u, img)
        });
        None
    }

    fn select_room(&mut self, id: Option<String>) {
        if self.selected == id && self.room.is_some() {
            return;
        }
        self.room = None; // Drop -> Leave
        self.video_tex = None;
        self.selected = id.clone();
        self.set_fullscreen(false);
        if let (Some(id), Some(s)) = (id, self.session.as_ref()) {
            self.room = Some(room::spawn(room::SpawnArgs {
                cfg: self.cfg.clone(),
                rt: self.rt.handle().clone(),
                api: self.rtc_api.clone(),
                user: s.user.clone(),
                access_token: s.access_token.clone(),
                room_id: id.clone(),
                ctx: self.ctx.clone(),
                muted: self.muted.clone(),
                volume: self.volume.clone(),
            }));
            self.load_members(&id);
        }
    }

    fn set_fullscreen(&mut self, on: bool) {
        if self.fullscreen != on {
            self.fullscreen = on;
            self.ctx
                .send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
        }
    }

    fn open_share_modal(&mut self) {
        self.modal = Some(Modal::Share);
        self.share.loading = true;
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let (m, w) = capture::list_sources();
            let _ = tx.send(UiEvent::Sources(m, w));
            ctx.request_repaint();
        });
    }

    fn logout(&mut self) {
        self.room = None;
        self.rooms.clear();
        self.rooms_loaded = false;
        self.selected = None;
        self.members.clear();
        if let Some(s) = self.session.take() {
            let cfg = self.cfg.clone();
            self.rt
                .spawn(async move { auth::logout(&cfg, &s.access_token).await });
        } else {
            auth::clear_saved();
        }
    }

    // ------------------------------------------------------------------ eventos

    fn process_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                UiEvent::LoggedIn(s) => {
                    self.login_busy = false;
                    self.login_error = None;
                    self.session = Some(s);
                    self.load_rooms();
                }
                UiEvent::LoginFailed(e) => {
                    self.login_busy = false;
                    self.login_error = (!e.is_empty()).then_some(e);
                }
                UiEvent::SessionRefreshed(s) => {
                    self.refreshing = false;
                    if let Some(r) = &self.room {
                        r.send(RoomCmd::UpdateToken(s.access_token.clone()));
                    }
                    self.session = Some(s);
                }
                UiEvent::SessionExpired => {
                    self.refreshing = false;
                    self.toast("Sua sessão expirou. Entre novamente.", true);
                    self.logout();
                }
                UiEvent::Rooms(rooms) => {
                    self.rooms = rooms;
                    self.rooms_loaded = true;
                    let keep = self
                        .selected
                        .as_ref()
                        .filter(|id| self.rooms.iter().any(|r| &r.id == *id))
                        .cloned();
                    let target = keep.or_else(|| self.rooms.first().map(|r| r.id.clone()));
                    self.select_room(target);
                }
                UiEvent::RoomAdded(room) => {
                    self.busy = false;
                    self.modal = None;
                    self.new_room_name.clear();
                    self.join_token.clear();
                    let id = room.id.clone();
                    if let Some(r) = self.rooms.iter_mut().find(|r| r.id == id) {
                        *r = room;
                    } else {
                        self.rooms.push(room);
                    }
                    self.select_room(Some(id));
                }
                UiEvent::RoomRemoved(id) => {
                    self.busy = false;
                    self.modal = None;
                    self.rooms.retain(|r| r.id != id);
                    self.members.remove(&id);
                    if self.selected.as_deref() == Some(id.as_str()) {
                        let next = self.rooms.first().map(|r| r.id.clone());
                        self.room = None;
                        self.selected = None;
                        self.select_room(next);
                    }
                }
                UiEvent::Members(id, m) => {
                    self.members.insert(id, m);
                }
                UiEvent::TokenChanged(id, token) => {
                    self.busy = false;
                    if let Some(r) = self.rooms.iter_mut().find(|r| r.id == id) {
                        r.invite_token = token;
                    }
                    self.toast(
                        "Novo convite gerado — o anterior deixou de funcionar.",
                        false,
                    );
                }
                UiEvent::Avatar(url, img) => {
                    let state = match img {
                        Some(img) => AvatarState::Ready(self.ctx.load_texture(
                            format!("avatar:{url}"),
                            img,
                            TextureOptions::LINEAR,
                        )),
                        None => AvatarState::Failed,
                    };
                    self.avatars.insert(url, state);
                }
                UiEvent::Sources(m, w) => {
                    self.share.loading = false;
                    let still_valid = self
                        .share
                        .selected
                        .as_ref()
                        .is_some_and(|s| m.iter().chain(w.iter()).any(|c| &c.id == s));
                    if !still_valid {
                        self.share.selected = None;
                    }
                    self.share.monitors = m;
                    self.share.windows = w;
                }
                UiEvent::Toast(t, err) => {
                    self.busy = false;
                    self.toast(t, err);
                }
            }
        }
    }

    fn maybe_refresh_token(&mut self) {
        if self.refreshing || self.last_refresh_check.elapsed() < Duration::from_secs(20) {
            return;
        }
        self.last_refresh_check = Instant::now();
        let Some(s) = &self.session else { return };
        if !s.needs_refresh() {
            return;
        }
        self.refreshing = true;
        let cfg = self.cfg.clone();
        let rt = s.refresh_token.clone();
        self.spawn(async move {
            match auth::refresh(&cfg, &rt).await {
                Ok(s) => UiEvent::SessionRefreshed(s),
                Err(e) => {
                    let msg = e.to_string();
                    if msg.contains("400") || msg.contains("401") {
                        UiEvent::SessionExpired
                    } else {
                        UiEvent::Toast(format!("Falha ao renovar sessão: {msg}"), true)
                    }
                }
            }
        });
    }

    // ------------------------------------------------------------------ telas

    fn login_screen(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(egui::Frame::default().fill(RAIL))
            .show(ctx, |ui| {
                // fundo com "blobs" suaves
                let r = ui.max_rect();
                let p = ui.painter();
                p.circle_filled(
                    r.left_top() + vec2(r.width() * 0.15, r.height() * 0.2),
                    r.height() * 0.45,
                    BLURPLE.gamma_multiply(0.18),
                );
                p.circle_filled(
                    r.right_bottom() - vec2(r.width() * 0.1, r.height() * 0.15),
                    r.height() * 0.5,
                    Color32::from_rgb(0xeb, 0x45, 0x9e).gamma_multiply(0.10),
                );

                let card = Rect::from_center_size(r.center(), vec2(480.0, 360.0));
                ui.scope_builder(egui::UiBuilder::new().max_rect(card), |ui| {
                    egui::Frame::default()
                        .fill(MAIN)
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(egui::Margin::same(32))
                        .shadow(egui::Shadow {
                            offset: [0, 8],
                            blur: 24,
                            spread: 0,
                            color: Color32::from_black_alpha(90),
                        })
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new("TsuuShare").size(30.0).strong().color(TEXT),
                                );
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(
                                        "Compartilhe sua tela com seus amigos, em salas.",
                                    )
                                    .color(MUTED),
                                );
                                ui.add_space(36.0);

                                let resp = google_button(ui, self.login_busy);
                                if resp.clicked() && !self.login_busy {
                                    self.login_busy = true;
                                    self.login_error = None;
                                    let cfg = self.cfg.clone();
                                    self.spawn(async move {
                                        match auth::login_google(&cfg).await {
                                            Ok(s) => UiEvent::LoggedIn(s),
                                            Err(e) => UiEvent::LoginFailed(format!("{e:#}")),
                                        }
                                    });
                                }
                                ui.add_space(14.0);
                                if self.login_busy {
                                    ui.horizontal(|ui| {
                                        ui.add_space(ui.available_width() / 2.0 - 110.0);
                                        ui.spinner();
                                        ui.label(
                                            RichText::new("Conclua o login no navegador…")
                                                .color(MUTED),
                                        );
                                    });
                                } else if let Some(e) = &self.login_error {
                                    ui.label(RichText::new(e).color(RED).size(13.0));
                                }
                                ui.add_space(20.0);
                                ui.label(
                                    RichText::new(
                                        "Ao entrar você usa sua conta Google via Supabase Auth.",
                                    )
                                    .size(12.0)
                                    .color(MUTED),
                                );
                            });
                        });
                });
            });
    }

    fn main_screen(&mut self, ctx: &egui::Context) {
        // vídeo novo?
        if let Some(r) = &self.room {
            if let Some(img) = r.frame.lock().take() {
                match &mut self.video_tex {
                    Some(t) => t.set(img, TextureOptions::LINEAR),
                    None => {
                        self.video_tex =
                            Some(ctx.load_texture("stream", img, TextureOptions::LINEAR))
                    }
                }
            }
            // erros da sala viram toast
            let err = r.view.lock().error.take();
            if let Some(e) = err {
                self.toast(e, true);
            }
        }

        let watching = self
            .room
            .as_ref()
            .map(|r| r.view.lock().watching.is_some())
            .unwrap_or(false);
        if !watching {
            self.video_tex = None;
            if self.fullscreen {
                self.set_fullscreen(false);
            }
        }

        if !self.fullscreen {
            self.rail(ctx);
            self.channel_sidebar(ctx);
            if self.selected.is_some() {
                self.member_sidebar(ctx);
            }
        }
        self.central(ctx);
    }

    fn rail(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("rail")
            .exact_width(72.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::default()
                    .fill(RAIL)
                    .inner_margin(egui::Margin::symmetric(0, 10)),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                if rail_icon(ui, "TS", None, self.selected.is_none(), None)
                    .on_hover_text("TsuuShare")
                    .clicked()
                {
                    self.select_room(None);
                }
                let (sep, _) = ui.allocate_exact_size(vec2(72.0, 10.0), Sense::hover());
                ui.painter().rect_filled(
                    Rect::from_center_size(sep.center(), vec2(32.0, 2.0)),
                    CornerRadius::same(1),
                    SELECTED,
                );
                egui::ScrollArea::vertical()
                    .id_salt("rail_scroll")
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .show(ui, |ui| {
                        let rooms = self.rooms.clone();
                        for r in &rooms {
                            let sel = self.selected.as_deref() == Some(r.id.as_str());
                            let label = initials(&r.name);
                            if rail_icon(ui, &label, None, sel, None)
                                .on_hover_text(&r.name)
                                .clicked()
                            {
                                self.select_room(Some(r.id.clone()));
                            }
                        }
                        if rail_icon(ui, "+", None, false, Some(GREEN))
                            .on_hover_text("Criar ou entrar em uma sala")
                            .clicked()
                        {
                            self.modal = Some(Modal::AddRoom);
                        }
                    });
            });
    }

    fn channel_sidebar(&mut self, ctx: &egui::Context) {
        let room = self
            .selected
            .as_ref()
            .and_then(|id| self.rooms.iter().find(|r| &r.id == id))
            .cloned();
        let my_id = self
            .session
            .as_ref()
            .map(|s| s.user.id.clone())
            .unwrap_or_default();

        egui::SidePanel::left("channels")
            .exact_width(240.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::default().fill(SIDEBAR))
            .show(ctx, |ui| {
                // cabeçalho
                let (hdr, _) = ui.allocate_exact_size(vec2(240.0, 48.0), Sense::hover());
                ui.painter().line_segment(
                    [hdr.left_bottom(), hdr.right_bottom()],
                    egui::Stroke::new(1.0, RAIL),
                );
                ui.scope_builder(
                    egui::UiBuilder::new().max_rect(hdr.shrink2(vec2(12.0, 0.0))),
                    |ui| {
                        ui.horizontal_centered(|ui| {
                            let title = room.as_ref().map(|r| r.name.as_str()).unwrap_or("Início");
                            ui.add(
                                egui::Label::new(
                                    RichText::new(title).strong().size(15.5).color(TEXT),
                                )
                                .truncate(),
                            );
                            if let Some(r) = &room {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.menu_button(RichText::new("⏷").color(TEXT), |ui| {
                                        ui.set_min_width(190.0);
                                        if ui.button("Convidar pessoas").clicked() {
                                            self.modal = Some(Modal::Invite(r.id.clone()));
                                            ui.close_menu();
                                        }
                                        if ui.button("Copiar token de convite").clicked() {
                                            ui.ctx().copy_text(r.invite_token.clone());
                                            self.toast("Token copiado!", false);
                                            ui.close_menu();
                                        }
                                        ui.separator();
                                        if r.owner_id == my_id {
                                            if ui
                                                .button(RichText::new("Excluir sala").color(RED))
                                                .clicked()
                                            {
                                                self.modal = Some(Modal::DeleteRoom(r.id.clone()));
                                                ui.close_menu();
                                            }
                                        } else if ui
                                            .button(RichText::new("Sair da sala").color(RED))
                                            .clicked()
                                        {
                                            self.modal = Some(Modal::LeaveRoom(r.id.clone()));
                                            ui.close_menu();
                                        }
                                    });
                                });
                            }
                        });
                    },
                );

                // rodapé (usuário + transmissão) é desenhado de baixo para cima
                let footer_h = 52.0
                    + if self.is_sharing() { 92.0 } else { 0.0 }
                    + if room.is_some() { 52.0 } else { 0.0 };
                let body_h = (ui.available_height() - footer_h).max(0.0);

                ui.allocate_ui(vec2(240.0, body_h), |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("chan_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.add_space(4.0);
                            egui::Frame::default()
                                .inner_margin(egui::Margin::symmetric(8, 0))
                                .show(ui, |ui| self.channel_list(ui));
                        });
                });

                if room.is_some() {
                    egui::Frame::default()
                        .inner_margin(egui::Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.set_width(224.0);
                            let enabled = capture::can_share()
                                && self.room.as_ref().is_some_and(|r| r.view.lock().connected);
                            ui.add_enabled_ui(enabled, |ui| {
                                let label = if self.is_sharing() {
                                    "🖥  Alterar transmissão"
                                } else {
                                    "🖥  Compartilhar tela"
                                };
                                let w = ui.available_width();
                                ui.allocate_ui(vec2(w, 38.0), |ui| {
                                    let resp = full_width_button(
                                        ui,
                                        label,
                                        if self.is_sharing() { SELECTED } else { BLURPLE },
                                    );
                                    if resp.clicked() {
                                        self.open_share_modal();
                                    }
                                });
                            });
                            if !capture::can_share() {
                                ui.label(
                                    RichText::new("Transmitir requer Windows 10/11")
                                        .size(11.0)
                                        .color(MUTED),
                                );
                            }
                        });
                }

                if self.is_sharing() {
                    self.sharing_panel(ui);
                }
                self.user_panel(ui);
            });
    }

    fn is_sharing(&self) -> bool {
        self.room.as_ref().is_some_and(|r| r.view.lock().sharing)
    }

    fn channel_list(&mut self, ui: &mut egui::Ui) {
        let Some(room) = &self.room else {
            section_label(ui, "Suas salas");
            let rooms = self.rooms.clone();
            if rooms.is_empty() && self.rooms_loaded {
                ui.label(RichText::new("Nenhuma sala ainda.").color(MUTED));
            }
            for r in rooms {
                let (rect, resp) = row(ui, 34.0, false);
                ui.painter().text(
                    rect.left_center() + vec2(10.0, 0.0),
                    Align2::LEFT_CENTER,
                    "#",
                    FontId::proportional(18.0),
                    MUTED,
                );
                ui.painter().text(
                    rect.left_center() + vec2(30.0, 0.0),
                    Align2::LEFT_CENTER,
                    &r.name,
                    FontId::proportional(15.0),
                    MUTED,
                );
                if resp.clicked() {
                    self.select_room(Some(r.id.clone()));
                }
            }
            return;
        };
        let cmd = room.cmd.clone();
        let (online, watching, me, connected) = {
            let v = room.view.lock();
            (
                v.online.clone(),
                v.watching.clone(),
                room.client_id.clone(),
                v.connected,
            )
        };

        if !connected {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Conectando à sala…").color(MUTED));
            });
        }

        let live: Vec<&PeerInfo> = online.iter().filter(|p| p.sharing).collect();
        section_label(ui, "Ao vivo");
        if live.is_empty() {
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                ui.label(
                    RichText::new("Ninguém transmitindo")
                        .size(13.0)
                        .color(MUTED),
                );
            });
        }
        let mut watch_cmd = None;
        for p in live {
            let sel = watching.as_deref() == Some(p.client_id.as_str());
            let tex = self.avatar_tex(p.avatar.as_deref());
            let (rect, resp) = row(ui, 40.0, sel);
            let av = Rect::from_min_size(rect.left_top() + vec2(8.0, 8.0), vec2(24.0, 24.0));
            paint_avatar(ui, av, tex.as_ref(), &p.name);
            let name = if p.client_id == me {
                format!("{} (você)", p.name)
            } else {
                p.name.clone()
            };
            ui.painter().text(
                av.right_center() + vec2(8.0, 0.0),
                Align2::LEFT_CENTER,
                name,
                FontId::proportional(14.5),
                if sel { TEXT } else { TEXT_SOFT },
            );
            paint_live_badge(ui, rect.right_center() - vec2(62.0, 9.0));
            let resp = resp.on_hover_text(p.title.clone().unwrap_or_default());
            if resp.clicked() && p.client_id != me {
                watch_cmd = Some(p.client_id.clone());
            }
        }
        if let Some(t) = watch_cmd {
            self.video_tex = None;
            let _ = cmd.send(RoomCmd::Watch(t));
        }

        section_label(ui, &format!("Conectados — {}", online.len()));
        let mut seen = HashSet::new();
        for p in &online {
            if !seen.insert(p.user_id.clone()) {
                continue;
            }
            let tex = self.avatar_tex(p.avatar.as_deref());
            let (rect, _) = row(ui, 36.0, false);
            let av = Rect::from_min_size(rect.left_top() + vec2(8.0, 6.0), vec2(24.0, 24.0));
            paint_avatar(ui, av, tex.as_ref(), &p.name);
            status_dot(ui, av, GREEN, SIDEBAR);
            ui.painter().text(
                av.right_center() + vec2(8.0, 0.0),
                Align2::LEFT_CENTER,
                &p.name,
                FontId::proportional(14.5),
                MUTED,
            );
        }
    }

    fn sharing_panel(&mut self, ui: &mut egui::Ui) {
        let Some(room) = &self.room else { return };
        let (title, viewers, stats) = {
            let v = room.view.lock();
            (
                v.share_title.clone().unwrap_or_default(),
                v.viewers,
                v.share_stats.clone(),
            )
        };
        let mut stop = false;
        let mut adjust = false;
        egui::Frame::default()
            .fill(PANEL_DARK)
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(220.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("● Transmitindo")
                            .color(GREEN)
                            .strong()
                            .size(14.0),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icon_button(ui, "⏹", "Parar transmissão", Some(RED)).clicked() {
                            stop = true;
                        }
                        if icon_button(ui, "🔊", "Áudio dos apps", None).clicked() {
                            adjust = true;
                        }
                    });
                });
                ui.add(
                    egui::Label::new(RichText::new(title).size(12.5).color(TEXT_SOFT)).truncate(),
                );
                if let Some(s) = stats {
                    let line = format!(
                        "{}×{} · {} fps · {:.1} Mbps · {} 👁",
                        s.width.load(Ordering::Relaxed),
                        s.height.load(Ordering::Relaxed),
                        s.fps.load(Ordering::Relaxed),
                        s.kbps.load(Ordering::Relaxed) as f32 / 1000.0,
                        viewers
                    );
                    ui.label(RichText::new(line).size(11.5).color(MUTED));
                }
            });
        if stop {
            room.send(RoomCmd::StopShare);
        }
        if adjust {
            self.open_share_modal();
        }
    }

    fn user_panel(&mut self, ui: &mut egui::Ui) {
        let Some(s) = self.session.clone() else {
            return;
        };
        let tex = self.avatar_tex(s.user.avatar_url.as_deref());
        let mut logout = false;
        egui::Frame::default()
            .fill(PANEL_DARK)
            .inner_margin(egui::Margin::symmetric(8, 8))
            .show(ui, |ui| {
                ui.set_width(224.0);
                ui.horizontal(|ui| {
                    let (av, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
                    paint_avatar(ui, av, tex.as_ref(), &s.user.name);
                    status_dot(ui, av, GREEN, PANEL_DARK);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.set_max_width(130.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(&s.user.name).strong().size(13.5).color(TEXT),
                            )
                            .truncate(),
                        );
                        ui.add(
                            egui::Label::new(RichText::new(&s.user.email).size(11.5).color(MUTED))
                                .truncate(),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icon_button(ui, "⎋", "Sair da conta", None).clicked() {
                            logout = true;
                        }
                    });
                });
            });
        if logout {
            self.logout();
        }
    }

    fn member_sidebar(&mut self, ctx: &egui::Context) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        let members = self.members.get(&id).cloned().unwrap_or_default();
        let online_users: HashSet<String> = self
            .room
            .as_ref()
            .map(|r| {
                r.view
                    .lock()
                    .online
                    .iter()
                    .map(|p| p.user_id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let sharing_users: HashSet<String> = self
            .room
            .as_ref()
            .map(|r| {
                r.view
                    .lock()
                    .online
                    .iter()
                    .filter(|p| p.sharing)
                    .map(|p| p.user_id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let owner = self
            .rooms
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.owner_id.clone())
            .unwrap_or_default();

        egui::SidePanel::right("members")
            .exact_width(240.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::default()
                    .fill(SIDEBAR)
                    .inner_margin(egui::Margin::symmetric(8, 8)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("members_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let (on, off): (Vec<&Member>, Vec<&Member>) = members
                            .iter()
                            .partition(|m| online_users.contains(&m.user_id));
                        for (label, list, online) in [("Online", on, true), ("Offline", off, false)]
                        {
                            if list.is_empty() {
                                continue;
                            }
                            section_label(ui, &format!("{label} — {}", list.len()));
                            for m in list {
                                let name =
                                    m.display_name.clone().unwrap_or_else(|| "Membro".into());
                                let tex = self.avatar_tex(m.avatar_url.as_deref());
                                let (rect, _) = row(ui, 42.0, false);
                                let av = Rect::from_min_size(
                                    rect.left_top() + vec2(8.0, 5.0),
                                    vec2(32.0, 32.0),
                                );
                                let alpha = if online { 1.0 } else { 0.35 };
                                ui.scope(|ui| {
                                    ui.set_opacity(alpha);
                                    paint_avatar(ui, av, tex.as_ref(), &name);
                                    if online {
                                        status_dot(ui, av, GREEN, SIDEBAR);
                                    }
                                    let color = if online { TEXT_SOFT } else { MUTED };
                                    let crown = if m.user_id == owner { "  👑" } else { "" };
                                    ui.painter().text(
                                        av.right_center()
                                            + vec2(
                                                10.0,
                                                if sharing_users.contains(&m.user_id) {
                                                    -7.0
                                                } else {
                                                    0.0
                                                },
                                            ),
                                        Align2::LEFT_CENTER,
                                        format!("{name}{crown}"),
                                        FontId::proportional(14.5),
                                        color,
                                    );
                                    if sharing_users.contains(&m.user_id) {
                                        ui.painter().text(
                                            av.right_center() + vec2(10.0, 9.0),
                                            Align2::LEFT_CENTER,
                                            "Transmitindo",
                                            FontId::proportional(11.5),
                                            GREEN,
                                        );
                                    }
                                });
                            }
                        }
                    });
            });
    }

    fn central(&mut self, ctx: &egui::Context) {
        let frame = egui::Frame::default().fill(if self.fullscreen {
            Color32::BLACK
        } else {
            MAIN
        });
        egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
            let Some(room) = &self.room else {
                self.home(ui);
                return;
            };
            let (watching, state, online, me) = {
                let v = room.view.lock();
                (
                    v.watching.clone(),
                    v.watch_state,
                    v.online.clone(),
                    room.client_id.clone(),
                )
            };

            if !self.fullscreen {
                self.header(ui);
            }

            if let Some(target) = watching {
                let peer = online.iter().find(|p| p.client_id == target).cloned();
                self.player(ui, peer, state);
            } else {
                self.live_grid(ui, &online, &me);
            }
        });
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        let room = self
            .selected
            .as_ref()
            .and_then(|id| self.rooms.iter().find(|r| &r.id == id))
            .cloned();
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
        ui.painter().line_segment(
            [rect.left_bottom(), rect.right_bottom()],
            egui::Stroke::new(1.0, RAIL),
        );
        ui.scope_builder(
            egui::UiBuilder::new().max_rect(rect.shrink2(vec2(16.0, 0.0))),
            |ui| {
                ui.horizontal_centered(|ui| {
                    ui.label(RichText::new("🖥").size(18.0).color(MUTED));
                    ui.label(
                        RichText::new(room.as_ref().map(|r| r.name.as_str()).unwrap_or(""))
                            .strong()
                            .size(15.5)
                            .color(TEXT),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if let Some(r) = &room {
                            if icon_button(ui, "👥", "Convidar pessoas", None).clicked() {
                                self.modal = Some(Modal::Invite(r.id.clone()));
                            }
                            if icon_button(ui, "⟳", "Atualizar membros", None).clicked() {
                                self.load_members(&r.id);
                            }
                        }
                    });
                });
            },
        );
    }

    fn home(&mut self, ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.28);
            ui.label(
                RichText::new("Bem-vindo(a) ao TsuuShare")
                    .size(26.0)
                    .strong()
                    .color(TEXT),
            );
            ui.add_space(6.0);
            let sub = if self.rooms.is_empty() {
                "Crie uma sala ou entre em uma com um token de convite."
            } else {
                "Escolha uma sala à esquerda para ver quem está ao vivo."
            };
            ui.label(RichText::new(sub).color(MUTED));
            ui.add_space(22.0);
            ui.horizontal(|ui| {
                ui.add_space(ui.available_width() / 2.0 - 150.0);
                if primary_button(ui, "Criar sala").clicked() {
                    self.modal = Some(Modal::AddRoom);
                }
                if secondary_button(ui, "Entrar com token").clicked() {
                    self.modal = Some(Modal::AddRoom);
                }
            });
        });
    }

    fn live_grid(&mut self, ui: &mut egui::Ui, online: &[PeerInfo], me: &str) {
        let live: Vec<PeerInfo> = online.iter().filter(|p| p.sharing).cloned().collect();
        if live.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.3);
                ui.label(RichText::new("🖥").size(54.0).color(SELECTED));
                ui.add_space(8.0);
                ui.label(
                    RichText::new("Ninguém está transmitindo")
                        .size(22.0)
                        .strong()
                        .color(TEXT),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new("Quando alguém compartilhar a tela, aparece aqui.").color(MUTED),
                );
                ui.add_space(18.0);
                if capture::can_share() && primary_button(ui, "Compartilhar minha tela").clicked() {
                    self.open_share_modal();
                }
            });
            return;
        }

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(16.0);
                egui::Frame::default()
                    .inner_margin(egui::Margin::symmetric(16, 0))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(format!("AO VIVO — {}", live.len()))
                                .size(12.0)
                                .strong()
                                .color(MUTED),
                        );
                        ui.add_space(8.0);
                        let w = ui.available_width();
                        let cols = ((w / 340.0).floor() as usize).clamp(1, 4);
                        let card_w = (w - (cols as f32 - 1.0) * 16.0) / cols as f32;
                        let card_h = card_w * 9.0 / 16.0 + 64.0;
                        let mut watch = None;
                        let mut stop_mine = false;
                        for chunk in live.chunks(cols) {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 16.0;
                                for p in chunk {
                                    let tex = self.avatar_tex(p.avatar.as_deref());
                                    let (rect, resp) = ui
                                        .allocate_exact_size(vec2(card_w, card_h), Sense::click());
                                    let mine = p.client_id == me;
                                    let hovered = resp.hovered();
                                    ui.painter().rect_filled(
                                        rect,
                                        CornerRadius::same(8),
                                        if hovered { PANEL_DARK } else { SIDEBAR },
                                    );
                                    let thumb = Rect::from_min_size(
                                        rect.min,
                                        vec2(card_w, card_w * 9.0 / 16.0),
                                    );
                                    ui.painter().rect_filled(
                                        thumb,
                                        CornerRadius {
                                            nw: 8,
                                            ne: 8,
                                            sw: 0,
                                            se: 0,
                                        },
                                        color_for(&p.name).gamma_multiply(0.35),
                                    );
                                    let av =
                                        Rect::from_center_size(thumb.center(), vec2(72.0, 72.0));
                                    paint_avatar(ui, av, tex.as_ref(), &p.name);
                                    paint_live_badge(ui, thumb.left_top() + vec2(10.0, 10.0));
                                    if hovered && !mine {
                                        ui.painter().rect_filled(
                                            thumb,
                                            CornerRadius {
                                                nw: 8,
                                                ne: 8,
                                                sw: 0,
                                                se: 0,
                                            },
                                            Color32::from_black_alpha(110),
                                        );
                                        let pill = Rect::from_center_size(
                                            thumb.center(),
                                            vec2(150.0, 40.0),
                                        );
                                        ui.painter().rect_filled(
                                            pill,
                                            CornerRadius::same(20),
                                            BLURPLE,
                                        );
                                        ui.painter().text(
                                            pill.center(),
                                            Align2::CENTER_CENTER,
                                            "▶  Assistir",
                                            FontId::proportional(15.0),
                                            Color32::WHITE,
                                        );
                                    }
                                    let name = if mine {
                                        format!("{} (você)", p.name)
                                    } else {
                                        p.name.clone()
                                    };
                                    ui.painter().text(
                                        thumb.left_bottom() + vec2(12.0, 20.0),
                                        Align2::LEFT_CENTER,
                                        name,
                                        FontId::proportional(15.5),
                                        TEXT,
                                    );
                                    ui.painter().text(
                                        thumb.left_bottom() + vec2(12.0, 44.0),
                                        Align2::LEFT_CENTER,
                                        p.title.clone().unwrap_or_default(),
                                        FontId::proportional(13.0),
                                        MUTED,
                                    );
                                    if mine {
                                        let b = Rect::from_min_size(
                                            rect.right_bottom() - vec2(84.0, 46.0),
                                            vec2(72.0, 32.0),
                                        );
                                        let br = ui.interact(
                                            b,
                                            ui.id().with(("stop", &p.client_id)),
                                            Sense::click(),
                                        );
                                        ui.painter().rect_filled(
                                            b,
                                            CornerRadius::same(4),
                                            if br.hovered() { RED_HOVER } else { RED },
                                        );
                                        ui.painter().text(
                                            b.center(),
                                            Align2::CENTER_CENTER,
                                            "Parar",
                                            FontId::proportional(14.0),
                                            Color32::WHITE,
                                        );
                                        if br.clicked() {
                                            stop_mine = true;
                                        }
                                    } else if resp
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .clicked()
                                    {
                                        watch = Some(p.client_id.clone());
                                    }
                                }
                            });
                            ui.add_space(16.0);
                        }
                        if watch.is_some() {
                            self.video_tex = None;
                        }
                        if let Some(room) = &self.room {
                            if let Some(t) = watch {
                                room.send(RoomCmd::Watch(t));
                            }
                            if stop_mine {
                                room.send(RoomCmd::StopShare);
                            }
                        }
                    });
            });
    }

    fn player(&mut self, ui: &mut egui::Ui, peer: Option<PeerInfo>, state: WatchState) {
        let area = ui.available_rect_before_wrap();
        let resp = ui.allocate_rect(area, Sense::click());
        let pad = if self.fullscreen { 0.0 } else { 12.0 };
        let stage = area.shrink(pad);
        ui.painter().rect_filled(
            stage,
            CornerRadius::same(if self.fullscreen { 0 } else { 8 }),
            Color32::BLACK,
        );

        if resp.double_clicked() {
            let fs = !self.fullscreen;
            self.set_fullscreen(fs);
        }
        if ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
            self.last_mouse_move = Instant::now();
        }
        if self.fullscreen && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.set_fullscreen(false);
        }

        let name = peer
            .as_ref()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "Transmissão".into());
        let tex_info = self.video_tex.as_ref().map(|t| (t.id(), t.size()));
        match (tex_info, state) {
            (Some((tex_id, [tw, th])), WatchState::Live | WatchState::Connecting) => {
                let scale = (stage.width() / tw as f32).min(stage.height() / th as f32);
                let img = Rect::from_center_size(
                    stage.center(),
                    vec2(tw as f32 * scale, th as f32 * scale),
                );
                ui.painter().image(
                    tex_id,
                    img,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            (_, WatchState::Connecting) | (None, WatchState::Live) => {
                let c = stage.center();
                ui.put(
                    Rect::from_center_size(c - vec2(0.0, 20.0), vec2(32.0, 32.0)),
                    egui::Spinner::new().size(32.0).color(MUTED),
                );
                ui.painter().text(
                    c + vec2(0.0, 22.0),
                    Align2::CENTER_CENTER,
                    format!("Conectando à transmissão de {name}…"),
                    FontId::proportional(15.0),
                    MUTED,
                );
            }
            (_, WatchState::Ended) | (_, WatchState::Failed) | (_, WatchState::Idle) => {
                let c = stage.center();
                let msg = if state == WatchState::Failed {
                    "Não foi possível conectar"
                } else {
                    "A transmissão terminou"
                };
                ui.painter().text(
                    c - vec2(0.0, 12.0),
                    Align2::CENTER_CENTER,
                    msg,
                    FontId::proportional(20.0),
                    TEXT,
                );
                let b = Rect::from_center_size(c + vec2(0.0, 30.0), vec2(120.0, 36.0));
                let br = ui.interact(b, ui.id().with("back"), Sense::click());
                ui.painter().rect_filled(
                    b,
                    CornerRadius::same(4),
                    if br.hovered() { BLURPLE_HOVER } else { BLURPLE },
                );
                ui.painter().text(
                    b.center(),
                    Align2::CENTER_CENTER,
                    "Voltar",
                    FontId::proportional(14.5),
                    Color32::WHITE,
                );
                if br.clicked() {
                    if let Some(r) = &self.room {
                        r.send(RoomCmd::StopWatch);
                    }
                    self.video_tex = None;
                }
                return;
            }
        }

        // overlay (aparece com o mouse)
        let show_overlay = !self.fullscreen
            || self.last_mouse_move.elapsed() < Duration::from_millis(2500)
            || resp.hovered() && !self.fullscreen;
        if self.fullscreen && !show_overlay {
            ui.ctx().set_cursor_icon(egui::CursorIcon::None);
        } else if self.fullscreen {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
        if !show_overlay {
            return;
        }

        // topo: nome + AO VIVO + stats
        let top = Rect::from_min_size(stage.min, vec2(stage.width(), 56.0));
        ui.painter()
            .rect_filled(top, CornerRadius::ZERO, Color32::from_black_alpha(90));
        let badge = paint_live_badge(ui, top.left_center() + vec2(14.0, -11.0));
        ui.painter().text(
            badge.right_center() + vec2(10.0, 0.0),
            Align2::LEFT_CENTER,
            &name,
            FontId::proportional(15.5),
            Color32::WHITE,
        );
        if let Some(stats) = self
            .room
            .as_ref()
            .and_then(|r| r.view.lock().watch_stats.clone())
        {
            let line = format!(
                "{}×{} · {} fps · {:.1} Mbps",
                stats.width.load(Ordering::Relaxed),
                stats.height.load(Ordering::Relaxed),
                stats.fps.load(Ordering::Relaxed),
                stats.kbps.load(Ordering::Relaxed) as f32 / 1000.0
            );
            ui.painter().text(
                top.right_center() - vec2(14.0, 0.0),
                Align2::RIGHT_CENTER,
                line,
                FontId::proportional(12.5),
                Color32::from_gray(200),
            );
        }

        // barra inferior
        let bar =
            Rect::from_center_size(stage.center_bottom() - vec2(0.0, 40.0), vec2(360.0, 52.0));
        ui.painter()
            .rect_filled(bar, CornerRadius::same(10), Color32::from_black_alpha(170));
        let mut stop = false;
        ui.scope_builder(
            egui::UiBuilder::new().max_rect(bar.shrink2(vec2(12.0, 0.0))),
            |ui| {
                ui.horizontal_centered(|ui| {
                    let icon = if self.volume_ui <= 0.001 {
                        "🔇"
                    } else {
                        "🔊"
                    };
                    if icon_button(ui, icon, "Mutar/desmutar", Some(Color32::WHITE)).clicked() {
                        self.volume_ui = if self.volume_ui <= 0.001 { 1.0 } else { 0.0 };
                        self.volume
                            .store(self.volume_ui.to_bits(), Ordering::Relaxed);
                    }
                    let sl = ui.add_sized(
                        [130.0, 20.0],
                        egui::Slider::new(&mut self.volume_ui, 0.0..=2.0).show_value(false),
                    );
                    if sl.changed() {
                        self.volume
                            .store(self.volume_ui.to_bits(), Ordering::Relaxed);
                    }
                    ui.add_space(8.0);
                    let fs_icon = if self.fullscreen { "🗗" } else { "🗖" };
                    if icon_button(
                        ui,
                        fs_icon,
                        "Tela cheia (duplo clique)",
                        Some(Color32::WHITE),
                    )
                    .clicked()
                    {
                        let fs = !self.fullscreen;
                        self.set_fullscreen(fs);
                    }
                    if icon_button(ui, "✖", "Parar de assistir", Some(RED)).clicked() {
                        stop = true;
                    }
                });
            },
        );
        if stop {
            self.set_fullscreen(false);
            self.video_tex = None;
            if let Some(r) = &self.room {
                r.send(RoomCmd::StopWatch);
            }
        }
    }

    // ------------------------------------------------------------------ modais

    fn modals(&mut self, ctx: &egui::Context) {
        let Some(modal) = self.modal.take() else {
            return;
        };
        let mut keep = true;
        match &modal {
            Modal::AddRoom => keep = self.add_room_modal(ctx),
            Modal::Invite(id) => keep = self.invite_modal(ctx, id),
            Modal::DeleteRoom(id) => keep = self.confirm_modal(ctx, id, true),
            Modal::LeaveRoom(id) => keep = self.confirm_modal(ctx, id, false),
            Modal::Share => keep = self.share_modal(ctx),
        }
        if keep && self.modal.is_none() {
            self.modal = Some(modal);
        }
    }

    fn modal_frame() -> egui::Frame {
        egui::Frame::default()
            .fill(MAIN)
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::same(20))
    }

    fn add_room_modal(&mut self, ctx: &egui::Context) -> bool {
        let mut keep = true;
        let resp = egui::Modal::new(egui::Id::new("add_room"))
            .frame(Self::modal_frame())
            .show(ctx, |ui| {
                ui.set_width(440.0);
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new("Crie sua sala")
                            .size(22.0)
                            .strong()
                            .color(TEXT),
                    );
                    ui.label(
                        RichText::new("Sua sala fica salva para sempre até você excluir.")
                            .color(MUTED),
                    );
                });
                ui.add_space(14.0);
                ui.label(
                    RichText::new("NOME DA SALA")
                        .size(12.0)
                        .strong()
                        .color(MUTED),
                );
                let r = text_input(ui, &mut self.new_room_name, "Ex.: Jogatina de sexta", false);
                let enter_create = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.add_space(8.0);
                let can_create = !self.busy && !self.new_room_name.trim().is_empty();
                let create = ui
                    .add_enabled_ui(can_create, |ui| {
                        ui.allocate_ui(vec2(ui.available_width(), 38.0), |ui| {
                            full_width_button(ui, "Criar sala", BLURPLE)
                        })
                        .inner
                    })
                    .inner;
                if (create.clicked() || enter_create) && can_create {
                    self.busy = true;
                    let name = self.new_room_name.trim().to_string();
                    if let Some(api) = self.api() {
                        self.spawn(async move {
                            match api.create_room(&name).await {
                                Ok(r) => UiEvent::RoomAdded(r),
                                Err(e) => UiEvent::Toast(format!("Erro ao criar sala: {e}"), true),
                            }
                        });
                    }
                }

                ui.add_space(18.0);
                ui.vertical_centered(|ui| ui.label(RichText::new("— ou —").color(MUTED)));
                ui.add_space(10.0);
                ui.label(
                    RichText::new("ENTRAR COM TOKEN DE CONVITE")
                        .size(12.0)
                        .strong()
                        .color(MUTED),
                );
                let r = text_input(ui, &mut self.join_token, "Cole o token aqui", true);
                let enter_join = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.add_space(8.0);
                let can_join = !self.busy && !self.join_token.trim().is_empty();
                let join = ui
                    .add_enabled_ui(can_join, |ui| {
                        ui.allocate_ui(vec2(ui.available_width(), 38.0), |ui| {
                            full_width_button(ui, "Entrar na sala", GREEN)
                        })
                        .inner
                    })
                    .inner;
                if (join.clicked() || enter_join) && can_join {
                    self.busy = true;
                    let token = self.join_token.trim().to_string();
                    if let Some(api) = self.api() {
                        self.spawn(async move {
                            match api.join_room(&token).await {
                                Ok(r) => UiEvent::RoomAdded(r),
                                Err(e) => {
                                    UiEvent::Toast(format!("Não foi possível entrar: {e}"), true)
                                }
                            }
                        });
                    }
                }
                ui.add_space(12.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if link_button(ui, "Fechar").clicked() {
                        keep = false;
                    }
                    if self.busy {
                        ui.spinner();
                    }
                });
            });
        if resp.should_close() && !self.busy {
            keep = false;
        }
        keep
    }

    fn invite_modal(&mut self, ctx: &egui::Context, id: &str) -> bool {
        let Some(room) = self.rooms.iter().find(|r| r.id == id).cloned() else {
            return false;
        };
        let is_owner = self
            .session
            .as_ref()
            .is_some_and(|s| s.user.id == room.owner_id);
        let mut keep = true;
        let resp = egui::Modal::new(egui::Id::new("invite"))
            .frame(Self::modal_frame())
            .show(ctx, |ui| {
                ui.set_width(460.0);
                ui.label(
                    RichText::new(format!("Convide amigos para {}", room.name))
                        .size(18.0)
                        .strong()
                        .color(TEXT),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "Envie este token. Para entrar, basta colar em \"Entrar com token\".",
                    )
                    .color(MUTED),
                );
                ui.add_space(14.0);
                egui::Frame::default()
                    .fill(INPUT)
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(egui::Margin::same(6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(&room.invite_token)
                                    .monospace()
                                    .size(17.0)
                                    .color(TEXT),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if primary_button(ui, "Copiar").clicked() {
                                    ui.ctx().copy_text(room.invite_token.clone());
                                    self.toast("Token copiado!", false);
                                }
                            });
                        });
                    });
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if is_owner
                        && ui
                            .add_enabled(!self.busy, egui::Button::new("Gerar novo token"))
                            .on_hover_text("Invalida o token atual")
                            .clicked()
                    {
                        self.busy = true;
                        if let Some(api) = self.api() {
                            let rid = room.id.clone();
                            self.spawn(async move {
                                match api.regenerate_token(&rid).await {
                                    Ok(t) => UiEvent::TokenChanged(rid, t),
                                    Err(e) => UiEvent::Toast(format!("Erro: {e}"), true),
                                }
                            });
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if link_button(ui, "Fechar").clicked() {
                            keep = false;
                        }
                    });
                });
            });
        if resp.should_close() {
            keep = false;
        }
        keep
    }

    fn confirm_modal(&mut self, ctx: &egui::Context, id: &str, delete: bool) -> bool {
        let Some(room) = self.rooms.iter().find(|r| r.id == id).cloned() else {
            return false;
        };
        let mut keep = true;
        let resp = egui::Modal::new(egui::Id::new("confirm")).frame(Self::modal_frame()).show(ctx, |ui| {
            ui.set_width(420.0);
            let (title, body, action) = if delete {
                (
                    format!("Excluir '{}'", room.name),
                    "A sala e todos os membros serão removidos para sempre. Isso não pode ser desfeito.",
                    "Excluir sala",
                )
            } else {
                (
                    format!("Sair de '{}'", room.name),
                    "Você só volta se alguém te mandar o token de convite de novo.",
                    "Sair da sala",
                )
            };
            ui.label(RichText::new(title).size(19.0).strong().color(TEXT));
            ui.add_space(6.0);
            ui.label(RichText::new(body).color(TEXT_SOFT));
            ui.add_space(18.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let go = ui.add_enabled_ui(!self.busy, |ui| danger_button(ui, action)).inner;
                if go.clicked() {
                    self.busy = true;
                    if let (Some(api), Some(s)) = (self.api(), self.session.as_ref()) {
                        let rid = room.id.clone();
                        let uid = s.user.id.clone();
                        self.spawn(async move {
                            let res = if delete { api.delete_room(&rid).await } else { api.leave_room(&rid, &uid).await };
                            match res {
                                Ok(()) => UiEvent::RoomRemoved(rid),
                                Err(e) => UiEvent::Toast(format!("Erro: {e}"), true),
                            }
                        });
                    }
                }
                if link_button(ui, "Cancelar").clicked() {
                    keep = false;
                }
            });
        });
        if resp.should_close() && !self.busy {
            keep = false;
        }
        keep
    }

    fn share_modal(&mut self, ctx: &egui::Context) -> bool {
        let mut keep = true;
        let live = self.is_sharing();
        let apps = self.audio_apps.lock().clone();
        let resp = egui::Modal::new(egui::Id::new("share")).frame(Self::modal_frame()).show(ctx, |ui| {
            ui.set_width(640.0);
            ui.label(RichText::new(if live { "Ajustar transmissão" } else { "Compartilhar sua tela" }).size(20.0).strong().color(TEXT));
            ui.add_space(10.0);

            // abas
            ui.horizontal(|ui| {
                for (tab, label) in [(ShareTab::Apps, "Aplicativos"), (ShareTab::Screens, "Telas")] {
                    let sel = self.share.tab == tab;
                    let r = ui.add(egui::Button::new(RichText::new(label).color(if sel { TEXT } else { MUTED })).fill(if sel { SELECTED } else { Color32::TRANSPARENT }));
                    if r.clicked() {
                        self.share.tab = tab;
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_button(ui, "⟳", "Atualizar lista", None).clicked() {
                        self.share.loading = true;
                        let tx = self.tx.clone();
                        let c = ui.ctx().clone();
                        std::thread::spawn(move || {
                            let (m, w) = capture::list_sources();
                            let _ = tx.send(UiEvent::Sources(m, w));
                            c.request_repaint();
                        });
                    }
                });
            });
            ui.add_space(6.0);

            // fontes
            egui::Frame::default().fill(SIDEBAR).corner_radius(CornerRadius::same(6)).inner_margin(egui::Margin::same(8)).show(ui, |ui| {
                egui::ScrollArea::vertical().id_salt("sources").max_height(220.0).auto_shrink([false, true]).show(ui, |ui| {
                    if self.share.loading {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(RichText::new("Procurando janelas e telas…").color(MUTED));
                        });
                    }
                    let list = match self.share.tab {
                        ShareTab::Apps => self.share.windows.clone(),
                        ShareTab::Screens => self.share.monitors.clone(),
                    };
                    if list.is_empty() && !self.share.loading {
                        ui.label(RichText::new("Nada encontrado.").color(MUTED));
                    }
                    let w = ui.available_width();
                    for src in list {
                        let sel = self.share.selected.as_ref() == Some(&src.id);
                        let (rect, r) = ui.allocate_exact_size(vec2(w, 46.0), Sense::click());
                        let bg = if sel { BLURPLE.gamma_multiply(0.35) } else if r.hovered() { HOVER } else { Color32::TRANSPARENT };
                        ui.painter().rect_filled(rect, CornerRadius::same(4), bg);
                        let icon = match src.id { SourceId::Monitor(_) => "🖥", SourceId::Window(_) => "🗔" };
                        ui.painter().text(rect.left_center() + vec2(16.0, 0.0), Align2::CENTER_CENTER, icon, FontId::proportional(18.0), if sel { TEXT } else { MUTED });
                        let title: String = src.title.chars().take(70).collect();
                        ui.painter().text(rect.left_center() + vec2(36.0, -8.0), Align2::LEFT_CENTER, title, FontId::proportional(14.5), TEXT);
                        ui.painter().text(rect.left_center() + vec2(36.0, 10.0), Align2::LEFT_CENTER, &src.subtitle, FontId::proportional(12.0), MUTED);
                        if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            self.share.selected = Some(src.id.clone());
                            // janela: por padrão transmite só o áudio daquele app (como no Discord)
                            if let SourceId::Window(hwnd) = src.id {
                                if let Some(key) = capture::window_audio_key(hwnd) {
                                    let mut m = self.muted.write();
                                    m.clear();
                                    for a in &apps {
                                        if a.key != key {
                                            m.insert(a.key.clone());
                                        }
                                    }
                                }
                            } else {
                                self.muted.write().clear();
                            }
                        }
                    }
                });
            });
            if live {
                ui.label(RichText::new("Selecione outra fonte e clique em \"Trocar fonte\" para mudar sem sair do ar.").size(12.0).color(MUTED));
            }
            ui.add_space(10.0);

            // qualidade
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new("RESOLUÇÃO").size(12.0).strong().color(MUTED));
                    segmented(ui, &RES_LABELS, &mut self.share.res);
                });
                ui.add_space(16.0);
                ui.vertical(|ui| {
                    ui.label(RichText::new("TAXA DE QUADROS").size(12.0).strong().color(MUTED));
                    segmented(ui, &FPS_LABELS, &mut self.share.fps);
                });
            });
            ui.add_space(12.0);

            // áudio
            ui.horizontal(|ui| {
                ui.label(RichText::new("Compartilhar som").strong().color(TEXT));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    toggle(ui, &mut self.share.audio);
                });
            });
            if self.share.audio {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("ÁUDIO DOS APLICATIVOS").size(12.0).strong().color(MUTED));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("Mutar todos").clicked() {
                            let mut m = self.muted.write();
                            for a in &apps {
                                m.insert(a.key.clone());
                            }
                        }
                        if ui.small_button("Incluir todos").clicked() {
                            self.muted.write().clear();
                        }
                    });
                });
                egui::Frame::default().fill(SIDEBAR).corner_radius(CornerRadius::same(6)).inner_margin(egui::Margin::same(8)).show(ui, |ui| {
                    egui::ScrollArea::vertical().id_salt("audio_apps").max_height(150.0).auto_shrink([false, true]).show(ui, |ui| {
                        if apps.is_empty() {
                            ui.label(RichText::new("Nenhum app tocando som agora. Apps que começarem a tocar aparecem aqui.").size(13.0).color(MUTED));
                        }
                        for a in &apps {
                            let mut included = !self.muted.read().contains(&a.key);
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(if included { "🔊" } else { "🔇" }).color(if included { GREEN } else { RED }));
                                ui.label(RichText::new(&a.name).color(if included { TEXT } else { MUTED }));
                                if a.pids.len() > 1 {
                                    ui.label(RichText::new(format!("{} processos", a.pids.len())).size(11.0).color(MUTED));
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if toggle(ui, &mut included).changed() {
                                        let mut m = self.muted.write();
                                        if included {
                                            m.remove(&a.key);
                                        } else {
                                            m.insert(a.key.clone());
                                        }
                                    }
                                });
                            });
                        }
                    });
                });
                ui.label(RichText::new("Mutar um app tira o som dele só da transmissão — você continua ouvindo normalmente. Vale ao vivo.").size(11.5).color(MUTED));
            }

            ui.add_space(14.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let can_go = self.share.selected.is_some();
                let label = if live { "Trocar fonte" } else { "Transmitir" };
                let go = ui.add_enabled_ui(can_go, |ui| primary_button(ui, label)).inner;
                if go.clicked() {
                    if let (Some(src), Some(room)) = (self.share.selected.clone(), &self.room) {
                        let list = self.share.monitors.iter().chain(self.share.windows.iter());
                        let title = list
                            .filter(|s| s.id == src)
                            .map(|s| match s.id {
                                SourceId::Monitor(_) => s.title.clone(),
                                SourceId::Window(_) => s.title.chars().take(60).collect(),
                            })
                            .next()
                            .unwrap_or_else(|| "Tela".into());
                        let fps = FPS_VALUES[self.share.fps];
                        let mut kbps = RES_KBPS[self.share.res];
                        if fps >= 60 {
                            kbps = kbps * 3 / 2;
                        } else if fps <= 15 {
                            kbps = kbps * 2 / 3;
                        }
                        room.send(RoomCmd::StartShare(
                            ShareConfig {
                                source: src,
                                max_height: RES_HEIGHTS[self.share.res],
                                fps,
                                bitrate_kbps: kbps,
                                audio: self.share.audio,
                            },
                            title,
                        ));
                        keep = false;
                    }
                }
                if link_button(ui, if live { "Fechar" } else { "Cancelar" }).clicked() {
                    keep = false;
                }
            });
        });
        if resp.should_close() {
            keep = false;
        }
        keep
    }

    fn toasts(&mut self, ctx: &egui::Context) {
        self.toasts
            .retain(|t| t.at.elapsed() < Duration::from_secs(5));
        if self.toasts.is_empty() {
            return;
        }
        egui::Area::new(egui::Id::new("toasts"))
            .anchor(Align2::CENTER_BOTTOM, [0.0, -28.0])
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                for t in &self.toasts {
                    egui::Frame::default()
                        .fill(if t.error { RED } else { PANEL_DARK })
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            ui.set_max_width(460.0);
                            ui.label(RichText::new(&t.text).color(Color32::WHITE));
                        });
                    ui.add_space(6.0);
                }
            });
        ctx.request_repaint_after(Duration::from_millis(500));
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.process_events();
        self.maybe_refresh_token();
        if self.session.is_none() {
            self.login_screen(ctx);
        } else {
            self.main_screen(ctx);
            self.modals(ctx);
        }
        self.toasts(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.room = None;
        // dá tempo de avisar a sala (parar transmissão / sair)
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn full_width_button(ui: &mut egui::Ui, text: &str, fill: Color32) -> egui::Response {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 38.0), Sense::click());
    let enabled = ui.is_enabled();
    let mut bg = if resp.hovered() && enabled {
        lerp_color(fill, Color32::BLACK, 0.18)
    } else {
        fill
    };
    if !enabled {
        bg = bg.gamma_multiply(0.5);
    }
    ui.painter().rect_filled(rect, CornerRadius::same(4), bg);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(14.5),
        Color32::WHITE,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn google_button(ui: &mut egui::Ui, busy: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(320.0, 46.0), Sense::click());
    let bg = if busy {
        Color32::from_gray(200)
    } else if resp.hovered() {
        Color32::from_gray(235)
    } else {
        Color32::WHITE
    };
    ui.painter().rect_filled(rect, CornerRadius::same(4), bg);
    // "G" multicolor simples
    let g = rect.left_center() + vec2(28.0, 0.0);
    ui.painter()
        .circle_filled(g, 12.0, Color32::from_rgb(0x42, 0x85, 0xf4));
    ui.painter().text(
        g,
        Align2::CENTER_CENTER,
        "G",
        FontId::proportional(15.0),
        Color32::WHITE,
    );
    ui.painter().text(
        rect.center() + vec2(12.0, 0.0),
        Align2::CENTER_CENTER,
        "Entrar com Google",
        FontId::proportional(16.0),
        Color32::from_rgb(0x1f, 0x1f, 0x1f),
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn spawn_audio_app_poller(target: Arc<Mutex<Vec<AudioApp>>>, ctx: egui::Context) {
    if !capture::can_share() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("tsuushare-audio-apps".into())
        .spawn(move || loop {
            let apps = capture::list_audio_apps();
            let changed = {
                let mut t = target.lock();
                if *t != apps {
                    *t = apps;
                    true
                } else {
                    false
                }
            };
            if changed {
                ctx.request_repaint();
            }
            std::thread::sleep(Duration::from_secs(2));
        });
}
