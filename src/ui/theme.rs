//! Paleta e componentes visuais no estilo Discord.

use egui::{
    pos2, vec2, Align2, Color32, CornerRadius, CursorIcon, FontId, Rect, Response, RichText, Sense,
    Stroke, TextureHandle, Ui,
};

pub const RAIL: Color32 = Color32::from_rgb(0x1e, 0x1f, 0x22);
pub const SIDEBAR: Color32 = Color32::from_rgb(0x2b, 0x2d, 0x31);
pub const MAIN: Color32 = Color32::from_rgb(0x31, 0x33, 0x38);
pub const PANEL_DARK: Color32 = Color32::from_rgb(0x23, 0x24, 0x28);
pub const HOVER: Color32 = Color32::from_rgb(0x35, 0x37, 0x3c);
pub const SELECTED: Color32 = Color32::from_rgb(0x40, 0x42, 0x49);
pub const INPUT: Color32 = Color32::from_rgb(0x1e, 0x1f, 0x22);
pub const TEXT: Color32 = Color32::from_rgb(0xf2, 0xf3, 0xf5);
pub const TEXT_SOFT: Color32 = Color32::from_rgb(0xdb, 0xde, 0xe1);
pub const MUTED: Color32 = Color32::from_rgb(0x94, 0x9b, 0xa4);
pub const BLURPLE: Color32 = Color32::from_rgb(0x58, 0x65, 0xf2);
pub const BLURPLE_HOVER: Color32 = Color32::from_rgb(0x47, 0x52, 0xc4);
pub const GREEN: Color32 = Color32::from_rgb(0x23, 0xa5, 0x59);
pub const RED: Color32 = Color32::from_rgb(0xda, 0x37, 0x3c);
pub const RED_HOVER: Color32 = Color32::from_rgb(0xa1, 0x28, 0x29);
pub const LIVE: Color32 = Color32::from_rgb(0xed, 0x42, 0x45);
pub const DIVIDER: Color32 = Color32::from_rgb(0x3f, 0x41, 0x47);

pub fn apply(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = MAIN;
    v.window_fill = MAIN;
    v.extreme_bg_color = INPUT;
    v.faint_bg_color = SIDEBAR;
    v.override_text_color = Some(TEXT_SOFT);
    v.hyperlink_color = Color32::from_rgb(0x00, 0xa8, 0xfc);
    v.selection.bg_fill = BLURPLE;
    v.selection.stroke = Stroke::new(1.0_f32, TEXT);
    v.window_stroke = Stroke::NONE;
    v.window_corner_radius = CornerRadius::same(8);
    v.menu_corner_radius = CornerRadius::same(6);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, DIVIDER);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_SOFT);
    for (w, fill) in [
        (&mut v.widgets.inactive, Color32::from_rgb(0x4e, 0x50, 0x58)),
        (&mut v.widgets.hovered, Color32::from_rgb(0x6d, 0x6f, 0x78)),
        (&mut v.widgets.active, Color32::from_rgb(0x80, 0x84, 0x8e)),
        (&mut v.widgets.open, Color32::from_rgb(0x4e, 0x50, 0x58)),
    ] {
        w.weak_bg_fill = fill;
        w.bg_fill = fill;
        w.bg_stroke = Stroke::NONE;
        w.corner_radius = CornerRadius::same(4);
        w.fg_stroke = Stroke::new(1.0_f32, TEXT);
        w.expansion = 0.0;
    }
    ctx.set_visuals(v);
    ctx.style_mut(|s| {
        s.spacing.item_spacing = vec2(8.0, 6.0);
        s.spacing.button_padding = vec2(14.0, 7.0);
        s.spacing.interact_size.y = 30.0;
        s.text_styles
            .insert(egui::TextStyle::Body, FontId::proportional(15.0));
        s.text_styles
            .insert(egui::TextStyle::Button, FontId::proportional(14.5));
        s.text_styles
            .insert(egui::TextStyle::Small, FontId::proportional(12.0));
        s.text_styles
            .insert(egui::TextStyle::Heading, FontId::proportional(20.0));
        s.text_styles
            .insert(egui::TextStyle::Monospace, FontId::monospace(15.0));
    });
}

/// Cor estável derivada de um texto (avatar sem foto).
pub fn color_for(s: &str) -> Color32 {
    const PALETTE: [Color32; 6] = [
        Color32::from_rgb(0x58, 0x65, 0xf2),
        Color32::from_rgb(0x3b, 0xa5, 0x5c),
        Color32::from_rgb(0xfa, 0xa6, 0x1a),
        Color32::from_rgb(0xed, 0x42, 0x45),
        Color32::from_rgb(0xeb, 0x45, 0x9e),
        Color32::from_rgb(0x74, 0x7f, 0x8d),
    ];
    let h = s
        .bytes()
        .fold(5381u32, |h, b| h.wrapping_mul(33) ^ b as u32);
    PALETTE[(h as usize) % PALETTE.len()]
}

