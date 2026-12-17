//! Bildschirmübertragung: Aufnahme (Windows: GDI, Linux: X11), Verkleinern,
//! JPEG-Kodierung – und Dekodieren empfangener Bilder in einem eigenen Thread.
//!
//! Alles läuft außerhalb des UI-Threads; die Oberfläche holt sich nur das jeweils
//! neueste fertige Bild ab.

use crate::identity::PeerId;
use crate::proto::MAX_SCREEN_FRAME;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub type Wake = Arc<dyn Fn() + Send + Sync>;
pub type FrameSink = Arc<dyn Fn(Vec<u8>) + Send + Sync>;

/// Größte Kantenlänge eines empfangenen Bildes (Schutz vor Speicher-Bomben).
const MAX_DIM: u32 = 8192;
/// Wie oft die eigene Vorschau aktualisiert wird.
const PREVIEW_EVERY: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
pub enum Quality {
    Low,
    #[default]
    Medium,
    High,
    Source,
}

impl Quality {
    pub const ALL: [Quality; 4] = [Quality::Low, Quality::Medium, Quality::High, Quality::Source];

    /// Höchste Bildhöhe (Seitenverhältnis bleibt erhalten).
    pub fn max_height(self) -> Option<u32> {
        match self {
            Quality::Low => Some(720),
            Quality::Medium => Some(1080),
            Quality::High => Some(1440),
            Quality::Source => None,
        }
    }

    fn jpeg_quality(self) -> u8 {
        match self {
            Quality::Low => 62,
            Quality::Medium => 72,
            Quality::High => 80,
            Quality::Source => 85,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Quality::Low => tr!("Niedrig (720p)", "Low (720p)"),
            Quality::Medium => tr!("Mittel (1080p)", "Medium (1080p)"),
            Quality::High => tr!("Hoch (1440p)", "High (1440p)"),
            Quality::Source => tr!("Original (volle Auflösung)", "Source (full resolution)"),
        }
    }
}

pub const FPS_CHOICES: [u8; 4] = [5, 15, 30, 60];

#[derive(Clone, Debug)]
pub struct Monitor {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

impl Monitor {
    pub fn label(&self, index: usize) -> String {
        let main = if self.primary { tr!(" · Hauptbildschirm", " · primary") } else { "" };
        let name = if self.name.is_empty() { String::new() } else { format!("{} · ", self.name) };
        trf!("Bildschirm {} ({name}{}×{}){main}", "Screen {} ({name}{}×{}){main}", index + 1, self.width, self.height)
    }
}

/// Ausgabegröße für eine Quelle bei gewählter Qualität.
pub fn target_size(w: u32, h: u32, q: Quality) -> (u32, u32) {
    match q.max_height() {
        Some(max) if h > max => {
            let tw = ((w as u64 * max as u64) / h as u64).max(1) as u32;
            (tw & !1, max)
        }
        _ => (w, h),
    }
}

/// Fertig dekodiertes Bild (RGBA).
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
    pub version: u64,
}

struct Capture {
    stop: Arc<AtomicBool>,
}

pub struct ScreenShared {
    /// Bilder anderer – nur für erwartete Sender (`expect`).
    remote: Mutex<HashMap<PeerId, Option<Frame>>>,
    /// Vorschau des eigenen Bildschirms.
    local: Mutex<Option<Frame>>,
    decoder: SyncSender<(PeerId, Vec<u8>)>,
    version: AtomicU64,
    capture: Mutex<Option<Capture>>,
    /// Wie viele gerade zuschauen (0 = nichts kodieren und senden).
    pub viewers: AtomicU32,
    /// Gemessene Bilder pro Sekunde (eigene Übertragung).
    pub fps: AtomicU32,
    pub error: Mutex<Option<String>>,
    wake: Wake,
}

