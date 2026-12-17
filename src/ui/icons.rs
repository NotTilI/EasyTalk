//! Selbst gezeichnete Vektor-Icons (keine Icon-Fonts oder fremden Grafiken).

use egui::epaint::{PathShape, PathStroke};
use egui::{pos2, vec2, Color32, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, Ui};
use std::f32::consts::{PI, TAU};

#[allow(dead_code)] // vollständiges Icon-Set, nicht alle überall genutzt
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Icon {
    Phone,
    PhoneOff,
    Mic,
    MicOff,
    Headphones,
    HeadphonesOff,
    Gear,
    Plus,
    UserPlus,
    UserMinus,
    Users,
    User,
    Chat,
    Send,
    Sun,
    Moon,
    Pencil,
    Close,
    Check,
    Leave,
    Copy,
    Image,
    Paperclip,
    Screen,
    ScreenOff,
    Download,
    File,
    Expand,
    Folder,
}

pub fn paint(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let w = rect.width();
    let sw = (w * 0.085).max(1.4);
    let stroke = Stroke::new(sw, color);
    let p = |x: f32, y: f32| pos2(rect.left() + x * w, rect.top() + y * rect.height());
    let line = |a: Pos2, b: Pos2| painter.line_segment([a, b], stroke);
    let poly = |pts: Vec<Pos2>, closed: bool| {
        let shape = if closed {
            PathShape::closed_line(pts, PathStroke::new(sw, color))
        } else {
            PathShape::line(pts, PathStroke::new(sw, color))
        };
        painter.add(Shape::Path(shape));
    };
    let arc = |cx: f32, cy: f32, rx: f32, ry: f32, a0: f32, a1: f32| -> Vec<Pos2> {
        let n = 24;
        (0..=n)
            .map(|i| {
                let a = a0 + (a1 - a0) * i as f32 / n as f32;
                p(cx + rx * a.cos(), cy + ry * a.sin())
            })
            .collect()
    };
    let user = |cx: f32, scale: f32| {
        painter.circle_stroke(p(cx, 0.34), 0.16 * w * scale, stroke);
        poly(arc(cx, 0.88, 0.3 * scale, 0.26 * scale, PI, TAU), false);
    };
    let slash = || line(p(0.16, 0.14), p(0.84, 0.86));

    match icon {
        Icon::Plus => {
            line(p(0.5, 0.2), p(0.5, 0.8));
            line(p(0.2, 0.5), p(0.8, 0.5));
        }
        Icon::Close => {
            line(p(0.26, 0.26), p(0.74, 0.74));
            line(p(0.74, 0.26), p(0.26, 0.74));
        }
        Icon::Check => poly(vec![p(0.2, 0.52), p(0.42, 0.74), p(0.8, 0.3)], false),
        Icon::Chat => {
            painter.rect_stroke(
                Rect::from_min_max(p(0.14, 0.18), p(0.86, 0.7)),
                (0.16 * w) as u8,
                stroke,
                egui::StrokeKind::Middle,
            );
            poly(vec![p(0.3, 0.7), p(0.26, 0.86), p(0.48, 0.7)], false);
        }
        Icon::Send => {
            poly(vec![p(0.14, 0.16), p(0.88, 0.5), p(0.14, 0.84), p(0.28, 0.5)], true);
            line(p(0.28, 0.5), p(0.56, 0.5));
        }
        Icon::User => user(0.5, 1.0),
        Icon::UserPlus => {
            user(0.4, 0.95);
            line(p(0.8, 0.3), p(0.8, 0.58));
            line(p(0.66, 0.44), p(0.94, 0.44));
        }
        Icon::UserMinus => {
            user(0.4, 0.95);
            line(p(0.66, 0.44), p(0.94, 0.44));
        }
        Icon::Users => {
            painter.circle_stroke(p(0.68, 0.32), 0.12 * w, stroke);
            poly(arc(0.72, 0.84, 0.22, 0.22, PI * 1.35, TAU), false);
            user(0.38, 0.92);
        }
        Icon::Gear => {
            let n = 32;
            let pts: Vec<Pos2> = (0..n)
                .map(|i| {
                    let a = (i as f32 + 0.5) / n as f32 * TAU;
                    let r = if (i % 4) < 2 { 0.42 } else { 0.31 };
                    p(0.5 + r * a.cos(), 0.5 + r * a.sin())
                })
                .collect();
            poly(pts, true);
            painter.circle_stroke(p(0.5, 0.5), 0.12 * w, stroke);
        }
        Icon::Sun => {
            painter.circle_stroke(p(0.5, 0.5), 0.17 * w, stroke);
            for i in 0..8 {
                let a = i as f32 / 8.0 * TAU;
                let (c, s) = (a.cos(), a.sin());
                line(p(0.5 + 0.28 * c, 0.5 + 0.28 * s), p(0.5 + 0.4 * c, 0.5 + 0.4 * s));
            }
        }
        Icon::Moon => poly(crescent(&p), true),
        Icon::Pencil => {
            poly(vec![p(0.2, 0.8), p(0.25, 0.62), p(0.66, 0.21), p(0.79, 0.34), p(0.38, 0.75)], true);
            line(p(0.57, 0.3), p(0.7, 0.43));
        }
        Icon::Leave => {
            poly(vec![p(0.48, 0.18), p(0.18, 0.18), p(0.18, 0.82), p(0.48, 0.82)], false);
            line(p(0.38, 0.5), p(0.86, 0.5));
            poly(vec![p(0.7, 0.34), p(0.86, 0.5), p(0.7, 0.66)], false);
        }
        Icon::Copy => {
            painter.rect_stroke(
                Rect::from_min_max(p(0.32, 0.32), p(0.84, 0.84)),
                (0.08 * w) as u8,
                stroke,
                egui::StrokeKind::Middle,
            );
            poly(vec![p(0.18, 0.66), p(0.18, 0.18), p(0.66, 0.18)], false);
        }
        Icon::Image => {
            painter.rect_stroke(
                Rect::from_min_max(p(0.14, 0.2), p(0.86, 0.8)),
                (0.08 * w) as u8,
                stroke,
                egui::StrokeKind::Middle,
            );
            poly(vec![p(0.16, 0.72), p(0.4, 0.48), p(0.58, 0.64), p(0.7, 0.54), p(0.84, 0.68)], false);
            painter.circle_filled(p(0.66, 0.36), 0.065 * w, color);
        }
        Icon::Paperclip => {
            // äußere Schleife: rechts runter, unten herum, links hoch, oben herum
            let mut outer = vec![p(0.66, 0.36)];
            outer.extend(arc(0.5, 0.68, 0.16, 0.16, 0.0, PI));
            outer.extend(arc(0.5, 0.3, 0.16, 0.16, PI, TAU));
            outer.push(p(0.66, 0.36));
            poly(outer, false);
            // innere Schleife
            let mut inner = vec![p(0.56, 0.38)];
            inner.extend(arc(0.5, 0.66, 0.06, 0.06, 0.0, PI));
            inner.push(p(0.44, 0.42));
            poly(inner, false);
        }
        Icon::Screen | Icon::ScreenOff => {
            painter.rect_stroke(
                Rect::from_min_max(p(0.12, 0.18), p(0.88, 0.68)),
                (0.06 * w) as u8,
                stroke,
                egui::StrokeKind::Middle,
            );
            line(p(0.5, 0.68), p(0.5, 0.82));
            line(p(0.32, 0.84), p(0.68, 0.84));
            if icon == Icon::ScreenOff {
                slash();
            } else {
                // Pfeil nach oben: "teilen"
                line(p(0.5, 0.58), p(0.5, 0.3));
                poly(vec![p(0.39, 0.4), p(0.5, 0.29), p(0.61, 0.4)], false);
            }
        }
        Icon::Download => {
            line(p(0.5, 0.14), p(0.5, 0.62));
            poly(vec![p(0.32, 0.46), p(0.5, 0.64), p(0.68, 0.46)], false);
            poly(vec![p(0.16, 0.66), p(0.16, 0.84), p(0.84, 0.84), p(0.84, 0.66)], false);
        }
        Icon::File => {
            poly(vec![p(0.24, 0.12), p(0.58, 0.12), p(0.78, 0.32), p(0.78, 0.88), p(0.24, 0.88)], true);
            poly(vec![p(0.58, 0.12), p(0.58, 0.32), p(0.78, 0.32)], false);
            line(p(0.36, 0.52), p(0.66, 0.52));
            line(p(0.36, 0.66), p(0.66, 0.66));
        }
        Icon::Expand => {
            poly(vec![p(0.16, 0.38), p(0.16, 0.16), p(0.38, 0.16)], false);
            poly(vec![p(0.62, 0.16), p(0.84, 0.16), p(0.84, 0.38)], false);
            poly(vec![p(0.84, 0.62), p(0.84, 0.84), p(0.62, 0.84)], false);
            poly(vec![p(0.38, 0.84), p(0.16, 0.84), p(0.16, 0.62)], false);
        }
        Icon::Folder => {
            poly(vec![p(0.12, 0.26), p(0.4, 0.26), p(0.48, 0.36), p(0.88, 0.36), p(0.88, 0.8), p(0.12, 0.8)], true);
        }
        Icon::Mic | Icon::MicOff => {
            painter.rect_stroke(
                Rect::from_min_max(p(0.38, 0.12), p(0.62, 0.6)),
                (0.12 * w) as u8,
                stroke,
                egui::StrokeKind::Middle,
            );
            poly(arc(0.5, 0.46, 0.24, 0.24, 0.0, PI), false);
            line(p(0.5, 0.7), p(0.5, 0.86));
            line(p(0.36, 0.86), p(0.64, 0.86));
            if icon == Icon::MicOff {
                slash();
            }
        }
        Icon::Headphones | Icon::HeadphonesOff => {
            poly(arc(0.5, 0.58, 0.33, 0.36, PI, TAU), false);
            for x in [0.14, 0.7] {
                painter.rect_filled(Rect::from_min_max(p(x, 0.56), p(x + 0.16, 0.84)), (0.05 * w) as u8, color);
            }
            if icon == Icon::HeadphonesOff {
                slash();
            }
        }
        Icon::Phone | Icon::PhoneOff => handset(painter, rect, color, if icon == Icon::Phone { -PI * 0.25 } else { 0.0 }),
    }
}