pub fn initials(name: &str) -> String {
    let mut parts = name.split_whitespace().filter_map(|w| w.chars().next());
    let a = parts
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_default();
    let b = parts
        .last()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_default();
    format!("{a}{b}")
}

/// Avatar circular (foto se carregada, senão iniciais coloridas).
pub fn paint_avatar(ui: &Ui, rect: Rect, tex: Option<&TextureHandle>, name: &str) {
    let r = rect.width() / 2.0;
    if let Some(t) = tex {
        egui::Image::new((t.id(), rect.size()))
            .corner_radius(CornerRadius::same(r.min(127.0) as u8))
            .paint_at(ui, rect);
    } else {
        ui.painter()
            .circle_filled(rect.center(), r, color_for(name));
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            initials(name),
            FontId::proportional(r * 0.8),
            Color32::WHITE,
        );
    }
}

pub fn status_dot(ui: &Ui, avatar: Rect, color: Color32, bg: Color32) {
    let r = (avatar.width() * 0.18).max(4.0);
    let c = avatar.right_bottom() - vec2(r * 0.9, r * 0.9);
    ui.painter().circle_filled(c, r + 2.5, bg);
    ui.painter().circle_filled(c, r, color);
}

/// Ícone redondo da barra de salas (vira "squircle" no hover/seleção, com pílula à esquerda).
pub fn rail_icon(
    ui: &mut Ui,
    label: &str,
    tex: Option<&TextureHandle>,
    selected: bool,
    accent: Option<Color32>,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(72.0, 56.0), Sense::click());
    let icon = Rect::from_center_size(rect.center(), vec2(48.0, 48.0));
    let hovered = resp.hovered();
    let radius = if selected || hovered { 16 } else { 24 };

    // pílula indicadora
    let pill_h = if selected {
        40.0
    } else if hovered {
        20.0
    } else {
        0.0
    };
    if pill_h > 0.0 {
        let pill = Rect::from_min_size(
            pos2(rect.left(), rect.center().y - pill_h / 2.0),
            vec2(4.0, pill_h),
        );
        ui.painter().rect_filled(
            pill,
            CornerRadius {
                nw: 0,
                sw: 0,
                ne: 4,
                se: 4,
            },
            TEXT,
        );
    }

    if let Some(t) = tex {
        egui::Image::new((t.id(), icon.size()))
            .corner_radius(CornerRadius::same(radius))
            .paint_at(ui, icon);
    } else {
        let (bg, fg) = match accent {
            Some(a) if hovered || selected => (a, Color32::WHITE),
            Some(a) => (MAIN, a),
            None if hovered || selected => (BLURPLE, Color32::WHITE),
            None => (MAIN, TEXT_SOFT),
        };
        ui.painter()
            .rect_filled(icon, CornerRadius::same(radius), bg);
        let font = if label.chars().count() <= 2 {
            18.0
        } else {
            15.0
        };
        ui.painter().text(
            icon.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(font),
            fg,
        );
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

/// Linha clicável de lista lateral (canal/membro).
pub fn row(ui: &mut Ui, height: f32, selected: bool) -> (Rect, Response) {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, height), Sense::click());
    let bg = if selected {
        Some(SELECTED)
    } else if resp.hovered() {
        Some(HOVER)
    } else {
        None
    };
    if let Some(bg) = bg {
        ui.painter().rect_filled(rect, CornerRadius::same(4), bg);
    }
    (rect, resp.on_hover_cursor(CursorIcon::PointingHand))
}

pub fn section_label(ui: &mut Ui, text: &str) {
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        ui.add_space(8.0);
        ui.label(
            RichText::new(text.to_uppercase())
                .size(12.0)
                .strong()
                .color(MUTED),
        );
    });
    ui.add_space(2.0);
}

fn colored_button(
    ui: &mut Ui,
    text: &str,
    fill: Color32,
    hover: Color32,
    fg: Color32,
    min_w: f32,
) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), FontId::proportional(14.5), fg);
    let size = vec2((galley.size().x + 32.0).max(min_w), 38.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let enabled = ui.is_enabled();
    let mut bg = if resp.hovered() && enabled {
        hover
    } else {
        fill
    };
    if !enabled {
        bg = bg.gamma_multiply(0.5);
    }
    ui.painter().rect_filled(rect, CornerRadius::same(4), bg);
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, fg);
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