impl ScreenShared {
    pub fn new(wake: Wake) -> Arc<Self> {
        let (tx, rx) = sync_channel::<(PeerId, Vec<u8>)>(3);
        let shared = Arc::new(Self {
            remote: Mutex::new(HashMap::new()),
            local: Mutex::new(None),
            decoder: tx,
            version: AtomicU64::new(1),
            capture: Mutex::new(None),
            viewers: AtomicU32::new(0),
            fps: AtomicU32::new(0),
            error: Mutex::new(None),
            wake,
        });
        let weak = Arc::downgrade(&shared);
        std::thread::Builder::new()
            .name("screen-decode".into())
            .spawn(move || {
                while let Ok((peer, jpeg)) = rx.recv() {
                    let Some(shared) = weak.upgrade() else { break };
                    if let Some((width, height, rgba)) = decode_jpeg(&jpeg) {
                        let version = shared.version.fetch_add(1, Ordering::Relaxed);
                        let mut remote = shared.remote.lock();
                        if let Some(slot) = remote.get_mut(&peer) {
                            *slot = Some(Frame { width, height, rgba, version });
                            drop(remote);
                            (shared.wake)();
                        }
                    }
                }
            })
            .expect("screen-decode thread");
        shared
    }

    /// Ab jetzt Bilder von `peer` annehmen.
    pub fn expect(&self, peer: PeerId) {
        self.remote.lock().entry(peer).or_insert(None);
    }

    /// Bilder von `peer` verwerfen (Übertragung beendet).
    pub fn forget(&self, peer: &PeerId) {
        self.remote.lock().remove(peer);
    }

    pub fn forget_all(&self) {
        self.remote.lock().clear();
    }

    /// Empfangenes JPEG zum Dekodieren einreihen (bei Stau verwerfen).
    pub fn push_remote(&self, peer: PeerId, jpeg: Vec<u8>) {
        if jpeg.len() > MAX_SCREEN_FRAME || !self.remote.lock().contains_key(&peer) {
            return;
        }
        let _ = self.decoder.try_send((peer, jpeg));
    }

    /// Ruft `f` mit dem neuesten Bild von `peer` auf, falls es neuer als `seen` ist.
    pub fn with_remote<R>(&self, peer: &PeerId, seen: u64, f: impl FnOnce(&Frame) -> R) -> Option<R> {
        let remote = self.remote.lock();
        match remote.get(peer) {
            Some(Some(fr)) if fr.version != seen => Some(f(fr)),
            _ => None,
        }
    }

    pub fn with_local<R>(&self, seen: u64, f: impl FnOnce(&Frame) -> R) -> Option<R> {
        let local = self.local.lock();
        match local.as_ref() {
            Some(fr) if fr.version != seen => Some(f(fr)),
            _ => None,
        }
    }

    pub fn is_capturing(&self) -> bool {
        self.capture.lock().is_some()
    }

    /// Startet die Aufnahme. `sink` bekommt jedes fertige JPEG.
    pub fn start_capture(self: &Arc<Self>, monitor: Monitor, quality: Quality, fps: u8, sink: FrameSink) {
        self.stop_capture();
        *self.error.lock() = None;
        let stop = Arc::new(AtomicBool::new(false));
        *self.capture.lock() = Some(Capture { stop: stop.clone() });
        let shared = self.clone();
        std::thread::Builder::new()
            .name("screen-capture".into())
            .spawn(move || {
                if let Err(e) = capture_loop(&shared, &stop, &monitor, quality, fps.clamp(1, 60), &sink) {
                    *shared.error.lock() = Some(e);
                    shared.capture.lock().take();
                    (shared.wake)();
                }
            })
            .expect("screen-capture thread");
    }

    pub fn stop_capture(&self) {
        if let Some(c) = self.capture.lock().take() {
            c.stop.store(true, Ordering::Relaxed);
        }
        *self.local.lock() = None;
        self.fps.store(0, Ordering::Relaxed);
    }
}

