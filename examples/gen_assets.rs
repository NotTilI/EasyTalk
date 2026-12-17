//! Erzeugt alle Bild-Assets von EasyTalk prozedural (keine fremden Grafiken).
//!
//! Aufruf:  cargo run --example gen_assets
//!
//! Schreibt nach `assets/`:
//!   icon.png            – App-Icon 256x256
//!   icon.ico            – Windows-Icon (16 … 256 px)
//!   avatar_default.png  – Standard-Profilbild (Person ist available, hat aber kein eigenes Bild)
//!   avatar_offline.png  – Standard-Profilbild für Personen, die offline sind

use std::fs;
use std::path::Path;

type Rgba = [f32; 4];

struct Canvas {
    w: usize,
    h: usize,
    px: Vec<Rgba>,
}

impl Canvas {
    fn new(w: usize, h: usize) -> Self {
        Self { w, h, px: vec![[0.0; 4]; w * h] }
    }

    /// Füllt eine Form, beschrieben durch eine Signed-Distance-Function in Pixeln.
    /// `soft` > 0 erzeugt weiche Kanten (für Schatten).
    fn fill(&mut self, sdf: impl Fn(f32, f32) -> f32, color: impl Fn(f32, f32) -> Rgba, soft: f32) {
        for y in 0..self.h {
            for x in 0..self.w {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                let d = sdf(fx, fy);
                let cov = if soft > 0.0 {
                    smoothstep(soft, -soft, d)
                } else {
                    (0.5 - d).clamp(0.0, 1.0)
                };
                if cov <= 0.0 {
                    continue;
                }
                let c = color(fx, fy);
                let a = c[3] * cov;
                let dst = &mut self.px[y * self.w + x];
                let out_a = a + dst[3] * (1.0 - a);
                if out_a > 0.0 {
                    for i in 0..3 {
                        dst[i] = (c[i] * a + dst[i] * dst[3] * (1.0 - a)) / out_a;
                    }
                }
                dst[3] = out_a;
            }
        }
    }