pub fn primary_button(ui: &mut Ui, text: &str) -> Response {
    colored_button(ui, text, BLURPLE, BLURPLE_HOVER, Color32::WHITE, 96.0)
}

pub fn green_button(ui: &mut Ui, text: &str) -> Response {
    colored_button(
        ui,
        text,
        GREEN,
        Color32::from_rgb(0x1a, 0x78, 0x41),
        Color32::WHITE,
        96.0,
    )
}

pub fn danger_button(ui: &mut Ui, text: &str) -> Response {
    colored_button(ui, text, RED, RED_HOVER, Color32::WHITE, 96.0)
}

pub fn secondary_button(ui: &mut Ui, text: &str) -> Response {
    colored_button(
        ui,
        text,
        Color32::from_rgb(0x4e, 0x50, 0x58),
        Color32::from_rgb(0x6d, 0x6f, 0x78),
        Color32::WHITE,
        96.0,
    )
}

pub fn link_button(ui: &mut Ui, text: &str) -> Response {
    colored_button(ui, text, Color32::TRANSPARENT, HOVER, TEXT_SOFT, 60.0)
}

/// Botão de ícone pequeno (barra de usuário / cabeçalho).
pub fn icon_button(
    ui: &mut Ui,
    icon: &str,
    tooltip: &str,
    active_color: Option<Color32>,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(4), SELECTED);
    }
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        icon,
        FontId::proportional(17.0),
        active_color.unwrap_or(if resp.hovered() { TEXT } else { MUTED }),
    );
    resp.on_hover_text(tooltip)
        .on_hover_cursor(CursorIcon::PointingHand)
}

/// Interruptor estilo Discord.
pub fn toggle(ui: &mut Ui, on: &mut bool) -> Response {
    let (rect, mut resp) = ui.allocate_exact_size(vec2(40.0, 24.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let t = ui.ctx().animate_bool(resp.id, *on);
    let bg = lerp_color(Color32::from_rgb(0x80, 0x84, 0x8e), GREEN, t);
    ui.painter().rect_filled(rect, CornerRadius::same(12), bg);
    let x = egui::lerp(rect.left() + 12.0..=rect.right() - 12.0, t);
    ui.painter()
        .circle_filled(pos2(x, rect.center().y), 9.0, Color32::WHITE);
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

/// Controle segmentado (ex.: 720p | 1080p | Nativa).
pub fn segmented(ui: &mut Ui, options: &[&str], selected: &mut usize) -> bool {
    let mut changed = false;
    egui::Frame::default()
        .fill(INPUT)
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::same(3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (i, opt) in options.iter().enumerate() {
                    let galley = ui.painter().layout_no_wrap(
                        opt.to_string(),
                        FontId::proportional(14.0),
                        TEXT,
                    );
                    let (rect, resp) =
                        ui.allocate_exact_size(vec2(galley.size().x + 24.0, 30.0), Sense::click());
                    let sel = *selected == i;
                    let bg = if sel {
                        SELECTED
                    } else if resp.hovered() {
                        HOVER
                    } else {
                        Color32::TRANSPARENT
                    };
                    ui.painter().rect_filled(rect, CornerRadius::same(4), bg);
                    let color = if sel { TEXT } else { MUTED };
                    ui.painter().text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        *opt,
                        FontId::proportional(14.0),
                        color,
                    );
                    if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() && !sel {
                        *selected = i;
                        changed = true;
                    }
                }
            });
        });
    changed
}

pub fn live_badge(ui: &mut Ui) {
    let galley =
        ui.painter()
            .layout_no_wrap("AO VIVO".into(), FontId::proportional(11.0), Color32::WHITE);
    let (rect, _) = ui.allocate_exact_size(galley.size() + vec2(10.0, 4.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(8), LIVE);
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, Color32::WHITE);
}

pub fn paint_live_badge(ui: &Ui, at: egui::Pos2) -> Rect {
    let galley =
        ui.painter()
            .layout_no_wrap("AO VIVO".into(), FontId::proportional(12.0), Color32::WHITE);
    let rect = Rect::from_min_size(at, galley.size() + vec2(12.0, 6.0));
    ui.painter().rect_filled(rect, CornerRadius::same(4), LIVE);
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, Color32::WHITE);
    rect
}

pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

pub fn text_input(ui: &mut Ui, value: &mut String, hint: &str, mono: bool) -> Response {
    let mut te = egui::TextEdit::singleline(value)
        .hint_text(hint)
        .desired_width(f32::INFINITY)
        .margin(egui::Margin::symmetric(10, 9));
    if mono {
        te = te.font(egui::TextStyle::Monospace);
    }
    ui.add(te)
}