/// Aufnahme und Kodierung laufen in zwei Threads gleichzeitig: Während ein Bild
/// als JPEG kodiert wird, wird schon das nächste aufgenommen.
fn capture_loop(shared: &Arc<ScreenShared>, stop: &AtomicBool, monitor: &Monitor, quality: Quality, fps: u8, sink: &FrameSink) -> Result<(), String> {
    let mut cap = platform::Capturer::new(monitor)?;
    let interval = Duration::from_secs_f64(1.0 / fps as f64);
    let (tw, th) = target_size(monitor.width, monitor.height, quality);
    let (tx, rx) = sync_channel::<(usize, usize, Vec<u8>)>(1);
    let (back_tx, back_rx) = sync_channel::<Vec<u8>>(2);
    let encoder = {
        let shared = shared.clone();
        let sink = sink.clone();
        std::thread::Builder::new()
            .name("screen-encode".into())
            .spawn(move || encode_loop(&shared, quality, rx, back_tx, &sink))
            .map_err(|e| e.to_string())?
    };
    while !stop.load(Ordering::Relaxed) {
        let t0 = Instant::now();
        let (w, h, bgra) = cap.grab()?;
        // Puffer wiederverwenden, den der Kodierer zurückgegeben hat
        let mut scaled = back_rx.try_recv().unwrap_or_default();
        let (fw, fh) = if (tw, th) == (w as u32, h as u32) {
            scaled.clear();
            scaled.extend_from_slice(bgra);
            (w, h)
        } else {
            downscale(bgra, w, h, tw as usize, th as usize, &mut scaled);
            (tw as usize, th as usize)
        };
        if tx.send((fw, fh, scaled)).is_err() {
            break;
        }
        if let Some(rest) = interval.checked_sub(t0.elapsed()) {
            std::thread::sleep(rest);
        }
    }
    drop(tx);
    let _ = encoder.join();
    Ok(())
}

fn encode_loop(
    shared: &ScreenShared,
    quality: Quality,
    rx: std::sync::mpsc::Receiver<(usize, usize, Vec<u8>)>,
    back: SyncSender<Vec<u8>>,
    sink: &FrameSink,
) {
    let mut q = quality.jpeg_quality();
    let mut jpeg = Vec::new();
    let mut last_preview = Instant::now() - PREVIEW_EVERY;
    let (mut frames, mut window) = (0u32, Instant::now());
    while let Ok((fw, fh, scaled)) = rx.recv() {
        if shared.viewers.load(Ordering::Relaxed) > 0 {
            jpeg.clear();
            let enc = jpeg_encoder::Encoder::new(&mut jpeg, q);
            if enc.encode(&scaled, fw as u16, fh as u16, jpeg_encoder::ColorType::Bgra).is_ok() {
                if jpeg.len() > MAX_SCREEN_FRAME * 9 / 10 {
                    // zu groß: Qualität senken
                    q = q.saturating_sub(8).max(30);
                } else {
                    sink(jpeg.clone());
                }
            }
        }
        if last_preview.elapsed() >= PREVIEW_EVERY {
            last_preview = Instant::now();
            let mut rgba = scaled.clone();
            for px in rgba.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
                px[3] = 255;
            }
            let version = shared.version.fetch_add(1, Ordering::Relaxed);
            *shared.local.lock() = Some(Frame { width: fw, height: fh, rgba, version });
            (shared.wake)();
        }
        frames += 1;
        if window.elapsed() >= Duration::from_secs(1) {
            shared.fps.store(frames, Ordering::Relaxed);
            frames = 0;
            window = Instant::now();
        }
        let _ = back.try_send(scaled);
    }
}