    fn to_png(&self) -> Vec<u8> {
        let mut raw = Vec::with_capacity(self.w * self.h * 4);
        for p in &self.px {
            for v in p {
                raw.push((v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
            }
        }
        let img = image::RgbaImage::from_raw(self.w as u32, self.h as u32, raw).unwrap();
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn hex(c: u32, a: f32) -> Rgba {
    [
        ((c >> 16) & 0xff) as f32 / 255.0,
        ((c >> 8) & 0xff) as f32 / 255.0,
        (c & 0xff) as f32 / 255.0,
        a,
    ]
}

fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
        a[3] + (b[3] - a[3]) * t,
    ]
}

// ---------- Signed distance functions (Pixel-Einheiten) ----------

fn sd_circle(x: f32, y: f32, cx: f32, cy: f32, r: f32) -> f32 {
    ((x - cx).powi(2) + (y - cy).powi(2)).sqrt() - r
}

fn sd_round_rect(x: f32, y: f32, cx: f32, cy: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let qx = (x - cx).abs() - (hw - r);
    let qy = (y - cy).abs() - (hh - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

fn sd_capsule(x: f32, y: f32, ax: f32, ay: f32, bx: f32, by: f32, r: f32) -> f32 {
    let (pax, pay) = (x - ax, y - ay);
    let (bax, bay) = (bx - ax, by - ay);
    let h = ((pax * bax + pay * bay) / (bax * bax + bay * bay)).clamp(0.0, 1.0);
    let (dx, dy) = (pax - bax * h, pay - bay * h);
    (dx * dx + dy * dy).sqrt() - r
}

/// Signed distance zu einem (beliebigen) Polygon.
fn sd_polygon(x: f32, y: f32, v: &[(f32, f32)]) -> f32 {
    let n = v.len();
    let mut d = f32::MAX;
    let mut s = 1.0;
    let mut j = n - 1;
    for i in 0..n {
        let (ex, ey) = (v[j].0 - v[i].0, v[j].1 - v[i].1);
        let (wx, wy) = (x - v[i].0, y - v[i].1);
        let t = ((wx * ex + wy * ey) / (ex * ex + ey * ey)).clamp(0.0, 1.0);
        let (bx, by) = (wx - ex * t, wy - ey * t);
        d = d.min(bx * bx + by * by);
        let c1 = y >= v[i].1;
        let c2 = y < v[j].1;
        let c3 = ex * wy > ey * wx;
        if (c1 && c2 && c3) || (!c1 && !c2 && !c3) {
            s = -s;
        }
        j = i;
    }
    s * d.sqrt()
}

// ---------- Motive ----------

/// App-Icon: Verlaufs-Kachel mit Sprechblase und Sprach-Wellenform.
fn draw_icon(size: usize) -> Canvas {
    let s = size as f32 / 256.0;
    let mut c = Canvas::new(size, size);
    let top = hex(0x4f7cff, 1.0);
    let bottom = hex(0x8b5cf6, 1.0);

    // Hintergrund-Kachel
    c.fill(
        |x, y| sd_round_rect(x, y, 128.0 * s, 128.0 * s, 120.0 * s, 120.0 * s, 54.0 * s),
        |x, y| mix(top, bottom, (x + y) / (512.0 * s)),
        0.0,
    );
    // Glanz oben
    c.fill(
        |x, y| {
            sd_round_rect(x, y, 128.0 * s, 128.0 * s, 120.0 * s, 120.0 * s, 54.0 * s)
                .max(sd_circle(x, y, 128.0 * s, -150.0 * s, 260.0 * s))
        },
        |_, _| [1.0, 1.0, 1.0, 0.10],
        0.0,
    );

    let bubble = |x: f32, y: f32| {
        let body = sd_round_rect(x, y, 128.0 * s, 116.0 * s, 80.0 * s, 62.0 * s, 38.0 * s);
        let tail = sd_polygon(
            x,
            y,
            &[(72.0 * s, 150.0 * s), (62.0 * s, 206.0 * s), (122.0 * s, 170.0 * s)],
        );
        body.min(tail)
    };
    // Schatten
    if size >= 48 {
        c.fill(|x, y| bubble(x, y - 7.0 * s), |_, _| [0.08, 0.05, 0.25, 0.35], 9.0 * s);
    }
    // Sprechblase
    c.fill(bubble, |_, _| [1.0, 1.0, 1.0, 1.0], 0.0);

    // Wellenform
    let bars: [(f32, f32); 5] = [(-48.0, 12.0), (-24.0, 27.0), (0.0, 38.0), (24.0, 27.0), (48.0, 12.0)];
    let bar_r = if size <= 24 { 9.0 } else { 8.0 };
    for (dx, hh) in bars {
        let cx = (128.0 + dx) * s;
        c.fill(
            |x, y| sd_capsule(x, y, cx, (116.0 - hh) * s, cx, (116.0 + hh) * s, bar_r * s),
            |x, y| mix(top, bottom, (x + y) / (512.0 * s)),
            0.0,
        );
    }
    c
}

/// Personen-Silhouette in einem Kreis.
fn draw_avatar(size: usize, bg_a: Rgba, bg_b: Rgba, fg: Rgba) -> Canvas {
    let s = size as f32 / 128.0;
    let mut c = Canvas::new(size, size);
    let circle = move |x: f32, y: f32| sd_circle(x, y, 64.0 * s, 64.0 * s, 64.0 * s);
    c.fill(circle, |x, y| mix(bg_a, bg_b, (x + y) / (256.0 * s)), 0.0);
    // Kopf
    c.fill(|x, y| sd_circle(x, y, 64.0 * s, 51.0 * s, 22.0 * s), |_, _| fg, 0.0);
    // Oberkörper (am Avatar-Kreis abgeschnitten)
    c.fill(
        |x, y| sd_circle(x, y, 64.0 * s, 130.0 * s, 47.0 * s).max(circle(x, y)),
        |_, _| fg,
        0.0,
    );
    c
}

fn write_ico(path: &Path, sizes: &[usize]) {
    let images: Vec<(usize, Vec<u8>)> = sizes.iter().map(|&sz| (sz, draw_icon(sz).to_png())).collect();
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len();
    for (sz, data) in &images {
        let dim = if *sz >= 256 { 0u8 } else { *sz as u8 };
        out.push(dim);
        out.push(dim);
        out.push(0);
        out.push(0);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += data.len();
    }
    for (_, data) in &images {
        out.extend_from_slice(data);
    }
    fs::write(path, out).unwrap();
}

fn main() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    fs::create_dir_all(&dir).unwrap();

    fs::write(dir.join("icon.png"), draw_icon(256).to_png()).unwrap();
    write_ico(&dir.join("icon.ico"), &[16, 24, 32, 48, 64, 128, 256]);

    let avatar_default = draw_avatar(128, hex(0x5b8cff, 1.0), hex(0x8b5cf6, 1.0), hex(0xffffff, 0.95));
    fs::write(dir.join("avatar_default.png"), avatar_default.to_png()).unwrap();

    let avatar_offline = draw_avatar(128, hex(0x5d626e, 1.0), hex(0x4a4e58, 1.0), hex(0x9a9fab, 1.0));
    fs::write(dir.join("avatar_offline.png"), avatar_offline.to_png()).unwrap();

    println!("Assets geschrieben nach {}", dir.display());
}