/// Telefonhörer (gefüllt), um `rot` um die Mitte gedreht.
fn handset(painter: &Painter, rect: Rect, color: Color32, rot: f32) {
    let w = rect.width();
    let c = rect.center();
    let (sr, cr) = rot.sin_cos();
    let tf = |x: f32, y: f32| {
        let (dx, dy) = ((x - 0.5) * w, (y - 0.5) * w);
        pos2(c.x + dx * cr - dy * sr, c.y + dx * sr + dy * cr)
    };
    // Bügel
    let pts: Vec<Pos2> = (0..=24)
        .map(|i| {
            let a = (200.0 + 140.0 * i as f32 / 24.0).to_radians();
            tf(0.5 + 0.31 * a.cos(), 0.66 + 0.31 * a.sin())
        })
        .collect();
    painter.add(Shape::Path(PathShape::line(pts, PathStroke::new(0.15 * w, color))));
    // Hör- und Sprechmuschel
    for cx in [0.21, 0.79] {
        let (hw, hh) = (0.12, 0.08);
        let corners = [(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)];
        let pts: Vec<Pos2> = corners.iter().map(|(dx, dy)| tf(cx + dx, 0.6 + dy)).collect();
        painter.add(Shape::convex_polygon(pts, color, Stroke::NONE));
        for (dx, dy) in corners {
            painter.circle_filled(tf(cx + dx * 0.75, 0.6 + dy * 0.6), 0.04 * w, color);
        }
    }
}

