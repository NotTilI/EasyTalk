//! Running in the background: start at login (autostart) and a tray icon that
//! keeps EasyTalk reachable while its window is closed.
//!
//! Closing the window only hides it. The network and event threads keep running,
//! so friends still see us as available and calls can come in. The tray icon
//! opens the window again or quits the app.

use crate::core::Core;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Command line flag used by the autostart entry.
pub const AUTOSTART_ARG: &str = "--autostart";

pub struct Background {
    core: Arc<Mutex<Core>>,
    ctx: Mutex<Option<egui::Context>>,
    /// Window handle (HWND) of the main window.
    #[cfg(windows)]
    hwnd: std::sync::atomic::AtomicIsize,
    /// Window hidden by us (only used where the OS can't be asked).
    #[cfg_attr(windows, allow(dead_code))]
    hidden: AtomicBool,
    tray_started: AtomicBool,
}

impl Background {
    pub fn new(core: Arc<Mutex<Core>>, start_hidden: bool) -> Arc<Self> {
        Arc::new(Self {
            core,
            ctx: Mutex::new(None),
            #[cfg(windows)]
            hwnd: std::sync::atomic::AtomicIsize::new(0),
            hidden: AtomicBool::new(start_hidden),
            tray_started: AtomicBool::new(false),
        })
    }

    /// Remembers the main window once it exists.
    pub fn set_window(&self, cc: &eframe::CreationContext<'_>) {
        *self.ctx.lock() = Some(cc.egui_ctx.clone());
        #[cfg(windows)]
        {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(h) = cc.window_handle() {
                if let RawWindowHandle::Win32(w) = h.as_raw() {
                    self.hwnd.store(w.hwnd.get(), Ordering::Relaxed);
                }
            }
        }
    }

    pub fn is_hidden(&self) -> bool {
        #[cfg(windows)]
        {
            let hwnd = self.hwnd.load(Ordering::Relaxed);
            // SAFETY: IsWindowVisible accepts any value, also invalid handles.
            hwnd != 0 && unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd as _) } == 0
        }
        #[cfg(not(windows))]
        {
            self.hidden.load(Ordering::Relaxed)
        }
    }

    /// Hides the window; the app keeps running.
    pub fn hide(&self) {
        self.hidden.store(true, Ordering::Relaxed);
        #[cfg(windows)]
        {
            let hwnd = self.hwnd.load(Ordering::Relaxed);
            if hwnd != 0 {
                use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};
                // SAFETY: plain Win32 call with our own window handle.
                unsafe { ShowWindow(hwnd as _, SW_HIDE) };
                return;
            }
        }
        if let Some(ctx) = self.ctx.lock().as_ref() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            // Wayland can't hide windows: at least get it out of the way
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
    }

    /// Shows the window again and brings it to the front.
    pub fn show(&self) {
        self.hidden.store(false, Ordering::Relaxed);
        #[cfg(windows)]
        {
            let hwnd = self.hwnd.load(Ordering::Relaxed);
            if hwnd != 0 {
                use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW};
                // SAFETY: plain Win32 calls with our own window handle.
                unsafe {
                    ShowWindow(hwnd as _, SW_SHOW);
                    if IsIconic(hwnd as _) != 0 {
                        ShowWindow(hwnd as _, SW_RESTORE);
                    }
                    SetForegroundWindow(hwnd as _);
                }
            }
        }
        if let Some(ctx) = self.ctx.lock().as_ref() {
            #[cfg(not(windows))]
            {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            ctx.request_repaint();
        }
    }

    /// Ends the app (from the tray menu): calls are hung up, connections closed.
    fn quit(&self) -> ! {
        self.core.lock().shutdown();
        std::thread::sleep(Duration::from_millis(300));
        std::process::exit(0);
    }

    /// Shows the tray icon (once).
    pub fn start_tray(self: &Arc<Self>) {
        if self.tray_started.swap(true, Ordering::Relaxed) {
            return;
        }
        tray::start(self.clone());
    }
}

/// App icon as RGBA in the given size (for the tray).
fn icon_rgba(size: u32) -> Option<Vec<u8>> {
    let img = image::load_from_memory(crate::assets::ICON_PNG).ok()?;
    Some(img.resize_exact(size, size, image::imageops::FilterType::Lanczos3).to_rgba8().into_raw())
}

fn menu_labels() -> (&'static str, &'static str) {
    (crate::tr!("EasyTalk öffnen", "Open EasyTalk"), crate::tr!("Beenden", "Quit"))
}

// ---------------------------------------------------------------- tray: Windows