/// Verkleinert BGRA-Pixel per Mittelwert über die Quellfläche (gut lesbarer Text),
/// verteilt auf mehrere Threads.
pub fn downscale(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize, dst: &mut Vec<u8>) {
    dst.clear();
    dst.resize(dw * dh * 4, 0);
    if dw == 0 || dh == 0 || sw == 0 || sh == 0 {
        return;
    }
    let xr: Vec<(usize, usize)> = (0..dw)
        .map(|x| {
            let x0 = x * sw / dw;
            (x0, ((x + 1) * sw / dw).max(x0 + 1).min(sw))
        })
        .collect();
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 8);
    let rows_per = dh.div_ceil(threads);
    std::thread::scope(|s| {
        for (ci, chunk) in dst.chunks_mut(rows_per * dw * 4).enumerate() {
            let xr = &xr;
            s.spawn(move || {
                for (ri, row) in chunk.chunks_mut(dw * 4).enumerate() {
                    let y = ci * rows_per + ri;
                    let y0 = y * sh / dh;
                    let y1 = ((y + 1) * sh / dh).max(y0 + 1).min(sh);
                    for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let (x0, x1) = xr[x];
                        let mut acc = [0u32; 4];
                        let mut n = 0u32;
                        for yy in y0..y1 {
                            let line = &src[(yy * sw + x0) * 4..(yy * sw + x1) * 4];
                            for p in line.as_chunks::<4>().0 {
                                acc[0] += p[0] as u32;
                                acc[1] += p[1] as u32;
                                acc[2] += p[2] as u32;
                                acc[3] += p[3] as u32;
                                n += 1;
                            }
                        }
                        for c in 0..4 {
                            px[c] = (acc[c] / n) as u8;
                        }
                    }
                }
            });
        }
    });
}

/// Dekodiert ein JPEG mit festen Grenzen (keine riesigen Bilder).
pub fn decode_jpeg(jpeg: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    use image::ImageDecoder;
    let mut dec = image::codecs::jpeg::JpegDecoder::new(std::io::Cursor::new(jpeg)).ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DIM);
    limits.max_image_height = Some(MAX_DIM);
    limits.max_alloc = Some(300 * 1024 * 1024);
    dec.set_limits(limits).ok()?;
    let img = image::DynamicImage::from_decoder(dec).ok()?.to_rgba8();
    let (w, h) = (img.width() as usize, img.height() as usize);
    Some((w, h, img.into_raw()))
}

pub fn monitors() -> Result<Vec<Monitor>, String> {
    let list = platform::monitors()?;
    if list.is_empty() {
        return Err(tr!("Kein Bildschirm gefunden", "No screen found").into());
    }
    Ok(list)
}

// ---------------------------------------------------------------- Windows

#[cfg(windows)]
mod platform {
    use super::Monitor;

    use windows_sys::Win32::Foundation::{BOOL, LPARAM, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EnumDisplayMonitors, GetDC, GetDIBits,
        GetMonitorInfoW, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
        HMONITOR, MONITORINFO, MONITORINFOEXW, SRCCOPY,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{DrawIconEx, GetCursorInfo, GetIconInfo, CURSORINFO, CURSOR_SHOWING, DI_NORMAL, ICONINFO};

    pub fn monitors() -> Result<Vec<Monitor>, String> {
        unsafe extern "system" fn cb(hmon: HMONITOR, _hdc: HDC, _rc: *mut RECT, data: LPARAM) -> BOOL {
            let list = &mut *(data as *mut Vec<Monitor>);
            let mut mi: MONITORINFOEXW = std::mem::zeroed();
            mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if GetMonitorInfoW(hmon, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO) != 0 {
                let r = mi.monitorInfo.rcMonitor;
                let len = mi.szDevice.iter().position(|&c| c == 0).unwrap_or(mi.szDevice.len());
                list.push(Monitor {
                    name: String::from_utf16_lossy(&mi.szDevice[..len]).trim_start_matches("\\\\.\\").to_string(),
                    x: r.left,
                    y: r.top,
                    width: (r.right - r.left).max(0) as u32,
                    height: (r.bottom - r.top).max(0) as u32,
                    primary: mi.monitorInfo.dwFlags & 1 != 0,
                });
            }
            1
        }
        let mut list: Vec<Monitor> = Vec::new();
        unsafe {
            EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(cb), &mut list as *mut Vec<Monitor> as LPARAM);
        }
        list.retain(|m| m.width > 0 && m.height > 0);
        list.sort_by_key(|m| (!m.primary, m.x, m.y));
        Ok(list)
    }

