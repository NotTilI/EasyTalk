//! Wiederverwendbare UI-Bausteine: Avatare, Badges, Buttons, Texturen.

use super::theme::Palette;
use egui::epaint::{Mesh, Vertex};
use egui::{pos2, vec2, Align2, Color32, FontId, Painter, Pos2, Rect, Response, RichText, Sense, Shape, Stroke, TextureHandle, TextureId, Ui};
use std::collections::HashMap;

/// Zeichnet eine Textur kreisförmig zugeschnitten.
pub fn circle_image(painter: &Painter, center: Pos2, radius: f32, tex: TextureId) {
    let mut mesh = Mesh::with_texture(tex);
    let n = 48u32;
    mesh.vertices.push(Vertex { pos: center, uv: pos2(0.5, 0.5), color: Color32::WHITE });
    for i in 0..=n {
        let a = i as f32 / n as f32 * std::f32::consts::TAU;
        let (s, c) = a.sin_cos();
        mesh.vertices.push(Vertex {
            pos: center + vec2(c, s) * radius,
            uv: pos2(0.5 + 0.5 * c, 0.5 + 0.5 * s),
            color: Color32::WHITE,
        });
    }
    for i in 1..=n {
        mesh.add_triangle(0, i, i + 1);
    }
    painter.add(Shape::mesh(mesh));
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    None,
    Available,
    Offline,
}

/// Avatar mit Status-Punkt und optionalem "spricht gerade"-Ring.
pub fn avatar(ui: &mut Ui, tex: TextureId, size: f32, presence: Presence, speaking: bool, ring_bg: Color32, pal: &Palette) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    paint_avatar(ui.painter(), rect, tex, presence, speaking, ring_bg, pal);
    resp
}

pub fn paint_avatar(painter: &Painter, rect: Rect, tex: TextureId, presence: Presence, speaking: bool, ring_bg: Color32, pal: &Palette) {
    let size = rect.width();
    let c = rect.center();
    let r = size / 2.0;
    circle_image(painter, c, r, tex);
    // Kante glätten
    painter.circle_stroke(c, r, Stroke::new(1.0_f32, ring_bg.gamma_multiply(0.6)));
    if speaking {
        painter.circle_stroke(c, r + 1.5, Stroke::new(3.0_f32, pal.available));
    }
    draw_presence(painter, c + vec2(r * 0.72, r * 0.72), (size * 0.15).max(4.5), presence, ring_bg, pal);
}

pub fn draw_presence(painter: &Painter, pos: Pos2, r: f32, presence: Presence, ring_bg: Color32, pal: &Palette) {
    match presence {
        Presence::None => {}
        Presence::Available => {
            painter.circle_filled(pos, r + 2.5, ring_bg);
            painter.circle_filled(pos, r, pal.available);
        }
        Presence::Offline => {
            painter.circle_filled(pos, r + 2.5, ring_bg);
            painter.circle_filled(pos, r, pal.offline);
            painter.circle_filled(pos, r * 0.45, ring_bg);
        }
    }
}

/// Farbe aus einer Zahl (z. B. für Gruppen-Avatare).
pub fn seed_color(seed: u32, pal: &Palette) -> Color32 {
    let hue = (seed % 360) as f32 / 360.0;
    let (s, v) = if pal.dark { (0.55, 0.78) } else { (0.6, 0.82) };
    let rgb = egui::ecolor::Hsva::new(hue, s, v, 1.0).to_srgb();
    Color32::from_rgb(rgb[0], rgb[1], rgb[2])
}

/// Gruppen-Avatar: Farbkreis mit Initialen.
pub fn group_avatar(ui: &mut Ui, name: &str, seed: u32, size: f32, pal: &Palette) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    paint_group_avatar(ui.painter(), rect, name, seed, pal);
    resp
}

pub fn paint_group_avatar(painter: &Painter, rect: Rect, name: &str, seed: u32, pal: &Palette) {
    let c = rect.center();
    let r = rect.width() / 2.0;
    painter.circle_filled(c, r, seed_color(seed, pal));
    painter.text(
        c,
        Align2::CENTER_CENTER,
        crate::util::initials(name),
        FontId::proportional(r * 0.8),
        Color32::WHITE,
    );
}

/// Kleines Zahlen-Badge (ungelesen / Anfragen).
pub fn paint_badge(painter: &Painter, center: Pos2, n: usize, pal: &Palette) {
    let text = if n > 99 { "99+".to_string() } else { n.to_string() };
    let w = 8.0 + 7.0 * text.len() as f32;
    let rect = Rect::from_center_size(center, vec2(w.max(18.0), 18.0));
    painter.rect_filled(rect, 9, pal.danger);
    painter.text(rect.center(), Align2::CENTER_CENTER, text, FontId::proportional(11.0), Color32::WHITE);
}

pub fn section_label(ui: &mut Ui, text: &str, pal: &Palette) {
    ui.add_space(6.0);
    ui.label(RichText::new(text.to_uppercase()).size(11.0).strong().color(pal.text_faint));
}

/// Gefüllter Button in Akzentfarbe.
pub fn primary_button(ui: &mut Ui, text: &str, pal: &Palette) -> Response {
    ui.add(
        egui::Button::new(RichText::new(text).color(pal.on_accent).strong())
            .fill(pal.accent)
            .corner_radius(7)
            .min_size(vec2(0.0, 32.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn danger_button(ui: &mut Ui, text: &str, pal: &Palette) -> Response {
    ui.add(
        egui::Button::new(RichText::new(text).color(Color32::WHITE).strong())
            .fill(pal.danger)
            .corner_radius(7)
            .min_size(vec2(0.0, 32.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn secondary_button(ui: &mut Ui, text: &str, pal: &Palette) -> Response {
    ui.add(
        egui::Button::new(RichText::new(text).color(pal.text))
            .fill(pal.bg_input)
            .corner_radius(7)
            .min_size(vec2(0.0, 32.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Dekodiert ein (fremdes) Bild mit festen Grenzen – Schutz vor "Bild-Bomben",
/// die klein übertragen werden, aber riesig entpacken. Zu große Bilder werden
/// auf `max_side` verkleinert.
pub fn decode_image(bytes: &[u8], max_side: u32) -> Option<egui::ColorImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(12_000);
    limits.max_image_height = Some(12_000);
    limits.max_alloc = Some(400 * 1024 * 1024);
    reader.limits(limits);
    let mut img = reader.decode().ok()?;
    if img.width() > max_side || img.height() > max_side {
        img = img.thumbnail(max_side, max_side);
    }
    let img = img.to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()))
}

/// Dekodiert Bilddaten in eine Textur.
pub fn load_texture(ctx: &egui::Context, name: &str, bytes: &[u8]) -> Option<TextureHandle> {
    let color = decode_image(bytes, 1024)?;
    Some(ctx.load_texture(name, color, egui::TextureOptions::LINEAR))
}

/// Cache für Profilbilder (Schlüssel -> Revision + Textur).
#[derive(Default)]
pub struct TextureCache {
    map: HashMap<String, (u64, Option<TextureHandle>)>,
}

impl TextureCache {
    pub fn get(&mut self, ctx: &egui::Context, key: &str, rev: u64, bytes: Option<&[u8]>) -> Option<TextureId> {
        if let Some((r, tex)) = self.map.get(key) {
            if *r == rev {
                return tex.as_ref().map(|t| t.id());
            }
        }
        let tex = bytes.and_then(|b| load_texture(ctx, key, b));
        let id = tex.as_ref().map(|t| t.id());
        self.map.insert(key.to_string(), (rev, tex));
        id
    }
}
