//! Color palettes for dark and light mode.

use crate::store::ThemeChoice;
use egui::{Color32, CornerRadius, FontFamily, FontId, Stroke, TextStyle};

#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub bg_sidebar: Color32,
    pub bg_main: Color32,
    pub bg_header: Color32,
    pub bg_input: Color32,
    pub bg_hover: Color32,
    pub bg_selected: Color32,
    pub bg_card: Color32,
    pub bg_call: Color32,
    pub border: Color32,
    pub text: Color32,
    pub text_weak: Color32,
    pub text_faint: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub on_accent: Color32,
    pub available: Color32,
    pub offline: Color32,
    pub danger: Color32,
    pub danger_hover: Color32,
}

const fn hex(c: u32) -> Color32 {
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

pub fn palette(theme: ThemeChoice) -> Palette {
    match theme {
        ThemeChoice::Dark => Palette {
            dark: true,
            bg_sidebar: hex(0x16181d),
            bg_main: hex(0x1e2127),
            bg_header: hex(0x1e2127),
            bg_input: hex(0x2a2e36),
            bg_hover: hex(0x252930),
            bg_selected: hex(0x2e3440),
            bg_card: hex(0x24282f),
            bg_call: hex(0x121418),
            border: hex(0x2c3038),
            text: hex(0xe8eaf0),
            text_weak: hex(0xa3a9b6),
            text_faint: hex(0x6d7380),
            accent: hex(0x5b8cff),
            accent_hover: hex(0x739dff),
            on_accent: Color32::WHITE,
            available: hex(0x3ecf8e),
            offline: hex(0x6f7684),
            danger: hex(0xec4b57),
            danger_hover: hex(0xff5f6b),
        },
        ThemeChoice::Light => Palette {
            dark: false,
            bg_sidebar: hex(0xeff1f5),
            bg_main: hex(0xffffff),
            bg_header: hex(0xffffff),
            bg_input: hex(0xeceff4),
            bg_hover: hex(0xe4e8ef),
            bg_selected: hex(0xd9e1f0),
            bg_card: hex(0xffffff),
            bg_call: hex(0xe6eaf2),
            border: hex(0xdde1e8),
            text: hex(0x1b1e25),
            text_weak: hex(0x575e6b),
            text_faint: hex(0x9198a5),
            accent: hex(0x3d6df2),
            accent_hover: hex(0x2f5ee0),
            on_accent: Color32::WHITE,
            available: hex(0x1fa463),
            offline: hex(0x9aa0ab),
            danger: hex(0xd83a45),
            danger_hover: hex(0xc22f3a),
        },
    }
}

/// Applies the palette to the egui style.
pub fn apply(ctx: &egui::Context, theme: ThemeChoice) {
    let p = palette(theme);
    let mut v = if p.dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    v.panel_fill = p.bg_main;
    v.window_fill = p.bg_card;
    v.window_stroke = Stroke::new(1.0_f32, p.border);
    v.window_corner_radius = CornerRadius::same(12);
    v.menu_corner_radius = CornerRadius::same(8);
    v.extreme_bg_color = p.bg_input;
    v.faint_bg_color = p.bg_hover;
    v.code_bg_color = p.bg_input;
    v.hyperlink_color = p.accent;
    v.error_fg_color = p.danger;
    v.selection.bg_fill = p.accent.gamma_multiply(0.45);
    v.selection.stroke = Stroke::new(1.0_f32, p.accent);
    v.text_cursor.stroke = Stroke::new(2.0_f32, p.accent);
    v.popup_shadow = egui::Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(if p.dark { 110 } else { 40 }) };
    v.window_shadow = egui::Shadow { offset: [0, 8], blur: 28, spread: 0, color: Color32::from_black_alpha(if p.dark { 140 } else { 50 }) };

    let r = CornerRadius::same(7);
    v.widgets.noninteractive.bg_fill = p.bg_card;
    v.widgets.noninteractive.weak_bg_fill = p.bg_card;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.border);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text);
    v.widgets.noninteractive.corner_radius = r;

    v.widgets.inactive.bg_fill = p.bg_input;
    v.widgets.inactive.weak_bg_fill = p.bg_input;
    v.widgets.inactive.bg_stroke = Stroke::NONE;
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, p.text);
    v.widgets.inactive.corner_radius = r;

    v.widgets.hovered.bg_fill = p.bg_selected;
    v.widgets.hovered.weak_bg_fill = p.bg_selected;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.accent.gamma_multiply(0.6));
    v.widgets.hovered.fg_stroke = Stroke::new(1.5_f32, p.text);
    v.widgets.hovered.corner_radius = r;

    v.widgets.active.bg_fill = p.accent;
    v.widgets.active.weak_bg_fill = p.accent;
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, p.accent);
    v.widgets.active.fg_stroke = Stroke::new(1.5_f32, p.on_accent);
    v.widgets.active.corner_radius = r;

    v.widgets.open = v.widgets.hovered;

    ctx.set_visuals_of(if p.dark { egui::Theme::Dark } else { egui::Theme::Light }, v);
    ctx.set_theme(if p.dark { egui::Theme::Dark } else { egui::Theme::Light });

    ctx.all_styles_mut(|s| {
        s.text_styles = [
            (TextStyle::Heading, FontId::new(20.0, FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(14.5, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(14.0, FontFamily::Proportional)),
            (TextStyle::Small, FontId::new(11.5, FontFamily::Proportional)),
            (TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace)),
        ]
        .into();
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(12.0, 6.0);
        s.spacing.interact_size.y = 30.0;
        s.spacing.scroll.bar_width = 6.0;
        s.spacing.scroll.floating = true;
        // labels are not selectable by default; message text opts in explicitly
        s.interaction.selectable_labels = false;
    });
}