    pub struct Capturer {
        screen: HDC,
        mem: HDC,
        bmp: HBITMAP,
        x: i32,
        y: i32,
        w: usize,
        h: usize,
        buf: Vec<u8>,
    }

    // Die GDI-Handles werden nur im Aufnahme-Thread benutzt.
    unsafe impl Send for Capturer {}

    impl Capturer {
        pub fn new(m: &Monitor) -> Result<Self, String> {
            let err = || tr!("Bildschirmaufnahme nicht möglich", "Screen capture is not possible").to_string();
            unsafe {
                let screen = GetDC(std::ptr::null_mut());
                if screen.is_null() {
                    return Err(err());
                }
                let mem = CreateCompatibleDC(screen);
                let bmp = CreateCompatibleBitmap(screen, m.width as i32, m.height as i32);
                if mem.is_null() || bmp.is_null() {
                    if !bmp.is_null() {
                        DeleteObject(bmp as HGDIOBJ);
                    }
                    if !mem.is_null() {
                        DeleteDC(mem);
                    }
                    ReleaseDC(std::ptr::null_mut(), screen);
                    return Err(err());
                }
                Ok(Self {
                    screen,
                    mem,
                    bmp,
                    x: m.x,
                    y: m.y,
                    w: m.width as usize,
                    h: m.height as usize,
                    buf: vec![0u8; m.width as usize * m.height as usize * 4],
                })
            }
        }

        /// Nimmt den Bildschirm auf (BGRA, oben links beginnend), inkl. Mauszeiger.
        pub fn grab(&mut self) -> Result<(usize, usize, &[u8]), String> {
            unsafe {
                let old = SelectObject(self.mem, self.bmp as HGDIOBJ);
                let ok = BitBlt(self.mem, 0, 0, self.w as i32, self.h as i32, self.screen, self.x, self.y, SRCCOPY) != 0;
                if ok {
                    self.draw_cursor();
                }
                SelectObject(self.mem, old);
                if !ok {
                    // z. B. während der Sperrbildschirm aktiv ist – schwarzes Bild statt Abbruch
                    self.buf.fill(0);
                    return Ok((self.w, self.h, &self.buf));
                }
                let mut bi: BITMAPINFO = std::mem::zeroed();
                bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
                bi.bmiHeader.biWidth = self.w as i32;
                bi.bmiHeader.biHeight = -(self.h as i32);
                bi.bmiHeader.biPlanes = 1;
                bi.bmiHeader.biBitCount = 32;
                bi.bmiHeader.biCompression = BI_RGB;
                let lines = GetDIBits(self.mem, self.bmp, 0, self.h as u32, self.buf.as_mut_ptr().cast(), &mut bi, DIB_RGB_COLORS);
                if lines == 0 {
                    return Err(tr!("Bildschirmaufnahme fehlgeschlagen", "Screen capture failed").into());
                }
            }
            Ok((self.w, self.h, &self.buf))
        }

        unsafe fn draw_cursor(&self) {
            let mut ci: CURSORINFO = std::mem::zeroed();
            ci.cbSize = std::mem::size_of::<CURSORINFO>() as u32;
            if GetCursorInfo(&mut ci) == 0 || ci.flags & CURSOR_SHOWING == 0 || ci.hCursor.is_null() {
                return;
            }
            let mut ii: ICONINFO = std::mem::zeroed();
            if GetIconInfo(ci.hCursor, &mut ii) == 0 {
                return;
            }
            let cx = ci.ptScreenPos.x - ii.xHotspot as i32 - self.x;
            let cy = ci.ptScreenPos.y - ii.yHotspot as i32 - self.y;
            DrawIconEx(self.mem, cx, cy, ci.hCursor, 0, 0, 0, std::ptr::null_mut(), DI_NORMAL);
            if !ii.hbmMask.is_null() {
                DeleteObject(ii.hbmMask as HGDIOBJ);
            }
            if !ii.hbmColor.is_null() {
                DeleteObject(ii.hbmColor as HGDIOBJ);
            }
        }
    }