#[cfg(windows)]
mod tray {
    use super::Background;
    use std::sync::{Arc, OnceLock};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::{Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    const WM_TRAY: u32 = WM_APP + 1;
    const ID_OPEN: usize = 1;
    const ID_QUIT: usize = 2;

    static BG: OnceLock<Arc<Background>> = OnceLock::new();
    static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn start(bg: Arc<Background>) {
        if BG.set(bg).is_err() {
            return;
        }
        let _ = std::thread::Builder::new().name("tray".into()).spawn(run);
    }

    fn notify_data(hwnd: HWND, icon: HICON) -> NOTIFYICONDATAW {
        // SAFETY: NOTIFYICONDATAW is plain data; all-zero is a valid start value.
        let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = icon;
        for (d, s) in nid.szTip.iter_mut().zip("EasyTalk".encode_utf16()) {
            *d = s;
        }
        nid
    }

    fn create_icon() -> HICON {
        // SAFETY: GetSystemMetrics has no preconditions.
        let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 64) as u32;
        let Some(rgba) = super::icon_rgba(size) else { return std::ptr::null_mut() };
        let bgra: Vec<u8> = rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], p[3]]).collect();
        let mask = vec![0u8; (size * size / 8) as usize];
        // SAFETY: both buffers have exactly the size CreateIcon expects for
        // `size`×`size` pixels (1 bit AND mask, 32 bit color).
        unsafe { CreateIcon(std::ptr::null_mut(), size as i32, size as i32, 1, 32, mask.as_ptr(), bgra.as_ptr()) }
    }

    fn run() {
        // SAFETY: standard Win32 window/message loop on this thread; all pointers
        // passed are valid for the duration of the calls.
        unsafe {
            let hinst = GetModuleHandleW(std::ptr::null());
            let class = wide("EasyTalkTray");
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(wndproc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: std::ptr::null_mut(),
                hCursor: std::ptr::null_mut(),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class.as_ptr(),
            };
            RegisterClassW(&wc);
            let _ = TASKBAR_CREATED.set(RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()));
            // a normal (hidden) top-level window: message-only windows don't get
            // the "TaskbarCreated" broadcast after Explorer restarts
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                class.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinst,
                std::ptr::null(),
            );
            if hwnd.is_null() {
                return;
            }
            let icon = create_icon();
            let nid = notify_data(hwnd, icon);
            Shell_NotifyIconW(NIM_ADD, &nid);
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            Shell_NotifyIconW(NIM_DELETE, &nid);
        }
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let Some(bg) = BG.get() else { return DefWindowProcW(hwnd, msg, wparam, lparam) };
        if Some(&msg) == TASKBAR_CREATED.get() {
            // Explorer restarted: add the icon again
            let nid = notify_data(hwnd, create_icon());
            Shell_NotifyIconW(NIM_ADD, &nid);
            return 0;
        }
        if msg == WM_TRAY {
            match lparam as u32 {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => bg.show(),
                WM_RBUTTONUP | WM_CONTEXTMENU => match context_menu(hwnd) {
                    ID_OPEN => bg.show(),
                    ID_QUIT => {
                        let nid = notify_data(hwnd, std::ptr::null_mut());
                        Shell_NotifyIconW(NIM_DELETE, &nid);
                        bg.quit();
                    }
                    _ => {}
                },
                _ => {}
            }
            return 0;
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    /// Shows the tray menu at the mouse position and returns the chosen entry.
    unsafe fn context_menu(hwnd: HWND) -> usize {
        let (open, quit) = super::menu_labels();
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return 0;
        }
        AppendMenuW(menu, MF_STRING, ID_OPEN, wide(open).as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(menu, MF_STRING, ID_QUIT, wide(quit).as_ptr());
        SetMenuDefaultItem(menu, ID_OPEN as u32, 0);
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        // required so the menu closes when clicking elsewhere
        SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY, pt.x, pt.y, 0, hwnd, std::ptr::null());
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
        cmd as usize
    }
}

// ---------------------------------------------------------------- tray: Linux

#[cfg(target_os = "linux")]
mod tray {
    use super::Background;
    use ksni::blocking::TrayMethods;
    use ksni::menu::StandardItem;
    use ksni::{Icon, MenuItem, ToolTip, Tray};
    use std::sync::Arc;

    struct EasyTray {
        bg: Arc<Background>,
        icons: Vec<Icon>,
    }

