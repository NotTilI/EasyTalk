// No console window in release builds on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod account;
mod assets;
mod audio;
mod background;
mod core;
#[macro_use]
mod i18n;
mod identity;
mod net;
mod proto;
mod screen;
mod store;
mod ui;
mod update;
mod util;

use crate::audio::AudioShared;
use crate::core::{Core, ToastKind};
use crate::identity::{Identity, Loaded};
use crate::net::{NetCmd, NetConfig};
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::Duration;

/// `--profile NAME` only exists in debug builds (testing several instances).
/// The release app has exactly one account per PC.
fn parse_profile() -> Option<String> {
    if !cfg!(debug_assertions) {
        return None;
    }
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--profile" {
            return args.next();
        }
        if let Some(p) = a.strip_prefix("--profile=") {
            return Some(p.to_string());
        }
    }
    None
}

fn fatal(msg: &str) -> ! {
    rfd::MessageDialog::new().set_title("EasyTalk").set_description(msg).set_level(rfd::MessageLevel::Error).show();
    std::process::exit(1);
}

fn main() -> eframe::Result<()> {
    update::cleanup();
    let after_update = std::env::args().any(|a| a == "--after-update");
    let autostarted = std::env::args().any(|a| a == background::AUTOSTART_ARG);
    let profile = parse_profile();
    let dir = account::data_dir(profile.as_deref());
    if let Err(e) = account::ensure_dir(&dir) {
        i18n::set(i18n::system());
        fatal(&trf!("Datenordner konnte nicht angelegt werden: {e}", "Could not create the data folder: {e}"));
    }
    if profile.is_none() {
        account::migrate_legacy(&dir);
    }

    // only one instance per PC
    // After an update the old version may still be running briefly – wait for it.
    let mut lock = account::single_instance(&dir);
    if after_update {
        for _ in 0..60 {
            if lock.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
            lock = account::single_instance(&dir);
        }
    }
    let Some(_instance_lock) = lock else {
        if !account::focus_existing_window() {
            i18n::set(i18n::system());
            rfd::MessageDialog::new()
                .set_title("EasyTalk")
                .set_description(tr!("EasyTalk läuft bereits auf diesem PC.", "EasyTalk is already running on this PC."))
                .show();
        }
        return Ok(());
    };

    let store = store::Store::load(&dir);
    i18n::set(store.config.settings.language.unwrap_or_else(i18n::system));
    let (identity, loaded) = match Identity::load_or_create(&dir.join("identity.json")) {
        Ok(x) => x,
        Err(e) => fatal(&trf!("Konto konnte nicht gespeichert werden: {e}", "Could not save the account: {e}")),
    };
    let settings = store.config.settings.clone();
    // keep the autostart entry in line with the setting (also fixes a moved exe)
    if profile.is_none() {
        background::set_autostart(settings.autostart);
    }
    // started at login: stay in the tray until the user opens the window
    let start_hidden = autostarted && settings.background && !store.config.name.is_empty();

    // repaint hook: set as soon as the window exists.
    let ctx_slot: Arc<Mutex<Option<egui::Context>>> = Arc::new(Mutex::new(None));
    let wake: net::Wake = {
        let slot = ctx_slot.clone();
        Arc::new(move || {
            if let Some(c) = slot.lock().as_ref() {
                c.request_repaint();
            }
        })
    };

    let audio_shared = Arc::new(AudioShared::default());
    let screen_shared = screen::ScreenShared::new(wake.clone());
    let (ev_tx, ev_rx) = std::sync::mpsc::channel();
    let net_tx = net::start(
        &identity,
        NetConfig {
            port: settings.port,
            upnp: settings.upnp,
            lan: settings.lan_discovery,
            extra_addr: settings.extra_addr.clone(),
            relay: settings.relay,
            findable: settings.findable,
        },
        store.config.name.clone(),
        store.avatar.clone(),
        audio_shared.clone(),
        screen_shared.clone(),
        ev_tx,
        wake.clone(),
    );
    let audio_tx = {
        let net = net_tx.clone();
        audio::spawn_audio_thread(
            audio_shared.clone(),
            Arc::new(move |frame| {
                let _ = net.send(NetCmd::AudioFrame(frame));
            }),
        )
    };

    let core = Arc::new(Mutex::new(Core::new(identity.id, store, net_tx, audio_tx, audio_shared, screen_shared)));
    let bg = background::Background::new(core.clone(), start_hidden);
    if settings.background {
        bg.start_tray();
    }
    {
        let mut c = core.lock();
        c.sync_contacts();
        if matches!(loaded, Loaded::ForeignReplaced) {
            c.toast(
                tr!(
                    "Das gespeicherte Konto gehört zu einem anderen PC. Es wurde ein neues Konto erstellt.",
                    "The stored account belongs to another PC. A new account was created."
                ),
                ToastKind::Error,
            );
        }
    }

    // event thread: processes network events even while the window is minimized.
    {
        let core = core.clone();
        let wake = wake.clone();
        let bg = bg.clone();
        std::thread::Builder::new()
            .name("events".into())
            .spawn(move || loop {
                match ev_rx.recv_timeout(Duration::from_millis(500)) {
                    Ok(ev) => {
                        let mut c = core.lock();
                        let ringing_before = c.incoming.is_some();
                        c.handle(ev);
                        while let Ok(ev) = ev_rx.try_recv() {
                            c.handle(ev);
                        }
                        c.tick();
                        // incoming call while the window is closed: show it
                        let ringing = !ringing_before && c.incoming.is_some();
                        drop(c);
                        if ringing && bg.is_hidden() {
                            bg.show();
                        }
                        wake();
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if core.lock().tick() {
                            wake();
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            })
            .expect("event thread");
    }

    let icon = image::load_from_memory(assets::ICON_PNG).ok().map(|img| {
        let img = img.to_rgba8();
        egui::IconData { width: img.width(), height: img.height(), rgba: img.into_raw() }
    });
    // The window title only contains the app name.
    let title = "EasyTalk".to_string();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(&title)
        .with_app_id("easytalk")
        .with_inner_size([1180.0, 760.0])
        .with_min_inner_size([860.0, 520.0]);
    if let Some(icon) = icon {
        viewport = viewport.with_icon(Arc::new(icon));
    }
    if start_hidden {
        viewport = viewport.with_visible(false);
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };

    eframe::run_native(
        &title,
        options,
        Box::new(move |cc| {
            *ctx_slot.lock() = Some(cc.egui_ctx.clone());
            bg.set_window(cc);
            let mut app = ui::App::new(cc, core, bg);
            app.start_update_check();
            Ok(Box::new(app))
        }),
    )
}