    impl Drop for Capturer {
        fn drop(&mut self) {
            unsafe {
                DeleteObject(self.bmp as HGDIOBJ);
                DeleteDC(self.mem);
                ReleaseDC(std::ptr::null_mut(), self.screen);
            }
        }
    }
}

// ---------------------------------------------------------------- Linux (X11)

#[cfg(target_os = "linux")]
mod platform {
    use super::Monitor;

    use x11rb::connection::Connection;
    use x11rb::protocol::randr::ConnectionExt as _;
    use x11rb::protocol::xproto::{ConnectionExt as _, ImageFormat};
    use x11rb::rust_connection::RustConnection;

    fn wayland() -> bool {
        std::env::var("XDG_SESSION_TYPE").map(|s| s.eq_ignore_ascii_case("wayland")).unwrap_or(false)
    }

    fn unsupported() -> String {
        tr!(
            "Bildschirmübertragung braucht eine X11-Sitzung (unter Wayland nicht unterstützt).",
            "Screen sharing needs an X11 session (not supported on Wayland)."
        )
        .into()
    }

    fn connect() -> Result<(RustConnection, u32, u16, u16), String> {
        if wayland() {
            return Err(unsupported());
        }
        let (conn, n) = x11rb::connect(None).map_err(|_| unsupported())?;
        let screen = &conn.setup().roots[n];
        let (root, w, h) = (screen.root, screen.width_in_pixels, screen.height_in_pixels);
        Ok((conn, root, w, h))
    }

    pub fn monitors() -> Result<Vec<Monitor>, String> {
        let (conn, root, w, h) = connect()?;
        let mut list = Vec::new();
        if let Some(reply) = conn.randr_get_monitors(root, true).ok().and_then(|c| c.reply().ok()) {
            for m in reply.monitors {
                let name = conn
                    .get_atom_name(m.name)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|a| String::from_utf8_lossy(&a.name).into_owned())
                    .unwrap_or_default();
                list.push(Monitor { name, x: m.x as i32, y: m.y as i32, width: m.width as u32, height: m.height as u32, primary: m.primary });
            }
        }
        if list.is_empty() {
            list.push(Monitor { name: "X11".into(), x: 0, y: 0, width: w as u32, height: h as u32, primary: true });
        }
        list.retain(|m| m.width > 0 && m.height > 0);
        list.sort_by_key(|m| (!m.primary, m.x, m.y));
        Ok(list)
    }

    pub struct Capturer {
        conn: RustConnection,
        root: u32,
        m: Monitor,
        buf: Vec<u8>,
    }

    impl Capturer {
        pub fn new(m: &Monitor) -> Result<Self, String> {
            let (conn, root, _, _) = connect()?;
            Ok(Self { conn, root, m: m.clone(), buf: Vec::new() })
        }

        pub fn grab(&mut self) -> Result<(usize, usize, &[u8]), String> {
            let fail = || tr!("Bildschirmaufnahme fehlgeschlagen", "Screen capture failed").to_string();
            let (w, h) = (self.m.width as usize, self.m.height as usize);
            let img = self
                .conn
                .get_image(ImageFormat::Z_PIXMAP, self.root, self.m.x as i16, self.m.y as i16, w as u16, h as u16, !0)
                .map_err(|_| fail())?
                .reply()
                .map_err(|_| fail())?;
            // 24/32 Bit Farbtiefe: 4 Bytes pro Pixel (BGRX)
            if img.data.len() < w * h * 4 {
                return Err(tr!("Farbtiefe des Bildschirms wird nicht unterstützt", "Screen color depth is not supported").into());
            }
            self.buf = img.data;
            self.buf.truncate(w * h * 4);
            Ok((w, h, &self.buf))
        }
    }
}

// ---------------------------------------------------------------- andere Systeme

#[cfg(not(any(windows, target_os = "linux")))]
mod platform {
    use super::Monitor;