    impl Tray for EasyTray {
        fn id(&self) -> String {
            "easytalk".into()
        }
        fn title(&self) -> String {
            "EasyTalk".into()
        }
        fn icon_pixmap(&self) -> Vec<Icon> {
            self.icons.clone()
        }
        fn tool_tip(&self) -> ToolTip {
            ToolTip { title: "EasyTalk".into(), ..Default::default() }
        }
        fn activate(&mut self, _x: i32, _y: i32) {
            self.bg.show();
        }
        fn menu(&self) -> Vec<MenuItem<Self>> {
            let (open, quit) = super::menu_labels();
            vec![
                StandardItem { label: open.into(), activate: Box::new(|t: &mut Self| t.bg.show()), ..Default::default() }.into(),
                MenuItem::Separator,
                StandardItem { label: quit.into(), activate: Box::new(|t: &mut Self| t.bg.quit()), ..Default::default() }.into(),
            ]
        }
    }

    pub fn start(bg: Arc<Background>) {
        let icons = [22u32, 32, 48]
            .into_iter()
            .filter_map(|s| {
                let rgba = super::icon_rgba(s)?;
                // ARGB32 in network byte order
                let data = rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[3], p[0], p[1], p[2]]).collect();
                Some(Icon { width: s as i32, height: s as i32, data })
            })
            .collect();
        // Without a tray host (some desktops) the window simply stays reachable
        // through the taskbar / by starting EasyTalk again.
        if let Ok(handle) = (EasyTray { bg, icons }).spawn() {
            std::mem::forget(handle);
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod tray {
    pub fn start(_bg: std::sync::Arc<super::Background>) {}
}

// ---------------------------------------------------------------- autostart

/// Turns starting at login on or off. Only release builds register themselves,
/// so test builds never end up in the user's autostart.
pub fn set_autostart(enabled: bool) {
    if cfg!(debug_assertions) {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let _ = platform_autostart(enabled, &exe);
}

#[cfg(windows)]
fn platform_autostart(enabled: bool, exe: &std::path::Path) -> std::io::Result<()> {
    use windows_sys::Win32::System::Registry::{RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let name = wide("EasyTalk");
    // SAFETY: all strings are null-terminated UTF-16 and live during the calls;
    // the data length is given in bytes including the terminator.
    let r = unsafe {
        if enabled {
            let cmd = wide(&format!("\"{}\" {}", exe.display(), AUTOSTART_ARG));
            RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, cmd.as_ptr().cast(), (cmd.len() * 2) as u32)
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr())
        }
    };
    // ERROR_FILE_NOT_FOUND when deleting: nothing to remove
    if r == 0 || (!enabled && r == 2) {
        Ok(())
    } else {
        Err(std::io::Error::from_raw_os_error(r as i32))
    }
}

#[cfg(not(windows))]
fn platform_autostart(enabled: bool, exe: &std::path::Path) -> std::io::Result<()> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))
        .ok_or_else(|| std::io::Error::other("no home directory"))?;
    let file = base.join("autostart").join("easytalk.desktop");
    if !enabled {
        return match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    std::fs::create_dir_all(file.parent().unwrap_or(&base))?;
    std::fs::write(&file, desktop_entry(exe))
}

/// Autostart entry (freedesktop Desktop Entry).
#[cfg_attr(windows, allow(dead_code))]
fn desktop_entry(exe: &std::path::Path) -> String {
    // quoting rules of the Exec key: inside quotes, " ` $ \ are escaped
    let mut quoted = String::from("\"");
    for c in exe.to_string_lossy().chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    quoted.push('"');
    format!(
        "[Desktop Entry]\nType=Application\nName=EasyTalk\nExec={quoted} {AUTOSTART_ARG}\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn desktop_entry_quotes_the_path() {
        let e = super::desktop_entry(std::path::Path::new("/home/a b/Apps/$Easy\"Talk"));
        assert!(e.contains("Exec=\"/home/a b/Apps/\\$Easy\\\"Talk\" --autostart\n"), "{e}");
        assert!(e.starts_with("[Desktop Entry]\n"));
    }

    /// Writes the real autostart entry, reads it back and removes it again:
    /// `cargo test autostart_entry_roundtrip -- --ignored`
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn autostart_entry_roundtrip() {
        let exe = std::path::Path::new(r"C:\Test Dir\EasyTalk.exe");
        let query = || {
            let out = std::process::Command::new("reg")
                .args(["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", "EasyTalk"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).to_string()
        };
        super::platform_autostart(true, exe).unwrap();
        assert!(query().contains(r#""C:\Test Dir\EasyTalk.exe" --autostart"#), "{}", query());
        super::platform_autostart(false, exe).unwrap();
        assert!(!query().contains("EasyTalk.exe"));
        // removing twice is fine
        super::platform_autostart(false, exe).unwrap();
    }

    #[test]
    fn tray_icon_can_be_rendered() {
        let px = super::icon_rgba(32).expect("icon");
        assert_eq!(px.len(), 32 * 32 * 4);
    }
}