/// Mondsichel als geschlossener Umriss.
fn crescent(p: &impl Fn(f32, f32) -> Pos2) -> Vec<Pos2> {
    let (ax, ay, ar) = (0.5f32, 0.52f32, 0.34f32);
    let (bx, by, br) = (0.68f32, 0.36f32, 0.28f32);
    let n = 96;
    let ring = |cx: f32, cy: f32, r: f32, keep: &dyn Fn(f32, f32) -> bool| -> Vec<(f32, f32)> {
        let flags: Vec<((f32, f32), bool)> = (0..n)
            .map(|i| {
                let a = i as f32 / n as f32 * TAU;
                let pt = (cx + r * a.cos(), cy + r * a.sin());
                (pt, keep(pt.0, pt.1))
            })
            .collect();
        // zusammenhängenden Bogen ab dem ersten "behalten" nach einer Lücke
        let start = (0..n).find(|&i| flags[i].1 && !flags[(i + n - 1) % n].1).unwrap_or(0);
        (0..n).map(|k| flags[(start + k) % n]).take_while(|f| f.1).map(|f| f.0).collect()
    };
    let outer = ring(ax, ay, ar, &|x, y| ((x - bx).powi(2) + (y - by).powi(2)).sqrt() > br);
    let mut inner = ring(bx, by, br, &|x, y| ((x - ax).powi(2) + (y - ay).powi(2)).sqrt() < ar);
    if let (Some(o_last), Some(i_first), Some(i_last)) = (outer.last(), inner.first(), inner.last()) {
        let d = |a: &(f32, f32), b: &(f32, f32)| (a.0 - b.0).powi(2) + (a.1 - b.1).powi(2);
        if d(o_last, i_last) < d(o_last, i_first) {
            inner.reverse();
        }
    }
    outer.into_iter().chain(inner).map(|(x, y)| p(x, y)).collect()
}

/// Runder Icon-Button mit Hover-Hintergrund.
pub fn button(ui: &mut Ui, icon: Icon, size: f32, color: Color32, hover_bg: Color32, tooltip: &str) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    let resp = resp.on_hover_text(tooltip).on_hover_cursor(egui::CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        if resp.hovered() {
            ui.painter().rect_filled(rect, (size * 0.25) as u8, hover_bg);
        }
        let inner = rect.shrink(size * 0.2);
        paint(ui.painter(), inner, icon, color);
    }
    resp
}

/// Gefüllter runder Button (z. B. Anruf annehmen/auflegen).
pub fn round_button(ui: &mut Ui, icon: Icon, size: f32, fill: Color32, fill_hover: Color32, fg: Color32, tooltip: &str) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    let resp = resp.on_hover_text(tooltip).on_hover_cursor(egui::CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        let f = if resp.hovered() { fill_hover } else { fill };
        ui.painter().circle_filled(rect.center(), size / 2.0, f);
        paint(ui.painter(), rect.shrink(size * 0.26), icon, fg);
    }
    resp
}