    pub fn monitors() -> Result<Vec<Monitor>, String> {
        Err(crate::tr!("Auf diesem System nicht unterstützt", "Not supported on this system").into())
    }

    pub struct Capturer;

    impl Capturer {
        pub fn new(_m: &Monitor) -> Result<Self, String> {
            Err(crate::tr!("Auf diesem System nicht unterstützt", "Not supported on this system").into())
        }
        pub fn grab(&mut self) -> Result<(usize, usize, &[u8]), String> {
            unreachable!()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Messung: `cargo test --release screen_speed -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn screen_speed() {
        let m = monitors().unwrap().remove(0);
        let mut cap = platform::Capturer::new(&m).unwrap();
        for q in [Quality::Low, Quality::Medium, Quality::Source] {
            let (tw, th) = target_size(m.width, m.height, q);
            let (mut grab, mut scale, mut enc, mut bytes) = (0f64, 0f64, 0f64, 0usize);
            let n = 20;
            let mut scaled = Vec::new();
            for _ in 0..n {
                let t = Instant::now();
                let (w, h, px) = cap.grab().unwrap();
                let px = px.to_vec();
                grab += t.elapsed().as_secs_f64();
                let t = Instant::now();
                let (fw, fh) = if (tw as usize, th as usize) == (w, h) {
                    scaled = px;
                    (w, h)
                } else {
                    downscale(&px, w, h, tw as usize, th as usize, &mut scaled);
                    (tw as usize, th as usize)
                };
                scale += t.elapsed().as_secs_f64();
                let t = Instant::now();
                let mut out = Vec::new();
                jpeg_encoder::Encoder::new(&mut out, q.jpeg_quality()).encode(&scaled, fw as u16, fh as u16, jpeg_encoder::ColorType::Bgra).unwrap();
                enc += t.elapsed().as_secs_f64();
                bytes += out.len();
            }
            let ms = |s: f64| s / n as f64 * 1000.0;
            println!(
                "{:?} {}x{} -> {}x{}: Aufnahme {:.1} ms, Verkleinern {:.1} ms, JPEG {:.1} ms, {} KB/Bild, max ~{:.0} FPS",
                q,
                m.width,
                m.height,
                tw,
                th,
                ms(grab),
                ms(scale),
                ms(enc),
                bytes / n / 1024,
                1000.0 / (ms(grab) + ms(scale) + ms(enc))
            );
        }
    }

    #[test]
    fn target_size_keeps_aspect() {
        assert_eq!(target_size(3840, 2160, Quality::Medium), (1920, 1080));
        assert_eq!(target_size(1920, 1080, Quality::High), (1920, 1080));
        assert_eq!(target_size(2560, 1080, Quality::Low), (1706, 720));
        assert_eq!(target_size(5120, 1440, Quality::Source), (5120, 1440));
    }

    #[test]
    fn downscale_averages() {
        // 4x2 Pixel -> 2x1: jeweils Mittelwert aus 2x2
        let mut src = Vec::new();
        for v in [0u8, 100, 200, 40, 20, 60, 80, 120] {
            src.extend_from_slice(&[v, v, v, 255]);
        }
        let mut dst = Vec::new();
        downscale(&src, 4, 2, 2, 1, &mut dst);
        assert_eq!(dst, vec![45, 45, 45, 255, 110, 110, 110, 255]);
    }

    #[test]
    fn jpeg_roundtrip_and_garbage_is_rejected() {
        let (w, h) = (64usize, 48usize);
        let bgra: Vec<u8> = (0..w * h).flat_map(|i| [(i % 256) as u8, 80, 160, 255]).collect();
        let mut out = Vec::new();
        jpeg_encoder::Encoder::new(&mut out, 80).encode(&bgra, w as u16, h as u16, jpeg_encoder::ColorType::Bgra).unwrap();
        let (dw, dh, rgba) = decode_jpeg(&out).expect("dekodierbar");
        assert_eq!((dw, dh, rgba.len()), (w, h, w * h * 4));
        assert!(decode_jpeg(b"kein jpeg").is_none());
    }
}
