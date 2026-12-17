//! Main window: friends/chats on the left, chat and call window in the center.

use super::icons::{self, Icon};
use super::theme::{self, Palette};
use super::widgets::{self, Presence, TextureCache};
use crate::core::{fmt_duration, Attachment, CallPhase, ChatKey, ChatMessage, Core, FileState, MsgStatus, PendingFile, ToastKind};
use crate::i18n::{self, Lang};
use crate::identity::{FriendCode, PeerId};
use crate::net::FileSource;
use crate::proto::{GroupId, IMAGE_AUTO_MAX};
use crate::screen::{Monitor, Quality, FPS_CHOICES};
use crate::store::{FriendState, ThemeChoice};
use crate::util::{human_size, is_image_name, is_risky_file};
use egui::{
    vec2, Align, Align2, Color32, FontId, Frame, Id, Key, KeyboardShortcut, Layout, Margin, Modifiers, Rect, RichText,
    ScrollArea, Sense, TextEdit, TextureHandle, TextureId, Ui,
};
use parking_lot::Mutex;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Friends,
    Chats,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    General,
    Advanced,
}

#[derive(Clone)]
struct SettingsDraft {
    tab: SettingsTab,
    name: String,
    port: String,
    upnp: bool,
    lan: bool,
    relay: bool,
    findable: bool,
    update_check: bool,
    extra: String,
    input: Option<String>,
    output: Option<String>,
    sounds: bool,
}

enum Dialog {
    AddFriend { code: String, nickname: String },
    AcceptRequest { id: PeerId, nickname: String, their: String },
    RenameFriend { id: PeerId, nickname: String, their: String },
    RemoveFriend { id: PeerId },
    CreateGroup { name: String, selected: BTreeSet<PeerId> },
    AddMembers { group: GroupId, selected: BTreeSet<PeerId> },
    RenameGroup { group: GroupId, name: String },
    LeaveGroup { group: GroupId },
    Settings(Box<SettingsDraft>),
    SendFiles { key: ChatKey, files: Vec<PendingFile> },
    ShareScreen { monitors: Result<Vec<Monitor>, String>, sel: usize, quality: Quality, fps: u8 },
}

/// Large view covering the whole window.
#[derive(Clone, Copy, PartialEq)]
enum Viewer {
    Image(u64),
    /// `None` = own stream
    Stream(Option<PeerId>),
}

enum SaveTarget {
    /// Accept an incoming file and save it here.
    Accept(PeerId, u64),
    /// Save an image from the chat.
    Bytes(Arc<Vec<u8>>),
}

enum Action {
    Select(Option<ChatKey>),
    Call(ChatKey),
    Hangup,
    AcceptCall,
    DeclineCall,
    ToggleMute,
    ToggleDeafen,
    Open(Dialog),
    CloseDialog,
    OpenSettings,
    DeclineRequest(PeerId),
    SetTheme(ThemeChoice),
    SetLanguage(Lang),
    Send(ChatKey, String),
    CopyCode,
    PickAvatar,
    RemoveAvatar,
    AddFriendCode(FriendCode, String),
    StartFind(u64),
    CopyShortCode,
    AcceptRequest(PeerId, String),
    RenameFriend(PeerId, String),
    RemoveFriend(PeerId),
    CreateGroup(String, Vec<PeerId>),
    AddMembers(GroupId, Vec<PeerId>),
    RenameGroup(GroupId, String),
    LeaveGroup(GroupId),
    SaveSettings(Box<SettingsDraft>),
    SetName(String),
    DismissClip,
    PickFiles(ChatKey),
    DropFiles(ChatKey, Vec<PathBuf>),
    PasteImage(ChatKey),
    SendFiles(ChatKey, Vec<PendingFile>),
    AcceptFile(PeerId, u64, String),
    DeclineFile(PeerId, u64),
    CancelFile(u64),
    SaveImage(Arc<Vec<u8>>, String),
    Reveal(PathBuf),
    View(Viewer),
    CloseViewer,
    OpenShareScreen,
    StartShare(Monitor, Quality, u8),
    StopShare,
    Watch(PeerId, bool),
    FocusStream(Option<PeerId>),
}

pub struct App {
    core: Arc<Mutex<Core>>,
    tab: Tab,
    tex: TextureCache,
    default_avatar: TextureHandle,
    offline_avatar: TextureHandle,
    logo: TextureHandle,
    dialog: Option<Dialog>,
    composer: HashMap<ChatKey, String>,
    show_members: bool,
    applied_theme: Option<ThemeChoice>,
    file_rx: Option<Receiver<Option<PathBuf>>>,
    devices: (Vec<String>, Vec<String>),
    onboarding_name: String,
    focus_composer: bool,
    /// Friend code detected in the clipboard: (text, person's name).
    clip_offer: Option<(String, String)>,
    /// Last checked clipboard content (don't offer twice).
    clip_checked: String,
    was_focused: bool,
    /// Images in the chat (file ID -> texture; None = cannot be displayed).
    img_tex: HashMap<u64, Option<TextureHandle>>,
    /// Screen sharing streams (None = own) -> texture + frame version.
    stream_tex: HashMap<Option<PeerId>, (TextureHandle, u64)>,
    focused_stream: Option<Option<PeerId>>,
    viewer: Option<Viewer>,
    pick_rx: Option<(ChatKey, Receiver<Vec<PathBuf>>)>,
    save_rx: Option<(SaveTarget, Receiver<Option<PathBuf>>)>,
    paste_down: bool,
    update: UpdateUi,
}

/// Update flow in the UI.
enum UpdateUi {
    None,
    Checking(Receiver<Result<Option<crate::update::Release>, String>>),
    Offer(crate::update::Release),
    Installing {
        rel: crate::update::Release,
        progress: Arc<std::sync::atomic::AtomicU64>,
        rx: Receiver<Result<PathBuf, String>>,
    },
}

/// Prepares chosen files for sending. Images (up to the auto limit)
/// are read so they appear as a preview in the chat.
fn pending_from_paths(paths: Vec<PathBuf>) -> (Vec<PendingFile>, Vec<String>) {
    let mut files = Vec::new();
    let mut errors = Vec::new();
    for p in paths.into_iter().take(20) {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let meta = match std::fs::metadata(&p) {
            Ok(m) if m.is_file() => m,
            _ => {
                errors.push(trf!("„{name}“ ist keine Datei", "“{name}” is not a file"));
                continue;
            }
        };
        let size = meta.len();
        if size == 0 {
            errors.push(trf!("„{name}“ ist leer", "“{name}” is empty"));
            continue;
        }
        if is_image_name(&name) && size <= IMAGE_AUTO_MAX {
            if let Ok(bytes) = std::fs::read(&p) {
                if widgets::decode_image(&bytes, 64).is_some() {
                    let data = Arc::new(bytes);
                    files.push(PendingFile { name, size, source: FileSource::Memory(data.clone()), image: Some(data) });
                    continue;
                }
            }
        }
        files.push(PendingFile { name, size, source: FileSource::Path(p), image: None });
    }
    (files, errors)
}

/// Image from the clipboard as PNG.
fn pending_from_clipboard() -> Option<PendingFile> {
    let img = arboard::Clipboard::new().ok()?.get_image().ok()?;
    let rgba = image::RgbaImage::from_raw(img.width as u32, img.height as u32, img.bytes.into_owned())?;
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(rgba).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
    let name = format!("{}-{}.png", tr!("Bild", "Image"), chrono::Local::now().format("%Y%m%d-%H%M%S"));
    let data = Arc::new(png);
    Some(PendingFile { name, size: data.len() as u64, source: FileSource::Memory(data.clone()), image: Some(data) })
}

/// Shows a file in the file manager (never runs it).
fn reveal_in_folder(path: &std::path::Path) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer").arg("/select,").arg(path).spawn();
    }
    #[cfg(not(windows))]
    {
        if let Some(dir) = path.parent() {
            let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
        }
    }
}

/// Was Ctrl+V just pressed? (egui doesn't report it when only an image is
/// on the clipboard.)
#[cfg(windows)]
fn ctrl_v_down() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    unsafe { (GetAsyncKeyState(0x11) as u16 & 0x8000) != 0 && (GetAsyncKeyState(0x56) as u16 & 0x8000) != 0 }
}

#[cfg(not(windows))]
fn ctrl_v_down() -> bool {
    false
}

/// Text from the clipboard (no error if it is empty or not text).
fn read_clipboard() -> Option<String> {
    arboard::Clipboard::new().ok()?.get_text().ok()
}

/// "Available" in the current language.
fn available_label() -> &'static str {
    tr!("Erreichbar", "Available")
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, core: Arc<Mutex<Core>>) -> Self {
        let ctx = &cc.egui_ctx;
        let load = |name: &str, bytes: &[u8]| widgets::load_texture(ctx, name, bytes).expect("embedded asset");
        Self {
            core,
            tab: Tab::Friends,
            tex: TextureCache::default(),
            default_avatar: load("avatar_default", crate::assets::AVATAR_DEFAULT),
            offline_avatar: load("avatar_offline", crate::assets::AVATAR_OFFLINE),
            logo: load("logo", crate::assets::ICON_PNG),
            dialog: None,
            composer: HashMap::new(),
            show_members: true,
            applied_theme: None,
            file_rx: None,
            devices: (Vec::new(), Vec::new()),
            onboarding_name: String::new(),
            focus_composer: false,
            clip_offer: None,
            clip_checked: String::new(),
            was_focused: false,
            img_tex: HashMap::new(),
            stream_tex: HashMap::new(),
            focused_stream: None,
            viewer: None,
            pick_rx: None,
            save_rx: None,
            paste_down: false,
            update: UpdateUi::None,
        }
    }

    /// Search for a new version in the background (not in debug builds,
    /// except for testing with `EASYTALK_UPDATE_TEST`).
    pub fn start_update_check(&mut self) {
        let enabled = self.core.lock().store.config.settings.update_check;
        let allowed = !cfg!(debug_assertions) || std::env::var_os("EASYTALK_UPDATE_TEST").is_some();
        if !enabled || !allowed {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("update-check".into())
            .spawn(move || {
                let _ = tx.send(crate::update::check());
            })
            .ok();
        self.update = UpdateUi::Checking(rx);
    }

    fn update_ui(&mut self, ctx: &egui::Context, core: &mut Core, pal: &Palette) {
        // collect results
        match &self.update {
            UpdateUi::Checking(rx) => match rx.try_recv() {
                Ok(Ok(Some(rel))) => self.update = UpdateUi::Offer(rel),
                Ok(_) | Err(std::sync::mpsc::TryRecvError::Disconnected) => self.update = UpdateUi::None,
                Err(std::sync::mpsc::TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(300)),
            },
            UpdateUi::Installing { rx, .. } => match rx.try_recv() {
                Ok(Ok(exe)) => {
                    core.toast(tr!("Update installiert – EasyTalk startet neu …", "Update installed – restarting EasyTalk …"), ToastKind::Success);
                    core.shutdown();
                    if std::env::var_os("EASYTALK_NO_RESTART").is_none() {
                        let _ = crate::update::restart(&exe);
                    }
                    std::thread::sleep(Duration::from_millis(300));
                    std::process::exit(0);
                }
                Ok(Err(e)) => {
                    core.toast(e, ToastKind::Error);
                    self.update = UpdateUi::None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.update = UpdateUi::None,
                Err(std::sync::mpsc::TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(100)),
            },
            _ => {}
        }
        let (rel, installing) = match &self.update {
            UpdateUi::Offer(r) => (r.clone(), None),
            UpdateUi::Installing { rel, progress, .. } => (rel.clone(), Some(progress.load(std::sync::atomic::Ordering::Relaxed))),
            _ => return,
        };
        let frame = Frame::NONE.fill(pal.bg_card).corner_radius(12).inner_margin(Margin::same(22)).stroke(egui::Stroke::new(1.0_f32, pal.border));
        let mut later = false;
        let mut now = false;
        egui::Modal::new(Id::new("update")).frame(frame).show(ctx, |ui| {
            ui.set_width(420.0);
            dialog_title(ui, tr!("Update verfügbar", "Update available"), pal);
            ui.label(
                RichText::new(trf!(
                    "EasyTalk {} ist da (du hast {}). Möchtest du jetzt aktualisieren?",
                    "EasyTalk {} is available (you have {}). Do you want to update now?",
                    rel.version,
                    crate::update::current_version()
                ))
                .color(pal.text),
            );
            if !rel.notes.is_empty() {
                ui.add_space(8.0);
                ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(&rel.notes).size(12.5).color(pal.text_weak)).wrap());
                });
            }
            ui.add_space(12.0);
            match installing {
                Some(done) => {
                    let frac = if rel.size > 0 { done as f32 / rel.size as f32 } else { 0.0 };
                    ui.add(egui::ProgressBar::new(frac).desired_height(8.0).fill(pal.accent));
                    ui.label(
                        RichText::new(trf!("Wird heruntergeladen … {} von {}", "Downloading … {} of {}", human_size(done), human_size(rel.size)))
                            .size(12.0)
                            .color(pal.text_faint),
                    );
                }
                None => {
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if widgets::primary_button(ui, tr!("Jetzt aktualisieren", "Update now"), pal).clicked() {
                                now = true;
                            }
                            if widgets::secondary_button(ui, tr!("Später", "Later"), pal).clicked() {
                                later = true;
                            }
                        });
                    });
                }
            }
        });
        if later {
            self.update = UpdateUi::None;
        } else if now {
            let progress = Arc::new(std::sync::atomic::AtomicU64::new(0));
            let (tx, rx) = std::sync::mpsc::channel();
            let (r, p) = (rel.clone(), progress.clone());
            std::thread::Builder::new()
                .name("update-install".into())
                .spawn(move || {
                    let _ = tx.send(crate::update::install(&r, &p));
                })
                .ok();
            self.update = UpdateUi::Installing { rel, progress, rx };
        }
    }

    /// Did someone copy a friend code (e.g. from a message)? Then offer it.
    fn check_clipboard(&mut self, core: &Core) {
        let Some(text) = read_clipboard() else { return };
        if text == self.clip_checked || text.len() > 4000 {
            return;
        }
        self.clip_checked = text.clone();
        let t = text.trim();
        // short code only in exactly this form (XXXXX-XXXXX), otherwise too many false hits
        if t.len() == 11 && t.as_bytes()[5] == b'-' && offer_valid(core, t) {
            self.clip_offer = Some((t.to_string(), trf!("Code {t} kopiert – jetzt hinzufügen?", "Code {t} copied – add now?")));
        } else if let Ok(c) = core.preview_code(&text) {
            let name = if c.name.is_empty() { trf!("Unbekannt ({})", "Unknown ({})", c.id.short()) } else { c.name };
            self.clip_offer = Some((text, trf!("{name} hat dir den Code geschickt.", "{name} sent you their code.")));
        }
    }

    // ------------------------------------------------------------ textures

    fn peer_tex(&mut self, ctx: &egui::Context, core: &Core, id: &PeerId) -> TextureId {
        if *id == core.me {
            return self.my_tex(ctx, core);
        }
        match core.live.get(id) {
            Some(l) => self
                .tex
                .get(ctx, &id.to_b58(), l.avatar_rev, l.avatar.as_deref())
                .unwrap_or_else(|| self.default_avatar.id()),
            None => self.offline_avatar.id(),
        }
    }

    fn my_tex(&mut self, ctx: &egui::Context, core: &Core) -> TextureId {
        self.tex
            .get(ctx, "__me__", core.my_avatar_rev, core.store.avatar.as_deref())
            .unwrap_or_else(|| self.default_avatar.id())
    }

    fn presence(core: &Core, id: &PeerId) -> Presence {
        if *id == core.me || core.is_available(id) {
            Presence::Available
        } else {
            Presence::Offline
        }
    }

    // ------------------------------------------------------------ sidebar

    fn sidebar(&mut self, ui: &mut Ui, core: &Core, pal: &Palette, acts: &mut Vec<Action>) {
        egui::TopBottomPanel::bottom("user_panel")
            .frame(Frame::NONE.fill(if pal.dark { Color32::from_rgb(0x12, 0x14, 0x18) } else { Color32::from_rgb(0xe6, 0xe9, 0xef) }).inner_margin(Margin::symmetric(10, 8)))
            .show_separator_line(false)
            .show_inside(ui, |ui| self.user_panel(ui, core, pal, acts));

        egui::TopBottomPanel::top("side_top")
            .frame(Frame::NONE.inner_margin(Margin { left: 14, right: 14, top: 14, bottom: 6 }))
            .show_separator_line(false)
            .show_inside(ui, |ui| {
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
                    ui.painter().image(self.logo.id(), r, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                    ui.label(RichText::new("EasyTalk").size(19.0).strong().color(pal.text));
                });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let w = (ui.available_width() - 6.0) / 2.0;
                    if tab_button(ui, tr!("Freunde", "Friends"), self.tab == Tab::Friends, core.requests.len(), w, pal).clicked() {
                        self.tab = Tab::Friends;
                    }
                    if tab_button(ui, "Chats", self.tab == Tab::Chats, core.total_unread(), w, pal).clicked() {
                        self.tab = Tab::Chats;
                    }
                });
            });

        egui::CentralPanel::default()
            .frame(Frame::NONE.inner_margin(Margin { left: 8, right: 8, top: 4, bottom: 4 }))
            .show_inside(ui, |ui| {
                ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| match self.tab {
                    Tab::Friends => self.friends_list(ui, core, pal, acts),
                    Tab::Chats => self.chats_list(ui, core, pal, acts),
                });
            });
    }

    fn friends_list(&mut self, ui: &mut Ui, core: &Core, pal: &Palette, acts: &mut Vec<Action>) {
        let ctx = ui.ctx().clone();
        if wide_action(ui, Icon::UserPlus, tr!("Freund hinzufügen", "Add friend"), pal).clicked() {
            acts.push(Action::Open(Dialog::AddFriend { code: String::new(), nickname: String::new() }));
        }

        // friend code detected in the clipboard
        if let Some((code, message)) = self.clip_offer.clone() {
            if offer_valid(core, &code) {
                ui.add_space(2.0);
                Frame::NONE.fill(pal.bg_card).stroke(egui::Stroke::new(1.0_f32, pal.accent)).corner_radius(8).inner_margin(Margin::same(10)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(tr!("Freundescode erkannt", "Friend code detected")).size(11.5).strong().color(pal.accent));
                    ui.add(egui::Label::new(RichText::new(message).color(pal.text)).wrap());
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if widgets::primary_button(ui, tr!("Hinzufügen", "Add"), pal).clicked() {
                            acts.push(Action::Open(Dialog::AddFriend { code: code.clone(), nickname: String::new() }));
                            acts.push(Action::DismissClip);
                        }
                        if widgets::secondary_button(ui, tr!("Ignorieren", "Ignore"), pal).clicked() {
                            acts.push(Action::DismissClip);
                        }
                    });
                });
                ui.add_space(4.0);
            }
        }

        if !core.requests.is_empty() {
            widgets::section_label(ui, &trf!("Anfragen — {}", "Requests — {}", core.requests.len()), pal);
            for req in &core.requests {
                let tex = self.peer_tex(&ctx, core, &req.id);
                let (rect, resp) = list_row(ui, 52.0, false, pal);
                let name = if req.name.is_empty() { trf!("Unbekannt ({})", "Unknown ({})", req.id.short()) } else { req.name.clone() };
                paint_row_content(ui, rect, pal, |p, r| {
                    widgets::paint_avatar(p, r, tex, Self::presence(core, &req.id), false, pal.bg_sidebar, pal);
                }, &name, tr!("möchte befreundet sein", "wants to be friends"), pal.text_weak, 66.0);
                let hovered = resp.hovered();
                let y = rect.center().y;
                if row_icon(ui, egui::pos2(rect.right() - 50.0, y), Icon::Check, pal.available, pal, tr!("Annehmen", "Accept")).clicked() || (hovered && resp.clicked()) {
                    acts.push(Action::Open(Dialog::AcceptRequest { id: req.id, nickname: String::new(), their: name.clone() }));
                }
                if row_icon(ui, egui::pos2(rect.right() - 20.0, y), Icon::Close, pal.danger, pal, tr!("Ablehnen", "Decline")).clicked() {
                    acts.push(Action::DeclineRequest(req.id));
                }
            }
        }

        let mut accepted: Vec<_> = core.store.config.friends.iter().filter(|f| f.state == FriendState::Accepted).collect();
        accepted.sort_by_key(|f| f.display_name().to_lowercase());
        let (available, offline): (Vec<_>, Vec<_>) = accepted.into_iter().partition(|f| core.is_available(&f.id));
        let outgoing: Vec<_> = core.store.config.friends.iter().filter(|f| f.state == FriendState::Outgoing).collect();

        let friend_row = |this: &mut Self, ui: &mut Ui, id: PeerId, name: &str, avail: bool, acts: &mut Vec<Action>| {
            let tex = this.peer_tex(&ctx, core, &id);
            let selected = core.selected == Some(ChatKey::Direct(id));
            let (rect, resp) = list_row(ui, 52.0, selected, pal);
            let sub = if avail { available_label() } else { "Offline" };
            let sub_color = if avail { pal.available } else { pal.text_faint };
            let hovered = ui.rect_contains_pointer(rect);
            paint_row_content(ui, rect, pal, |p, r| {
                widgets::paint_avatar(p, r, tex, if avail { Presence::Available } else { Presence::Offline }, false, row_bg(selected, resp.hovered(), pal), pal);
            }, name, sub, sub_color, if hovered { 76.0 } else { 12.0 });
            if hovered {
                let y = rect.center().y;
                if avail && row_icon(ui, egui::pos2(rect.right() - 52.0, y), Icon::Phone, pal.text_weak, pal, tr!("Anrufen", "Call")).clicked() {
                    acts.push(Action::Call(ChatKey::Direct(id)));
                }
                if row_icon(ui, egui::pos2(rect.right() - 20.0, y), Icon::Chat, pal.text_weak, pal, tr!("Nachricht", "Message")).clicked() {
                    acts.push(Action::Select(Some(ChatKey::Direct(id))));
                }
            }
            if resp.clicked() {
                acts.push(Action::Select(Some(ChatKey::Direct(id))));
            }
            resp.context_menu(|ui| {
                if ui.button(tr!("Nachricht senden", "Send message")).clicked() {
                    acts.push(Action::Select(Some(ChatKey::Direct(id))));
                    ui.close_menu();
                }
                if ui.add_enabled(avail, egui::Button::new(tr!("Anrufen", "Call"))).clicked() {
                    acts.push(Action::Call(ChatKey::Direct(id)));
                    ui.close_menu();
                }
                if ui.button(tr!("Umbenennen …", "Rename …")).clicked() {
                    let f = core.store.config.friend(&id);
                    acts.push(Action::Open(Dialog::RenameFriend {
                        id,
                        nickname: f.map(|f| f.nickname.clone()).unwrap_or_default(),
                        their: core.their_name(&id),
                    }));
                    ui.close_menu();
                }
                ui.separator();
                if ui.button(RichText::new(tr!("Freund entfernen", "Remove friend")).color(pal.danger)).clicked() {
                    acts.push(Action::Open(Dialog::RemoveFriend { id }));
                    ui.close_menu();
                }
            });
        };

        if !available.is_empty() {
            widgets::section_label(ui, &format!("{} — {}", available_label(), available.len()), pal);
            for f in &available {
                friend_row(self, ui, f.id, f.display_name(), true, acts);
            }
        }
        if !offline.is_empty() {
            widgets::section_label(ui, &format!("Offline — {}", offline.len()), pal);
            for f in &offline {
                friend_row(self, ui, f.id, f.display_name(), false, acts);
            }
        }
        if !outgoing.is_empty() {
            widgets::section_label(ui, &trf!("Ausstehend — {}", "Pending — {}", outgoing.len()), pal);
            for f in &outgoing {
                let tex = self.peer_tex(&ctx, core, &f.id);
                let (rect, _resp) = list_row(ui, 52.0, false, pal);
                paint_row_content(ui, rect, pal, |p, r| {
                    widgets::paint_avatar(p, r, tex, Self::presence(core, &f.id), false, pal.bg_sidebar, pal);
                }, f.display_name(), tr!("Anfrage gesendet", "Request sent"), pal.text_faint, 40.0);
                if row_icon(ui, egui::pos2(rect.right() - 20.0, rect.center().y), Icon::Close, pal.text_weak, pal, tr!("Anfrage zurückziehen", "Withdraw request")).clicked() {
                    acts.push(Action::RemoveFriend(f.id));
                }
            }
        }
        if core.store.config.friends.is_empty() && core.requests.is_empty() {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(tr!("Noch keine Freunde", "No friends yet")).strong().color(pal.text_weak));
                ui.add_space(4.0);
                ui.label(
                    RichText::new(tr!(
                        "Sag deinen Code einem Freund oder schicke ihm deine Einladung. Er klickt auf „Freund hinzufügen“ und gibt den Code ein.",
                        "Tell a friend your code or send them your invitation. They click “Add friend” and enter the code."
                    ))
                    .size(12.5)
                    .color(pal.text_faint),
                );
                ui.add_space(8.0);
                if widgets::secondary_button(ui, tr!("Einladung kopieren", "Copy invitation"), pal).clicked() {
                    acts.push(Action::CopyCode);
                }
            });
        }
    }

    fn chats_list(&mut self, ui: &mut Ui, core: &Core, pal: &Palette, acts: &mut Vec<Action>) {
        let ctx = ui.ctx().clone();
        if wide_action(ui, Icon::Users, tr!("Gruppe erstellen", "Create group"), pal).clicked() {
            acts.push(Action::Open(Dialog::CreateGroup { name: String::new(), selected: BTreeSet::new() }));
        }

        let mut groups: Vec<_> = core.store.config.groups.iter().collect();
        groups.sort_by_key(|g| std::cmp::Reverse(core.chat(&ChatKey::Group(g.id)).map(|c| c.last_activity).unwrap_or(0)));
        if !groups.is_empty() {
            widgets::section_label(ui, tr!("Gruppen", "Groups"), pal);
        }
        for g in groups {
            let key = ChatKey::Group(g.id);
            let selected = core.selected == Some(key);
            let (rect, resp) = list_row(ui, 52.0, selected, pal);
            let in_call = core.group_calls.get(&g.id);
            let (sub, sub_color) = match in_call {
                Some(info) => (trf!("Anruf läuft · {} dabei", "Call active · {} in call", info.participants.len()), pal.available),
                None => (members_line(g.members.len(), core.group_available_count(g)), pal.text_faint),
            };
            let unread = core.chat(&key).map(|c| c.unread).unwrap_or(0);
            let seed = u32::from_le_bytes([g.id.0[0], g.id.0[1], g.id.0[2], g.id.0[3]]);
            let name = g.name.clone();
            paint_row_content(ui, rect, pal, |p, r| widgets::paint_group_avatar(p, r, &name, seed, pal), &g.name, &sub, sub_color, if unread > 0 { 40.0 } else { 12.0 });
            if unread > 0 {
                widgets::paint_badge(ui.painter(), egui::pos2(rect.right() - 22.0, rect.center().y), unread, pal);
            }
            if resp.clicked() {
                acts.push(Action::Select(Some(key)));
            }
            resp.context_menu(|ui| {
                if ui.button(tr!("Öffnen", "Open")).clicked() {
                    acts.push(Action::Select(Some(key)));
                    ui.close_menu();
                }
                if ui.button(tr!("Anrufen", "Call")).clicked() {
                    acts.push(Action::Call(key));
                    ui.close_menu();
                }
                if ui.button(tr!("Umbenennen …", "Rename …")).clicked() {
                    acts.push(Action::Open(Dialog::RenameGroup { group: g.id, name: g.name.clone() }));
                    ui.close_menu();
                }
                ui.separator();
                if ui.button(RichText::new(tr!("Gruppe verlassen", "Leave group")).color(pal.danger)).clicked() {
                    acts.push(Action::Open(Dialog::LeaveGroup { group: g.id }));
                    ui.close_menu();
                }
            });
        }

        // direct messages: friends with history in this session
        let mut dms: Vec<(PeerId, u64)> = core
            .store
            .config
            .friends
            .iter()
            .filter(|f| f.state == FriendState::Accepted)
            .filter_map(|f| {
                let key = ChatKey::Direct(f.id);
                let c = core.chat(&key);
                if c.map(|c| !c.messages.is_empty()).unwrap_or(false) || core.selected == Some(key) {
                    Some((f.id, c.map(|c| c.last_activity).unwrap_or(0)))
                } else {
                    None
                }
            })
            .collect();
        dms.sort_by_key(|(_, t)| std::cmp::Reverse(*t));
        if !dms.is_empty() {
            widgets::section_label(ui, tr!("Direktnachrichten", "Direct messages"), pal);
        }
        for (id, _) in &dms {
            let key = ChatKey::Direct(*id);
            let selected = core.selected == Some(key);
            let tex = self.peer_tex(&ctx, core, id);
            let (rect, resp) = list_row(ui, 52.0, selected, pal);
            let chat = core.chat(&key);
            let preview = chat
                .and_then(|c| c.messages.last())
                .map(|m| {
                    let who = if m.from == Some(core.me) { tr!("Du: ", "You: ") } else { "" };
                    let first: String = match &m.attachment {
                        Some(a) if a.image => tr!("Bild", "Image").to_string(),
                        Some(a) => trf!("Datei: {}", "File: {}", a.name),
                        None => m.text.lines().next().unwrap_or("").to_string(),
                    };
                    let first: String = first.chars().take(40).collect();
                    format!("{who}{first}")
                })
                .unwrap_or_else(|| if core.is_available(id) { available_label().into() } else { "Offline".into() });
            let unread = chat.map(|c| c.unread).unwrap_or(0);
            paint_row_content(ui, rect, pal, |p, r| {
                widgets::paint_avatar(p, r, tex, Self::presence(core, id), false, row_bg(selected, resp.hovered(), pal), pal);
            }, &core.display_name(id), &preview, if unread > 0 { pal.text } else { pal.text_faint }, if unread > 0 { 40.0 } else { 12.0 });
            if unread > 0 {
                widgets::paint_badge(ui.painter(), egui::pos2(rect.right() - 22.0, rect.center().y), unread, pal);
            }
            if resp.clicked() {
                acts.push(Action::Select(Some(key)));
            }
        }

        if core.store.config.groups.is_empty() && dms.is_empty() {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(tr!("Noch keine Chats", "No chats yet")).strong().color(pal.text_weak));
                ui.add_space(4.0);
                ui.label(
                    RichText::new(tr!(
                        "Öffne einen Freund unter „Freunde“ oder erstelle eine Gruppe.",
                        "Open a friend under “Friends” or create a group."
                    ))
                    .size(12.5)
                    .color(pal.text_faint),
                );
            });
        }
    }

    fn user_panel(&mut self, ui: &mut Ui, core: &Core, pal: &Palette, acts: &mut Vec<Action>) {
        let ctx = ui.ctx().clone();
        if let Some(call) = &core.call {
            Frame::NONE
                .fill(pal.bg_card)
                .corner_radius(8)
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let title = match call.key() {
                            Some(ChatKey::Group(g)) => core.store.config.group(&g).map(|g| g.name.clone()).unwrap_or_default(),
                            Some(ChatKey::Direct(p)) => core.display_name(&p),
                            None => String::new(),
                        };
                        let status = match (call.phase, call.connected_at) {
                            (CallPhase::Ringing, _) => tr!("Klingelt …", "Ringing …").to_string(),
                            (_, Some(t)) => fmt_duration(t.elapsed()),
                            _ => String::new(),
                        };
                        let resp = ui
                            .vertical(|ui| {
                                ui.label(RichText::new(tr!("Im Anruf", "In call")).size(12.0).strong().color(pal.available));
                                ui.label(RichText::new(format!("{title} · {status}")).size(12.0).color(pal.text_weak));
                            })
                            .response
                            .interact(Sense::click())
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if resp.clicked() {
                            acts.push(Action::Select(call.key()));
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if icons::button(ui, Icon::PhoneOff, 30.0, pal.danger, pal.bg_hover, tr!("Auflegen", "Hang up")).clicked() {
                                acts.push(Action::Hangup);
                            }
                            let muted = core.audio.muted.load(Ordering::Relaxed);
                            let (ic, col) = if muted { (Icon::MicOff, pal.danger) } else { (Icon::Mic, pal.text_weak) };
                            let tip = if muted { tr!("Stummschaltung aufheben", "Unmute") } else { tr!("Stummschalten", "Mute") };
                            if icons::button(ui, ic, 30.0, col, pal.bg_hover, tip).clicked() {
                                acts.push(Action::ToggleMute);
                            }
                        });
                    });
                });
            ui.add_space(6.0);
        }
        ui.horizontal(|ui| {
            let tex = self.my_tex(&ctx, core);
            let bg = if pal.dark { Color32::from_rgb(0x12, 0x14, 0x18) } else { Color32::from_rgb(0xe6, 0xe9, 0xef) };
            if widgets::avatar(ui, tex, 36.0, Presence::Available, core.audio.me_speaking() && core.call.is_some(), bg, pal)
                .on_hover_text(tr!("Profil & Einstellungen", "Profile & settings"))
                .clicked()
            {
                acts.push(Action::OpenSettings);
            }
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.add_space(1.0);
                ui.add(egui::Label::new(RichText::new(core.my_name()).strong().color(pal.text)).truncate());
                ui.label(RichText::new(available_label()).size(12.0).color(pal.available));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icons::button(ui, Icon::Gear, 32.0, pal.text_weak, pal.bg_hover, tr!("Einstellungen", "Settings")).clicked() {
                    acts.push(Action::OpenSettings);
                }
            });
        });
    }

    // ------------------------------------------------------------ center

    fn welcome(&mut self, ui: &mut Ui, core: &Core, pal: &Palette, acts: &mut Vec<Action>) {
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.25).max(20.0));
            let (r, _) = ui.allocate_exact_size(vec2(96.0, 96.0), Sense::hover());
            ui.painter().image(self.logo.id(), r, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
            ui.add_space(14.0);
            ui.label(RichText::new(trf!("Hallo, {}!", "Hello, {}!", core.my_name())).size(24.0).strong().color(pal.text));
            ui.add_space(10.0);
            ui.label(RichText::new(tr!("Dein Code", "Your code")).size(12.0).color(pal.text_faint));
            let code = ui
                .add(egui::Label::new(RichText::new(core.me.short_code()).monospace().size(26.0).strong().color(pal.accent)).sense(Sense::click()))
                .on_hover_text(tr!("Klicken zum Kopieren", "Click to copy"))
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if code.clicked() {
                acts.push(Action::CopyShortCode);
            }
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                let total = 2.0 * 190.0 + 10.0;
                ui.add_space(((ui.available_width() - total) / 2.0).max(0.0));
                if ui
                    .add_sized(
                        [190.0, 36.0],
                        egui::Button::new(RichText::new(tr!("Freund hinzufügen", "Add friend")).color(pal.on_accent).strong()).fill(pal.accent).corner_radius(8),
                    )
                    .clicked()
                {
                    acts.push(Action::Open(Dialog::AddFriend { code: String::new(), nickname: String::new() }));
                }
                if ui
                    .add_sized([190.0, 36.0], egui::Button::new(RichText::new(tr!("Einladung kopieren", "Copy invitation")).color(pal.text)).fill(pal.bg_input).corner_radius(8))
                    .clicked()
                {
                    acts.push(Action::CopyCode);
                }
            });
        });
    }

    fn chat_view(&mut self, ui: &mut Ui, core: &Core, key: ChatKey, pal: &Palette, acts: &mut Vec<Action>) {
        let ctx = ui.ctx().clone();
        // ---- header
        egui::TopBottomPanel::top("chat_header")
            .frame(Frame::NONE.fill(pal.bg_header).inner_margin(Margin::symmetric(16, 10)))
            .show_inside(ui, |ui| {
                ui.horizontal(|ui| match key {
                    ChatKey::Direct(p) => {
                        let tex = self.peer_tex(&ctx, core, &p);
                        widgets::avatar(ui, tex, 34.0, Self::presence(core, &p), false, pal.bg_header, pal);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            ui.label(RichText::new(core.display_name(&p)).size(16.0).strong().color(pal.text));
                            let pending = matches!(core.store.config.friend(&p), Some(f) if f.state == FriendState::Outgoing);
                            let (t, c) = if pending {
                                (tr!("Freundschaftsanfrage ausstehend", "Friend request pending").to_string(), pal.text_faint)
                            } else if core.is_available(&p) {
                                let t = match core.relayed_via(&p) {
                                    Some(v) => trf!("{} · über {}", "{} · via {}", available_label(), core.display_name(&v)),
                                    None => available_label().to_string(),
                                };
                                (t, pal.available)
                            } else {
                                ("Offline".to_string(), pal.text_faint)
                            };
                            ui.label(RichText::new(t).size(12.0).color(c));
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let in_call = matches!(&core.call, Some(c) if c.peer == Some(p) && c.group.is_none());
                            if !in_call && core.is_available(&p) && core.is_friend(&p)
                                && icons::button(ui, Icon::Phone, 34.0, pal.text_weak, pal.bg_hover, tr!("Sprachanruf starten", "Start voice call")).clicked() {
                                    acts.push(Action::Call(key));
                                }
                            if icons::button(ui, Icon::Pencil, 34.0, pal.text_weak, pal.bg_hover, tr!("Umbenennen", "Rename")).clicked() {
                                let f = core.store.config.friend(&p);
                                acts.push(Action::Open(Dialog::RenameFriend {
                                    id: p,
                                    nickname: f.map(|f| f.nickname.clone()).unwrap_or_default(),
                                    their: core.their_name(&p),
                                }));
                            }
                        });
                    }
                    ChatKey::Group(g) => {
                        let Some(group) = core.store.config.group(&g) else { return };
                        let seed = u32::from_le_bytes([g.0[0], g.0[1], g.0[2], g.0[3]]);
                        widgets::group_avatar(ui, &group.name, seed, 34.0, pal);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            ui.label(RichText::new(&group.name).size(16.0).strong().color(pal.text));
                            ui.label(RichText::new(members_line(group.members.len(), core.group_available_count(group))).size(12.0).color(pal.text_faint));
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if icons::button(ui, Icon::Leave, 34.0, pal.text_weak, pal.bg_hover, tr!("Gruppe verlassen", "Leave group")).clicked() {
                                acts.push(Action::Open(Dialog::LeaveGroup { group: g }));
                            }
                            let mcol = if self.show_members { pal.accent } else { pal.text_weak };
                            if icons::button(ui, Icon::Users, 34.0, mcol, pal.bg_hover, tr!("Mitgliederliste", "Member list")).clicked() {
                                self.show_members = !self.show_members;
                            }
                            if icons::button(ui, Icon::UserPlus, 34.0, pal.text_weak, pal.bg_hover, tr!("Mitglieder hinzufügen", "Add members")).clicked() {
                                acts.push(Action::Open(Dialog::AddMembers { group: g, selected: BTreeSet::new() }));
                            }
                            if icons::button(ui, Icon::Pencil, 34.0, pal.text_weak, pal.bg_hover, tr!("Gruppe umbenennen", "Rename group")).clicked() {
                                acts.push(Action::Open(Dialog::RenameGroup { group: g, name: group.name.clone() }));
                            }
                            let in_call = matches!(&core.call, Some(c) if c.group == Some(g));
                            if !in_call {
                                let tip = if core.group_calls.contains_key(&g) { tr!("Anruf beitreten", "Join call") } else { tr!("Gruppenanruf starten", "Start group call") };
                                if icons::button(ui, Icon::Phone, 34.0, pal.text_weak, pal.bg_hover, tip).clicked() {
                                    acts.push(Action::Call(key));
                                }
                            }
                        });
                    }
                });
            });

        // ---- input
        egui::TopBottomPanel::bottom("composer")
            .frame(Frame::NONE.fill(pal.bg_main).inner_margin(Margin { left: 16, right: 16, top: 6, bottom: 14 }))
            .show_separator_line(false)
            .show_inside(ui, |ui| self.composer(ui, core, key, pal, acts));

        // ---- call
        let call_here = core.call.as_ref().filter(|c| c.key() == Some(key));
        if call_here.is_some() {
            egui::TopBottomPanel::top("call_panel")
                .frame(Frame::NONE.fill(pal.bg_call).inner_margin(Margin::symmetric(16, 16)))
                .show_separator_line(false)
                .show_inside(ui, |ui| self.call_panel(ui, core, pal, acts));
        } else if let ChatKey::Group(g) = key {
            if let Some(info) = core.group_calls.get(&g) {
                egui::TopBottomPanel::top("call_banner")
                    .frame(Frame::NONE.fill(pal.bg_call).inner_margin(Margin::symmetric(16, 10)))
                    .show_separator_line(false)
                    .show_inside(ui, |ui| {
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                            icons::paint(ui.painter(), r, Icon::Phone, pal.available);
                            let names: Vec<String> = info.participants.iter().map(|p| core.display_name(p)).collect();
                            ui.label(RichText::new(trf!("Anruf läuft: {}", "Call in progress: {}", names.join(", "))).color(pal.text));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add(egui::Button::new(RichText::new(tr!("Beitreten", "Join")).color(Color32::WHITE).strong()).fill(pal.available).corner_radius(7))
                                    .clicked()
                                {
                                    acts.push(Action::Call(key));
                                }
                            });
                        });
                    });
            }
        }

        // ---- messages
        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(pal.bg_main).inner_margin(Margin { left: 8, right: 8, top: 0, bottom: 0 }))
            .show_inside(ui, |ui| self.messages(ui, core, key, pal, acts));
    }

    fn call_panel(&mut self, ui: &mut Ui, core: &Core, pal: &Palette, acts: &mut Vec<Action>) {
        let ctx = ui.ctx().clone();
        let Some(call) = &core.call else { return };
        let mut people: Vec<PeerId> = vec![core.me];
        match (call.group, call.peer) {
            (None, Some(p)) => people.push(p),
            _ => people.extend(call.participants.iter().copied()),
        }
        let tile = 104.0;
        ui.vertical_centered(|ui| {
            let status = match call.phase {
                CallPhase::Ringing => {
                    let n = call.peer.map(|p| core.display_name(&p)).unwrap_or_default();
                    trf!("Klingelt bei {n} …", "Calling {n} …")
                }
                CallPhase::Active => {
                    let d = call.connected_at.map(|t| fmt_duration(t.elapsed())).unwrap_or_default();
                    if call.group.is_some() && call.participants.is_empty() {
                        trf!("{d} · Warte auf andere …", "{d} · Waiting for others …")
                    } else {
                        d
                    }
                }
            };
            ui.label(RichText::new(status).size(13.0).color(pal.text_weak));
            ui.add_space(8.0);
            self.stream_area(ui, core, pal, acts);
            ScrollArea::horizontal().id_salt("call_tiles").max_height(130.0).show(ui, |ui| {
                ui.horizontal(|ui| {
                    let total = people.len() as f32 * (tile + 8.0);
                    ui.add_space(((ui.available_width() - total) / 2.0).max(0.0));
                    for p in &people {
                        let tex = self.peer_tex(&ctx, core, p);
                        let ringing = call.phase == CallPhase::Ringing && *p != core.me;
                        let speaking = if *p == core.me { core.audio.me_speaking() } else { core.audio.is_speaking(p) };
                        ui.allocate_ui_with_layout(vec2(tile, 124.0), Layout::top_down(Align::Center), |ui| {
                            let resp = widgets::avatar(ui, tex, 72.0, Presence::None, speaking, pal.bg_call, pal);
                            if ringing {
                                let t = ui.input(|i| i.time) as f32;
                                let a = ((t * 3.0).sin() * 0.5 + 0.5) * 0.8;
                                ui.painter().circle_stroke(resp.rect.center(), 40.0, egui::Stroke::new(2.0_f32, pal.accent.gamma_multiply(a)));
                            }
                            if *p == core.me && core.audio.muted.load(Ordering::Relaxed) {
                                let c = resp.rect.right_bottom() - vec2(10.0, 10.0);
                                ui.painter().circle_filled(c, 12.0, pal.danger);
                                icons::paint(ui.painter(), Rect::from_center_size(c, vec2(14.0, 14.0)), Icon::MicOff, Color32::WHITE);
                            }
                            let name = if *p == core.me { format!("{} {}", core.my_name(), tr!("(du)", "(you)")) } else { core.display_name(p) };
                            ui.add(egui::Label::new(RichText::new(name).size(13.0).color(pal.text)).truncate());
                        });
                    }
                });
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let total = 4.0 * 48.0 + 3.0 * 14.0;
                ui.add_space(((ui.available_width() - total) / 2.0).max(0.0));
                ui.spacing_mut().item_spacing.x = 14.0;
                let muted = core.audio.muted.load(Ordering::Relaxed);
                let deaf = core.audio.deafened.load(Ordering::Relaxed);
                let (fill, hover, fg) = if muted { (pal.danger, pal.danger_hover, Color32::WHITE) } else { (pal.bg_input, pal.bg_selected, pal.text) };
                let tip = if muted { tr!("Mikrofon an", "Unmute") } else { tr!("Stummschalten", "Mute") };
                if icons::round_button(ui, if muted { Icon::MicOff } else { Icon::Mic }, 48.0, fill, hover, fg, tip).clicked() {
                    acts.push(Action::ToggleMute);
                }
                let (fill, hover, fg) = if deaf { (pal.danger, pal.danger_hover, Color32::WHITE) } else { (pal.bg_input, pal.bg_selected, pal.text) };
                let tip = if deaf { tr!("Ton an", "Sound on") } else { tr!("Ton aus", "Sound off") };
                if icons::round_button(ui, if deaf { Icon::HeadphonesOff } else { Icon::Headphones }, 48.0, fill, hover, fg, tip).clicked() {
                    acts.push(Action::ToggleDeafen);
                }
                let sharing = call.my_share.is_some();
                let can_share = call.phase == CallPhase::Active && !call.participants.is_empty();
                let (fill, hover, fg) = if sharing { (pal.accent, pal.accent_hover, Color32::WHITE) } else { (pal.bg_input, pal.bg_selected, pal.text) };
                let (icon, tip) = if sharing {
                    (Icon::ScreenOff, tr!("Übertragung beenden", "Stop sharing"))
                } else if can_share {
                    (Icon::Screen, tr!("Bildschirm teilen", "Share screen"))
                } else {
                    (Icon::Screen, tr!("Bildschirm teilen (sobald jemand im Anruf ist)", "Share screen (once someone has joined)"))
                };
                let r = ui.add_enabled_ui(sharing || can_share, |ui| icons::round_button(ui, icon, 48.0, fill, hover, fg, tip)).inner;
                if r.clicked() {
                    acts.push(if sharing { Action::StopShare } else { Action::OpenShareScreen });
                }
                if icons::round_button(ui, Icon::PhoneOff, 48.0, pal.danger, pal.danger_hover, Color32::WHITE, tr!("Auflegen", "Hang up")).clicked() {
                    acts.push(Action::Hangup);
                }
            });
            if let Some(err) = core.audio.error.lock().clone() {
                ui.add_space(6.0);
                ui.label(RichText::new(trf!("Audio-Problem: {err}", "Audio problem: {err}")).size(12.0).color(pal.danger));
            }
        });
    }

    /// Fetches the newest frame of a stream (None = own) into a texture.
    fn stream_texture(&mut self, ctx: &egui::Context, core: &Core, who: Option<PeerId>) -> Option<TextureHandle> {
        let seen = self.stream_tex.get(&who).map(|(_, v)| *v).unwrap_or(0);
        let to_image = |f: &crate::screen::Frame| (egui::ColorImage::from_rgba_unmultiplied([f.width, f.height], &f.rgba), f.version);
        let fresh = match who {
            Some(p) => core.screen.with_remote(&p, seen, to_image),
            None => core.screen.with_local(seen, to_image),
        };
        if let Some((img, ver)) = fresh {
            match self.stream_tex.get_mut(&who) {
                Some((t, v)) => {
                    t.set(img, egui::TextureOptions::LINEAR);
                    *v = ver;
                }
                None => {
                    let t = ctx.load_texture(format!("stream{who:?}"), img, egui::TextureOptions::LINEAR);
                    self.stream_tex.insert(who, (t, ver));
                }
            }
        }
        self.stream_tex.get(&who).map(|(t, _)| t.clone())
    }

    fn sharers(core: &Core) -> Vec<Option<PeerId>> {
        let Some(call) = &core.call else { return vec![] };
        let mut v: Vec<Option<PeerId>> = call.streams.keys().map(|p| Some(*p)).collect();
        if call.my_share.is_some() {
            v.push(None);
        }
        v
    }

    /// Screen sharing streams in the call.
    fn stream_area(&mut self, ui: &mut Ui, core: &Core, pal: &Palette, acts: &mut Vec<Action>) {
        let Some(call) = &core.call else { return };
        let sharers = Self::sharers(core);
        self.stream_tex.retain(|k, _| sharers.contains(k));
        if sharers.is_empty() {
            return;
        }
        let focus = self.focused_stream.filter(|f| sharers.contains(f)).unwrap_or(sharers[0]);
        let name_of = |s: &Option<PeerId>| match s {
            None => tr!("Du", "You").to_string(),
            Some(p) => core.display_name(p),
        };
        if sharers.len() > 1 {
            ui.horizontal(|ui| {
                for s in &sharers {
                    if ui.selectable_label(*s == focus, name_of(s)).clicked() {
                        acts.push(Action::FocusStream(*s));
                    }
                }
            });
            ui.add_space(4.0);
        }
        let max_w = ui.available_width().min(1280.0);
        let max_h = (ui.ctx().screen_rect().height() * 0.42).max(160.0);
        if let Some(p) = focus.filter(|p| call.hidden.contains(p)) {
            Frame::NONE.fill(pal.bg_card).corner_radius(10).inner_margin(Margin::same(14)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::hover());
                    icons::paint(ui.painter(), r, Icon::Screen, pal.accent);
                    ui.label(RichText::new(trf!("{} teilt den Bildschirm", "{} is sharing their screen", core.display_name(&p))).color(pal.text));
                    if widgets::primary_button(ui, tr!("Ansehen", "Watch"), pal).clicked() {
                        acts.push(Action::Watch(p, true));
                    }
                });
            });
            ui.add_space(8.0);
            return;
        }
        let ctx = ui.ctx().clone();
        let tex = self.stream_texture(&ctx, core, focus);
        let (w, h) = match (&tex, focus) {
            (Some(t), _) => (t.size()[0] as f32, t.size()[1] as f32),
            (None, Some(p)) => call.streams.get(&p).map(|s| (s.width as f32, s.height as f32)).unwrap_or((16.0, 9.0)),
            (None, None) => call.my_share.map(|s| (s.width as f32, s.height as f32)).unwrap_or((16.0, 9.0)),
        };
        let scale = (max_w / w.max(1.0)).min(max_h / h.max(1.0));
        let size = vec2(w * scale, h * scale);
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 8, Color32::BLACK);
        match &tex {
            Some(t) => {
                egui::Image::new((t.id(), size)).corner_radius(8).paint_at(ui, rect);
            }
            None => {
                painter.text(rect.center(), Align2::CENTER_CENTER, tr!("Warte auf Bild …", "Waiting for picture …"), FontId::proportional(14.0), Color32::from_gray(200));
            }
        }
        if resp.double_clicked() {
            acts.push(Action::View(Viewer::Stream(focus)));
        }
        // label bottom left
        let info = match focus {
            None => {
                let s = call.my_share.unwrap_or(crate::core::MyShare { fps: 0, width: 0, height: 0 });
                let fps = core.screen.fps.load(Ordering::Relaxed);
                trf!(
                    "Du teilst deinen Bildschirm · {}×{} · {fps} FPS · Zuschauer: {}",
                    "You are sharing your screen · {}×{} · {fps} FPS · viewers: {}",
                    s.width,
                    s.height,
                    call.viewers.len()
                )
            }
            Some(p) => {
                let s = call.streams.get(&p);
                format!("{} · {}×{} · {} FPS", core.display_name(&p), s.map(|s| s.width).unwrap_or(0), s.map(|s| s.height).unwrap_or(0), s.map(|s| s.fps).unwrap_or(0))
            }
        };
        let galley = painter.layout_no_wrap(info, FontId::proportional(12.5), Color32::WHITE);
        let chip = Rect::from_min_size(rect.left_bottom() + vec2(8.0, -30.0), galley.size() + vec2(14.0, 8.0));
        painter.rect_filled(chip, 6, Color32::from_black_alpha(160));
        painter.galley(chip.min + vec2(7.0, 4.0), galley, Color32::WHITE);
        // buttons top right
        let mut btn_x = rect.right() - 40.0;
        let mut overlay_button = |icon: Icon, tip: &str, salt: &str| -> bool {
            let b = Rect::from_min_size(egui::pos2(btn_x, rect.top() + 8.0), vec2(32.0, 32.0));
            btn_x -= 40.0;
            let r = ui.interact(b, Id::new(("stream_btn", salt, format!("{focus:?}"))), Sense::click()).on_hover_text(tip);
            let p = ui.painter();
            p.circle_filled(b.center(), 16.0, Color32::from_black_alpha(if r.hovered() { 220 } else { 150 }));
            icons::paint(p, b.shrink(8.0), icon, Color32::WHITE);
            r.clicked()
        };
        if overlay_button(Icon::Expand, tr!("Vollbild (Esc beendet)", "Full screen (Esc to exit)"), "full") {
            acts.push(Action::View(Viewer::Stream(focus)));
        }
        if let Some(p) = focus {
            if overlay_button(Icon::Close, tr!("Ausblenden (spart Bandbreite)", "Hide (saves bandwidth)"), "hide") {
                acts.push(Action::Watch(p, false));
            }
        }
        ui.add_space(8.0);
    }

    /// Large view of an image or a stream covering the whole window.
    fn viewer(&mut self, ctx: &egui::Context, core: &Core, acts: &mut Vec<Action>) {
        let Some(v) = self.viewer else { return };
        let tex = match v {
            Viewer::Image(id) => self.img_tex.get(&id).cloned().flatten(),
            Viewer::Stream(who) => {
                if !Self::sharers(core).contains(&who) {
                    acts.push(Action::CloseViewer);
                    return;
                }
                self.stream_texture(ctx, core, who)
            }
        };
        let screen = ctx.screen_rect();
        egui::Area::new(Id::new("viewer")).order(egui::Order::Foreground).fixed_pos(screen.min).show(ctx, |ui| {
            let backdrop = ui.allocate_rect(screen, Sense::click());
            ui.painter().rect_filled(screen, 0, Color32::from_black_alpha(if matches!(v, Viewer::Stream(_)) { 255 } else { 235 }));
            if let Some(t) = &tex {
                let [w, h] = t.size();
                let (w, h) = (w.max(1) as f32, h.max(1) as f32);
                let mut scale = (screen.width() / w).min(screen.height() / h);
                if matches!(v, Viewer::Image(_)) {
                    scale = scale.min(1.0) * 0.95;
                }
                let r = Rect::from_center_size(screen.center(), vec2(w * scale, h * scale));
                egui::Image::new((t.id(), r.size())).paint_at(ui, r);
            }
            let close = Rect::from_min_size(egui::pos2(screen.right() - 52.0, screen.top() + 14.0), vec2(38.0, 38.0));
            let cr = ui.interact(close, Id::new("viewer_close"), Sense::click()).on_hover_text(tr!("Schließen (Esc)", "Close (Esc)"));
            ui.painter().circle_filled(close.center(), 19.0, Color32::from_white_alpha(if cr.hovered() { 60 } else { 30 }));
            icons::paint(ui.painter(), close.shrink(10.0), Icon::Close, Color32::WHITE);
            let esc = ui.input(|i| i.key_pressed(Key::Escape));
            let backdrop_click = matches!(v, Viewer::Image(_)) && backdrop.clicked();
            if cr.clicked() || esc || backdrop_click || backdrop.double_clicked() {
                acts.push(Action::CloseViewer);
            }
        });
    }

    fn messages(&mut self, ui: &mut Ui, core: &Core, key: ChatKey, pal: &Palette, acts: &mut Vec<Action>) {
        let ctx = ui.ctx().clone();
        let empty = Vec::new();
        let msgs = core.chat(&key).map(|c| &c.messages).unwrap_or(&empty);
        ScrollArea::vertical()
            .id_salt(("msgs", format!("{key:?}")))
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // conversation start: large picture, name and a short line
                ui.add_space(22.0);
                let (title, who) = match key {
                    ChatKey::Direct(p) => (core.display_name(&p), core.display_name(&p)),
                    ChatKey::Group(g) => {
                        let name = core.store.config.group(&g).map(|g| g.name.clone()).unwrap_or_default();
                        let quoted = if i18n::is_en() { format!("“{name}”") } else { format!("„{name}“") };
                        (name, quoted)
                    }
                };
                ui.horizontal(|ui| {
                    ui.add_space(18.0);
                    ui.vertical(|ui| {
                        match key {
                            ChatKey::Direct(p) => {
                                let tex = self.peer_tex(&ctx, core, &p);
                                widgets::avatar(ui, tex, 76.0, Presence::None, false, pal.bg_main, pal);
                            }
                            ChatKey::Group(g) => {
                                let seed = u32::from_le_bytes([g.0[0], g.0[1], g.0[2], g.0[3]]);
                                widgets::group_avatar(ui, &title, seed, 76.0, pal);
                            }
                        }
                        ui.add_space(8.0);
                        ui.label(RichText::new(&title).size(24.0).strong().color(pal.text));
                        ui.label(
                            RichText::new(trf!("Hier beginnt deine Unterhaltung mit {who}.", "This is the start of your conversation with {who}."))
                                .size(13.5)
                                .color(pal.text_weak),
                        );
                    });
                });
                ui.add_space(14.0);
                let line_y = ui.cursor().top();
                let full = ui.max_rect();
                ui.painter().hline((full.left() + 16.0)..=(full.right() - 16.0), line_y, egui::Stroke::new(1.0_f32, pal.border));
                ui.add_space(6.0);
                let mut prev_from: Option<Option<PeerId>> = None;
                for m in msgs {
                    if m.status == MsgStatus::System {
                        ui.add_space(4.0);
                        ui.vertical_centered(|ui| {
                            ui.label(RichText::new(format!("{} · {}", m.text, m.time)).size(12.0).italics().color(pal.text_faint));
                        });
                        ui.add_space(4.0);
                        prev_from = None;
                        continue;
                    }
                    let header = prev_from != Some(m.from);
                    prev_from = Some(m.from);
                    let mine = m.from == Some(core.me);
                    if header {
                        ui.add_space(8.0);
                    }
                    // background slot: filled in after the row when the pointer is over it
                    let bg = ui.painter().add(egui::Shape::Noop);
                    let row = ui.horizontal_top(|ui| {
                        ui.add_space(10.0);
                        if header {
                            let tex = match m.from {
                                Some(p) => self.peer_tex(&ctx, core, &p),
                                None => self.default_avatar.id(),
                            };
                            widgets::avatar(ui, tex, 38.0, Presence::None, false, pal.bg_main, pal);
                        } else {
                            // same width and spacing as the avatar, so follow-up lines align
                            ui.allocate_exact_size(vec2(38.0, 1.0), Sense::hover());
                        }
                        ui.add_space(4.0);
                        ui.vertical(|ui| {
                            ui.set_max_width((ui.available_width() - 16.0).max(50.0));
                            ui.spacing_mut().item_spacing.y = 2.0;
                            if header {
                                ui.horizontal(|ui| {
                                    let name = m.from.map(|p| core.display_name(&p)).unwrap_or_default();
                                    let col = if mine { pal.accent } else { pal.text };
                                    ui.label(RichText::new(name).size(15.0).strong().color(col));
                                    ui.label(RichText::new(&m.time).size(11.5).color(pal.text_faint));
                                });
                            }
                            let col = if m.status == MsgStatus::Failed { pal.text_faint } else { pal.text };
                            if !m.text.is_empty() {
                                ui.add(egui::Label::new(RichText::new(&m.text).color(col)).wrap().selectable(true));
                            }
                            if let Some(att) = &m.attachment {
                                ui.add_space(2.0);
                                self.attachment_view(ui, core, m, att, pal, acts);
                            }
                            match m.status {
                                MsgStatus::Sending => {
                                    ui.label(RichText::new(tr!("wird zugestellt …", "sending …")).size(11.0).color(pal.text_faint));
                                }
                                MsgStatus::Failed => {
                                    ui.label(
                                        RichText::new(tr!("Nicht zugestellt – Empfänger war nicht erreichbar", "Not delivered – recipient was not available"))
                                            .size(11.0)
                                            .color(pal.danger),
                                    );
                                }
                                _ => {}
                            }
                        });
                    });
                    let full = ui.max_rect();
                    let r = Rect::from_x_y_ranges(full.x_range(), row.response.rect.y_range()).expand2(vec2(0.0, 2.0));
                    if ui.rect_contains_pointer(r) {
                        ui.painter().set(bg, egui::epaint::RectShape::filled(r.shrink2(vec2(4.0, 0.0)), 6, pal.bg_hover.gamma_multiply(0.7)));
                        if !header {
                            // follow-up line: show the time in the empty avatar column
                            ui.painter().text(
                                egui::pos2(r.left() + 29.0, row.response.rect.top() + 9.0),
                                Align2::CENTER_CENTER,
                                &m.time,
                                FontId::proportional(10.5),
                                pal.text_faint,
                            );
                        }
                    }
                }
                ui.add_space(10.0);
            });
    }

    /// File or image in a message.
    fn attachment_view(&mut self, ui: &mut Ui, core: &Core, m: &ChatMessage, a: &Attachment, pal: &Palette, acts: &mut Vec<Action>) {
        let mine = m.from == Some(core.me);
        let from = m.from.unwrap_or(core.me);
        let pct = if a.size > 0 { (a.bytes as f64 / a.size as f64 * 100.0) as u32 } else { 0 };
        if a.image {
            if let Some(data) = &a.data {
                let ctx = ui.ctx().clone();
                let tex = self
                    .img_tex
                    .entry(a.file_id)
                    .or_insert_with(|| widgets::decode_image(data, 2048).map(|img| ctx.load_texture(format!("img{}", a.file_id), img, egui::TextureOptions::LINEAR)))
                    .clone();
                if let Some(tex) = tex {
                    let [w, h] = tex.size();
                    let (w, h) = (w.max(1) as f32, h.max(1) as f32);
                    let scale = (360.0 / w).min(280.0 / h).min(1.0);
                    let size = vec2(w * scale, h * scale);
                    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
                    egui::Image::new((tex.id(), size)).corner_radius(8).paint_at(ui, rect);
                    let resp = resp.on_hover_cursor(egui::CursorIcon::ZoomIn).on_hover_text(&a.name);
                    if resp.clicked() {
                        acts.push(Action::View(Viewer::Image(a.file_id)));
                    }
                    if mine {
                        if matches!(a.state, FileState::Waiting | FileState::Transferring) {
                            ui.label(RichText::new(trf!("wird gesendet … {pct} %", "sending … {pct} %")).size(11.0).color(pal.text_faint));
                        } else if a.state == FileState::Failed {
                            let e = a.error.clone().unwrap_or_else(|| tr!("Nicht zugestellt", "Not delivered").into());
                            ui.label(RichText::new(e).size(11.0).color(pal.danger));
                        }
                    } else if ui.small_button(tr!("Speichern …", "Save …")).clicked() {
                        acts.push(Action::SaveImage(data.clone(), a.name.clone()));
                    }
                    return;
                }
                // cannot be displayed: continue as a normal file
            } else if matches!(a.state, FileState::Transferring | FileState::Waiting) {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(14.0));
                    ui.label(RichText::new(trf!("Bild wird geladen … {pct} %", "Loading image … {pct} %")).size(12.0).color(pal.text_faint));
                });
                return;
            } else if a.state == FileState::Done {
                ui.label(RichText::new(tr!("Bild nicht mehr im Speicher", "Image no longer in memory")).size(12.0).italics().color(pal.text_faint));
                return;
            }
        }
        let (status, status_col) = match a.state {
            FileState::Offered => (human_size(a.size), pal.text_faint),
            FileState::Waiting => (trf!("{} · wartet auf Annahme …", "{} · waiting for acceptance …", human_size(a.size)), pal.text_faint),
            FileState::Transferring => (trf!("{} von {} · {pct} %", "{} of {} · {pct} %", human_size(a.bytes), human_size(a.size)), pal.text_faint),
            FileState::Done if !mine => (trf!("Gespeichert · {}", "Saved · {}", human_size(a.size)), pal.available),
            FileState::Done if a.done_count > 1 => (trf!("An {} gesendet · {}", "Sent to {} · {}", a.done_count, human_size(a.size)), pal.available),
            FileState::Done => (trf!("Gesendet · {}", "Sent · {}", human_size(a.size)), pal.available),
            FileState::Failed => (a.error.clone().unwrap_or_else(|| tr!("Fehlgeschlagen", "Failed").into()), pal.danger),
            FileState::Declined => (tr!("Abgelehnt", "Declined").into(), pal.text_faint),
            FileState::Cancelled => (a.error.clone().unwrap_or_else(|| tr!("Abgebrochen", "Cancelled").into()), pal.text_faint),
        };
        Frame::NONE
            .fill(pal.bg_card)
            .stroke(egui::Stroke::new(1.0_f32, pal.border))
            .corner_radius(10)
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width().min(380.0));
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::hover());
                    icons::paint(ui.painter(), r, if a.image { Icon::Image } else { Icon::File }, pal.accent);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.add(egui::Label::new(RichText::new(&a.name).strong().color(pal.text)).truncate());
                        ui.add(egui::Label::new(RichText::new(status).size(11.5).color(status_col)).wrap());
                    });
                });
                if a.state == FileState::Transferring {
                    ui.add(egui::ProgressBar::new(pct as f32 / 100.0).desired_height(6.0).fill(pal.accent));
                }
                if !mine && a.state == FileState::Offered && is_risky_file(&a.name) {
                    ui.add(
                        egui::Label::new(
                            RichText::new(tr!(
                                "Achtung: Dieser Dateityp kann Programme ausführen. Nur öffnen, wenn du dem Absender vertraust.",
                                "Warning: this file type can run programs. Only open it if you trust the sender."
                            ))
                            .size(11.5)
                            .color(pal.danger),
                        )
                        .wrap(),
                    );
                }
                ui.horizontal(|ui| match (mine, a.state) {
                    (false, FileState::Offered) => {
                        if widgets::primary_button(ui, tr!("Herunterladen", "Download"), pal).clicked() {
                            acts.push(Action::AcceptFile(from, a.file_id, a.name.clone()));
                        }
                        if widgets::secondary_button(ui, tr!("Ablehnen", "Decline"), pal).clicked() {
                            acts.push(Action::DeclineFile(from, a.file_id));
                        }
                    }
                    (false, FileState::Transferring) => {
                        if widgets::secondary_button(ui, tr!("Abbrechen", "Cancel"), pal).clicked() {
                            acts.push(Action::DeclineFile(from, a.file_id));
                        }
                    }
                    (false, FileState::Done) => {
                        if let Some(p) = &a.saved {
                            if widgets::secondary_button(ui, tr!("Im Ordner anzeigen", "Show in folder"), pal).clicked() {
                                acts.push(Action::Reveal(p.clone()));
                            }
                        }
                    }
                    (true, FileState::Waiting | FileState::Transferring)
                        if widgets::secondary_button(ui, tr!("Abbrechen", "Cancel"), pal).clicked() => {
                            acts.push(Action::CancelFile(a.file_id));
                        }
                    _ => {}
                });
            });
    }

    fn composer(&mut self, ui: &mut Ui, core: &Core, key: ChatKey, pal: &Palette, acts: &mut Vec<Action>) {
        let (hint, enabled) = match key {
            ChatKey::Direct(p) => {
                let n = core.display_name(&p);
                if !core.is_friend(&p) {
                    (trf!("Warte, bis {n} deine Anfrage annimmt …", "Waiting for {n} to accept your request …"), false)
                } else if core.is_available(&p) {
                    (trf!("Nachricht an {n}", "Message {n}"), true)
                } else {
                    (trf!("{n} ist offline – Nachrichten werden nicht zugestellt", "{n} is offline – messages will not be delivered"), true)
                }
            }
            ChatKey::Group(g) => {
                let name = core.store.config.group(&g).map(|g| g.name.clone()).unwrap_or_default();
                (trf!("Nachricht an {name}", "Message {name}"), true)
            }
        };
        let text = self.composer.entry(key).or_default();
        // a subtle accent outline while the input has the focus
        let focused = ui.memory(|m| m.has_focus(Id::new(("composer", format!("{key:?}")))));
        let outline = if focused { pal.accent.gamma_multiply(0.7) } else { Color32::TRANSPARENT };
        Frame::NONE
            .fill(pal.bg_input)
            .stroke(egui::Stroke::new(1.0_f32, outline))
            .corner_radius(12)
            .inner_margin(Margin { left: 10, right: 6, top: 7, bottom: 7 })
            .show(ui, |ui| {
            ui.add_enabled_ui(enabled, |ui| {
                ui.horizontal(|ui| {
                    let clip = icons::button(ui, Icon::Paperclip, 32.0, pal.text_weak, pal.bg_hover, tr!("Datei oder Bild senden", "Send file or image"));
                    let pid = Id::new(("attach", format!("{key:?}")));
                    if clip.clicked() {
                        ui.memory_mut(|m| m.toggle_popup(pid));
                    }
                    egui::popup::popup_above_or_below_widget(ui, pid, &clip, egui::AboveOrBelow::Above, egui::PopupCloseBehavior::CloseOnClick, |ui| {
                        ui.set_min_width(230.0);
                        if ui.button(tr!("Datei auswählen …", "Choose file …")).clicked() {
                            acts.push(Action::PickFiles(key));
                        }
                        if ui.button(tr!("Bild aus der Zwischenablage", "Image from clipboard")).clicked() {
                            acts.push(Action::PasteImage(key));
                        }
                    });
                    let id = Id::new(("composer", format!("{key:?}")));
                    let w = ui.available_width() - 40.0;
                    let resp = ui.add(
                        TextEdit::multiline(text)
                            .id(id)
                            .frame(false)
                            .desired_rows(1)
                            .desired_width(w)
                            .hint_text(RichText::new(hint).color(pal.text_faint))
                            .return_key(KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter))
                            .text_color(pal.text),
                    );
                    if self.focus_composer {
                        resp.request_focus();
                        self.focus_composer = false;
                    }
                    let enter = resp.has_focus() && ui.input(|i| i.key_pressed(Key::Enter) && !i.modifiers.shift);
                    let can_send = !text.trim().is_empty();
                    let col = if can_send { pal.accent } else { pal.text_faint };
                    let clicked = icons::button(ui, Icon::Send, 32.0, col, pal.bg_hover, tr!("Senden (Enter)", "Send (Enter)")).clicked();
                    if (enter || clicked) && can_send {
                        acts.push(Action::Send(key, std::mem::take(text)));
                        resp.request_focus();
                    }
                });
            });
        });
    }

    fn members_panel(&mut self, ui: &mut Ui, core: &Core, g: GroupId, pal: &Palette, acts: &mut Vec<Action>) {
        let ctx = ui.ctx().clone();
        let Some(group) = core.store.config.group(&g) else { return };
        let mut members: Vec<_> = group.members.iter().collect();
        members.sort_by_key(|m| core.display_name(&m.id).to_lowercase());
        let (on, off): (Vec<_>, Vec<_>) = members.into_iter().partition(|m| m.id == core.me || core.is_available(&m.id));
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for (title, list, avail) in [(available_label(), on, true), ("Offline", off, false)] {
                if list.is_empty() {
                    continue;
                }
                widgets::section_label(ui, &format!("{title} — {}", list.len()), pal);
                for m in list {
                    let tex = self.peer_tex(&ctx, core, &m.id);
                    let (rect, resp) = list_row(ui, 44.0, false, pal);
                    let mut name = core.display_name(&m.id);
                    if m.id == core.me {
                        name.push(' ');
                        name.push_str(tr!("(du)", "(you)"));
                    }
                    let in_call = core.group_calls.get(&g).map(|c| c.participants.contains(&m.id)).unwrap_or(false);
                    let sub = if in_call {
                        tr!("im Anruf", "in call")
                    } else if core.is_friend(&m.id) || m.id == core.me {
                        ""
                    } else {
                        tr!("kein Freund", "not a friend")
                    };
                    let r = Rect::from_center_size(egui::pos2(rect.left() + 22.0, rect.center().y), vec2(30.0, 30.0));
                    widgets::paint_avatar(ui.painter(), r, tex, if avail { Presence::Available } else { Presence::Offline }, false, row_bg(false, resp.hovered(), pal), pal);
                    let painter = ui.painter().with_clip_rect(Rect::from_min_max(egui::pos2(rect.left() + 44.0, rect.top()), egui::pos2(rect.right() - 6.0, rect.bottom())));
                    let name_col = if avail { pal.text } else { pal.text_faint };
                    if sub.is_empty() {
                        painter.text(egui::pos2(rect.left() + 46.0, rect.center().y), Align2::LEFT_CENTER, &name, FontId::proportional(13.5), name_col);
                    } else {
                        painter.text(egui::pos2(rect.left() + 46.0, rect.center().y - 7.0), Align2::LEFT_CENTER, &name, FontId::proportional(13.5), name_col);
                        let c = if in_call { pal.available } else { pal.text_faint };
                        painter.text(egui::pos2(rect.left() + 46.0, rect.center().y + 9.0), Align2::LEFT_CENTER, sub, FontId::proportional(11.0), c);
                    }
                    if m.id != core.me {
                        let id = m.id;
                        let is_friend = core.store.config.friend(&id).is_some();
                        let code = FriendCode {
                            id,
                            name: m.name.clone(),
                            addrs: {
                                let mut a = m.addrs.clone();
                                if let Some(l) = core.live.get(&id) {
                                    crate::util::merge_addrs(&mut a, l.addrs.clone());
                                }
                                a
                            },
                        }
                        .encode();
                        resp.context_menu(|ui| {
                            if is_friend {
                                if ui.button(tr!("Nachricht senden", "Send message")).clicked() {
                                    acts.push(Action::Select(Some(ChatKey::Direct(id))));
                                    ui.close_menu();
                                }
                            } else if ui.button(tr!("Als Freund hinzufügen …", "Add as friend …")).clicked() {
                                acts.push(Action::Open(Dialog::AddFriend { code: code.clone(), nickname: String::new() }));
                                ui.close_menu();
                            }
                        });
                    }
                }
            }
        });
    }

    // ------------------------------------------------------------ dialogs

    fn dialogs(&mut self, ctx: &egui::Context, core: &Core, pal: &Palette, acts: &mut Vec<Action>) {
        if self.dialog.is_none() {
            return;
        }
        let my_tex = self.my_tex(ctx, core);
        let devices = &self.devices;
        let Some(dialog) = &mut self.dialog else { return };
        let frame = Frame::NONE.fill(pal.bg_card).corner_radius(12).inner_margin(Margin::same(22)).stroke(egui::Stroke::new(1.0_f32, pal.border));
        let modal = egui::Modal::new(Id::new("dialog")).frame(frame).show(ctx, |ui| {
            ui.set_width(400.0);
            let keep_hint = tr!(
                "Leer lassen, um den Namen zu verwenden, den die Person selbst gewählt hat.",
                "Leave empty to use the name the person chose themselves."
            );
            match dialog {
                Dialog::AddFriend { code, nickname } => {
                    dialog_title(ui, tr!("Freund hinzufügen", "Add friend"), pal);
                    ui.label(
                        RichText::new(tr!(
                            "Gib den Code deines Freundes ein (z. B. K7F2Q-9XM4T) oder füge seine Einladung ein.",
                            "Enter your friend's code (e.g. K7F2Q-9XM4T) or paste their invitation."
                        ))
                        .size(12.5)
                        .color(pal.text_weak),
                    );
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        field_label(ui, "Code", pal);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button(tr!("Einfügen", "Paste")).clicked() {
                                if let Some(t) = read_clipboard() {
                                    *code = t;
                                }
                            }
                        });
                    });
                    let rc = ui.add(
                        TextEdit::multiline(code)
                            .desired_rows(1)
                            .desired_width(f32::INFINITY)
                            .hint_text("K7F2Q-9XM4T")
                            .font(egui::TextStyle::Monospace)
                            .return_key(KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter)),
                    );
                    focus_once(ui, &rc);
                    // result: found person or error message
                    let person: Option<FriendCode> = match classify(code) {
                        AddInput::Empty => None,
                        AddInput::Long => match core.preview_code(code) {
                            Ok(c) => {
                                let who = if c.name.is_empty() { c.id.short() } else { c.name.clone() };
                                ui.label(RichText::new(trf!("Code von {who} erkannt (ID {})", "Code from {who} detected (ID {})", c.id.short())).size(12.0).color(pal.available));
                                Some(c)
                            }
                            Err(e) => {
                                ui.label(RichText::new(e).size(12.0).color(pal.danger));
                                None
                            }
                        },
                        AddInput::Short(bits) => short_code_status(ui, core, bits, pal, acts),
                    };
                    let (their, their_id) = match &person {
                        Some(c) => (c.name.clone(), Some(c.id)),
                        None => (String::new(), None),
                    };
                    if let Some(id) = their_id {
                        clash_warning(ui, core, &id, &their, pal);
                    }
                    ui.add_space(8.0);
                    field_label(ui, tr!("Name für diesen Freund", "Name for this friend"), pal);
                    let hint = if their.is_empty() { tr!("Name (optional)", "Name (optional)").to_string() } else { their.clone() };
                    let r = ui.add(TextEdit::singleline(nickname).hint_text(hint).desired_width(f32::INFINITY).char_limit(crate::util::MAX_NAME_LEN));
                    ui.label(RichText::new(keep_hint).size(11.5).color(pal.text_faint));
                    let ok = person.is_some();
                    let enter = submitted(ui, &r) || (rc.has_focus() && ui.input(|i| i.key_pressed(Key::Enter) && !i.modifiers.shift));
                    // if the person already sent us a request, it is accepted directly
                    let label = if their_id.map(|id| core.requests.iter().any(|q| q.id == id)).unwrap_or(false) {
                        tr!("Annehmen", "Accept")
                    } else {
                        tr!("Anfrage senden", "Send request")
                    };
                    dialog_buttons(ui, pal, label, ok, acts, || Action::AddFriendCode(person.clone().expect("ok"), nickname.clone()), enter);
                }
                Dialog::AcceptRequest { id, nickname, their } => {
                    dialog_title(ui, tr!("Freundschaftsanfrage annehmen", "Accept friend request"), pal);
                    ui.label(RichText::new(trf!("{their} möchte mit dir befreundet sein.", "{their} wants to be your friend.")).color(pal.text_weak));
                    ui.label(RichText::new(trf!("ID: {}", "ID: {}", id.short())).size(11.5).color(pal.text_faint));
                    clash_warning(ui, core, id, their, pal);
                    ui.add_space(10.0);
                    field_label(ui, tr!("Name für diesen Freund", "Name for this friend"), pal);
                    let r = ui.add(TextEdit::singleline(nickname).hint_text(their.as_str()).desired_width(f32::INFINITY).char_limit(crate::util::MAX_NAME_LEN));
                    focus_once(ui, &r);
                    ui.label(RichText::new(keep_hint).size(11.5).color(pal.text_faint));
                    let enter = submitted(ui, &r);
                    let id = *id;
                    dialog_buttons(ui, pal, tr!("Annehmen", "Accept"), true, acts, || Action::AcceptRequest(id, nickname.clone()), enter);
                }
                Dialog::RenameFriend { id, nickname, their } => {
                    dialog_title(ui, tr!("Freund umbenennen", "Rename friend"), pal);
                    field_label(ui, "Name", pal);
                    let hint = if their.is_empty() { "Name".to_string() } else { their.clone() };
                    let r = ui.add(TextEdit::singleline(nickname).hint_text(hint).desired_width(f32::INFINITY).char_limit(crate::util::MAX_NAME_LEN));
                    focus_once(ui, &r);
                    ui.label(RichText::new(keep_hint).size(11.5).color(pal.text_faint));
                    let enter = submitted(ui, &r);
                    let id = *id;
                    dialog_buttons(ui, pal, tr!("Speichern", "Save"), true, acts, || Action::RenameFriend(id, nickname.clone()), enter);
                }
                Dialog::RemoveFriend { id } => {
                    dialog_title(ui, tr!("Freund entfernen", "Remove friend"), pal);
                    let n = core.display_name(id);
                    ui.label(RichText::new(trf!("Möchtest du {n} wirklich als Freund entfernen?", "Do you really want to remove {n} as a friend?")).color(pal.text_weak));
                    let id = *id;
                    danger_buttons(ui, pal, tr!("Entfernen", "Remove"), acts, Action::RemoveFriend(id));
                }
                Dialog::CreateGroup { name, selected } => {
                    dialog_title(ui, tr!("Gruppe erstellen", "Create group"), pal);
                    field_label(ui, tr!("Gruppenname", "Group name"), pal);
                    ui.add(TextEdit::singleline(name).hint_text(tr!("z. B. Spieleabend", "e.g. Game night")).desired_width(f32::INFINITY).char_limit(crate::util::MAX_NAME_LEN));
                    ui.add_space(8.0);
                    field_label(ui, tr!("Freunde auswählen", "Select friends"), pal);
                    friend_picker(ui, core, selected, &[], pal);
                    let ok = !selected.is_empty();
                    let sel: Vec<PeerId> = selected.iter().copied().collect();
                    dialog_buttons(ui, pal, tr!("Erstellen", "Create"), ok, acts, || Action::CreateGroup(name.clone(), sel.clone()), false);
                }
                Dialog::AddMembers { group, selected } => {
                    dialog_title(ui, tr!("Mitglieder hinzufügen", "Add members"), pal);
                    let existing: Vec<PeerId> = core.store.config.group(group).map(|g| g.members.iter().map(|m| m.id).collect()).unwrap_or_default();
                    friend_picker(ui, core, selected, &existing, pal);
                    let ok = !selected.is_empty();
                    let sel: Vec<PeerId> = selected.iter().copied().collect();
                    let g = *group;
                    dialog_buttons(ui, pal, tr!("Hinzufügen", "Add"), ok, acts, || Action::AddMembers(g, sel.clone()), false);
                }
                Dialog::RenameGroup { group, name } => {
                    dialog_title(ui, tr!("Gruppe umbenennen", "Rename group"), pal);
                    field_label(ui, tr!("Gruppenname", "Group name"), pal);
                    let r = ui.add(TextEdit::singleline(name).desired_width(f32::INFINITY).char_limit(crate::util::MAX_NAME_LEN));
                    focus_once(ui, &r);
                    let enter = submitted(ui, &r);
                    let g = *group;
                    let ok = !name.trim().is_empty();
                    dialog_buttons(ui, pal, tr!("Speichern", "Save"), ok, acts, || Action::RenameGroup(g, name.clone()), enter);
                }
                Dialog::LeaveGroup { group } => {
                    dialog_title(ui, tr!("Gruppe verlassen", "Leave group"), pal);
                    let n = core.store.config.group(group).map(|g| g.name.clone()).unwrap_or_default();
                    ui.label(RichText::new(trf!("Möchtest du „{n}“ wirklich verlassen?", "Do you really want to leave “{n}”?")).color(pal.text_weak));
                    let g = *group;
                    danger_buttons(ui, pal, tr!("Verlassen", "Leave"), acts, Action::LeaveGroup(g));
                }
                Dialog::Settings(d) => {
                    settings_dialog(ui, core, d, devices, pal, acts, my_tex);
                }
                Dialog::SendFiles { key, files } => {
                    let n = files.len();
                    dialog_title(ui, if n == 1 { tr!("Datei senden", "Send file") } else { tr!("Dateien senden", "Send files") }, pal);
                    let to = match key {
                        ChatKey::Direct(p) => core.display_name(p),
                        ChatKey::Group(g) => core.store.config.group(g).map(|g| g.name.clone()).unwrap_or_default(),
                    };
                    ui.label(RichText::new(trf!("An {to}", "To {to}")).color(pal.text_weak));
                    ui.add_space(6.0);
                    let mut remove = None;
                    ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                        for (i, f) in files.iter().enumerate() {
                            ui.horizontal(|ui| {
                                let (r, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
                                icons::paint(ui.painter(), r, if f.image.is_some() { Icon::Image } else { Icon::File }, pal.accent);
                                ui.add(egui::Label::new(RichText::new(&f.name).color(pal.text)).truncate());
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if icons::button(ui, Icon::Close, 24.0, pal.text_faint, pal.bg_hover, tr!("Entfernen", "Remove")).clicked() {
                                        remove = Some(i);
                                    }
                                    ui.label(RichText::new(human_size(f.size)).size(12.0).color(pal.text_faint));
                                });
                            });
                        }
                    });
                    if let Some(i) = remove {
                        files.remove(i);
                    }
                    let (k, list) = (*key, files.clone());
                    let enter = ui.input(|i| i.key_pressed(Key::Enter));
                    dialog_buttons(ui, pal, tr!("Senden", "Send"), !list.is_empty(), acts, move || Action::SendFiles(k, list), enter);
                }
                Dialog::ShareScreen { monitors, sel, quality, fps } => {
                    dialog_title(ui, tr!("Bildschirm teilen", "Share screen"), pal);
                    match monitors {
                        Err(e) => {
                            ui.add(egui::Label::new(RichText::new(e.as_str()).color(pal.danger)).wrap());
                            dialog_buttons(ui, pal, tr!("Übertragung starten", "Start sharing"), false, acts, || Action::CloseDialog, false);
                        }
                        Ok(list) => {
                            *sel = (*sel).min(list.len() - 1);
                            field_label(ui, tr!("Bildschirm", "Screen"), pal);
                            egui::ComboBox::from_id_salt("share_monitor")
                                .width(ui.available_width())
                                .selected_text(list[*sel].label(*sel))
                                .show_ui(ui, |ui| {
                                    for (i, m) in list.iter().enumerate() {
                                        ui.selectable_value(sel, i, m.label(i));
                                    }
                                });
                            ui.add_space(8.0);
                            field_label(ui, tr!("Qualität", "Quality"), pal);
                            for q in Quality::ALL {
                                ui.radio_value(quality, q, q.label());
                            }
                            ui.add_space(8.0);
                            field_label(ui, tr!("Bilder pro Sekunde", "Frames per second"), pal);
                            ui.horizontal(|ui| {
                                for f in FPS_CHOICES {
                                    ui.selectable_value(fps, f, format!("{f} FPS"));
                                }
                            });
                            ui.add_space(8.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(tr!(
                                        "Mehr Qualität und FPS brauchen mehr Bandbreite und Rechenleistung. Reicht die Verbindung nicht, lässt EasyTalk automatisch Bilder aus.",
                                        "Higher quality and FPS need more bandwidth and CPU. If the connection can't keep up, EasyTalk skips frames automatically."
                                    ))
                                    .size(11.5)
                                    .color(pal.text_faint),
                                )
                                .wrap(),
                            );
                            let (m, q, f) = (list[*sel].clone(), *quality, *fps);
                            dialog_buttons(ui, pal, tr!("Übertragung starten", "Start sharing"), true, acts, move || Action::StartShare(m, q, f), false);
                        }
                    }
                }
            }
        });
        if modal.should_close() {
            acts.push(Action::CloseDialog);
        }
    }

    fn onboarding(&mut self, ctx: &egui::Context, core: &Core, pal: &Palette, acts: &mut Vec<Action>) {
        let my_tex = self.my_tex(ctx, core);
        let frame = Frame::NONE.fill(pal.bg_card).corner_radius(14).inner_margin(Margin::same(26)).stroke(egui::Stroke::new(1.0_f32, pal.border));
        egui::Modal::new(Id::new("onboarding")).frame(frame).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.vertical_centered(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(64.0, 64.0), Sense::hover());
                ui.painter().image(self.logo.id(), r, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                ui.add_space(8.0);
                ui.label(RichText::new(tr!("Willkommen bei EasyTalk", "Welcome to EasyTalk")).size(21.0).strong().color(pal.text));
                ui.label(RichText::new(tr!("Wie sollen dich deine Freunde sehen?", "How should your friends see you?")).color(pal.text_weak));
                ui.add_space(14.0);
                let resp = widgets::avatar(ui, my_tex, 84.0, Presence::None, false, pal.bg_card, pal).on_hover_text(tr!("Profilbild wählen", "Choose profile picture"));
                if resp.hovered() {
                    ui.painter().circle_filled(resp.rect.center(), 42.0, Color32::from_black_alpha(120));
                    icons::paint(ui.painter(), Rect::from_center_size(resp.rect.center(), vec2(28.0, 28.0)), Icon::Image, Color32::WHITE);
                }
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    acts.push(Action::PickAvatar);
                }
                ui.label(
                    RichText::new(tr!("Profilbild (optional) – klicke auf das Bild", "Profile picture (optional) – click the image"))
                        .size(11.5)
                        .color(pal.text_faint),
                );
                ui.add_space(12.0);
            });
            field_label(ui, tr!("Dein Name", "Your name"), pal);
            let r = ui.add(
                TextEdit::singleline(&mut self.onboarding_name)
                    .hint_text(tr!("z. B. Alex", "e.g. Alex"))
                    .desired_width(f32::INFINITY)
                    .char_limit(crate::util::MAX_NAME_LEN),
            );
            focus_once(ui, &r);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(tr!("Sprache", "Language")).size(12.0).color(pal.text_weak));
                language_picker(ui, acts);
            });
            ui.add_space(10.0);
            let ok = !self.onboarding_name.trim().is_empty();
            let enter = submitted(ui, &r);
            ui.add_enabled_ui(ok, |ui| {
                if ui
                    .add_sized(
                        [ui.available_width(), 38.0],
                        egui::Button::new(RichText::new(tr!("Los geht's", "Let's go")).color(pal.on_accent).strong()).fill(pal.accent).corner_radius(8),
                    )
                    .clicked()
                    || (enter && ok)
                {
                    acts.push(Action::SetName(self.onboarding_name.clone()));
                }
            });
        });
    }

    fn incoming_call(&mut self, ctx: &egui::Context, core: &Core, pal: &Palette, acts: &mut Vec<Action>) {
        let Some(inc) = &core.incoming else { return };
        let tex = self.peer_tex(ctx, core, &inc.from);
        egui::Area::new(Id::new("incoming_call"))
            .anchor(Align2::CENTER_TOP, vec2(0.0, 18.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                Frame::NONE
                    .fill(pal.bg_card)
                    .stroke(egui::Stroke::new(1.0_f32, pal.border))
                    .corner_radius(14)
                    .inner_margin(Margin::same(16))
                    .shadow(egui::Shadow { offset: [0, 8], blur: 30, spread: 0, color: Color32::from_black_alpha(120) })
                    .show(ui, |ui| {
                        ui.set_width(340.0);
                        ui.horizontal(|ui| {
                            let resp = widgets::avatar(ui, tex, 52.0, Presence::None, false, pal.bg_card, pal);
                            let t = ui.input(|i| i.time) as f32;
                            let a = ((t * 4.0).sin() * 0.5 + 0.5) * 0.9;
                            ui.painter().circle_stroke(resp.rect.center(), 30.0, egui::Stroke::new(2.5_f32, pal.available.gamma_multiply(a)));
                            ui.vertical(|ui| {
                                let name = core.display_name(&inc.from);
                                match inc.group.and_then(|g| core.store.config.group(&g)) {
                                    Some(g) => {
                                        ui.label(RichText::new(trf!("Gruppenanruf: {}", "Group call: {}", g.name)).strong().color(pal.text));
                                        ui.label(RichText::new(trf!("{name} ruft an …", "{name} is calling …")).size(12.5).color(pal.text_weak));
                                    }
                                    None => {
                                        ui.label(RichText::new(name).strong().size(16.0).color(pal.text));
                                        ui.label(RichText::new(tr!("ruft dich an …", "is calling you …")).size(12.5).color(pal.text_weak));
                                    }
                                }
                                if core.call.is_some() {
                                    ui.label(
                                        RichText::new(tr!("Annehmen beendet deinen aktuellen Anruf", "Accepting ends your current call"))
                                            .size(11.0)
                                            .color(pal.text_faint),
                                    );
                                }
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if icons::round_button(ui, Icon::PhoneOff, 42.0, pal.danger, pal.danger_hover, Color32::WHITE, tr!("Ablehnen", "Decline")).clicked() {
                                    acts.push(Action::DeclineCall);
                                }
                                if icons::round_button(ui, Icon::Phone, 42.0, pal.available, pal.available.gamma_multiply(0.85), Color32::WHITE, tr!("Annehmen", "Accept")).clicked() {
                                    acts.push(Action::AcceptCall);
                                }
                            });
                        });
                    });
            });
        ctx.request_repaint_after(Duration::from_millis(50));
    }

    fn toasts(&self, ctx: &egui::Context, core: &Core, pal: &Palette) {
        if core.toasts.is_empty() {
            return;
        }
        egui::Area::new(Id::new("toasts"))
            .anchor(Align2::RIGHT_BOTTOM, vec2(-18.0, -18.0))
            .order(egui::Order::Tooltip)
            .interactable(false)
            .show(ctx, |ui| {
                for t in &core.toasts {
                    let accent = match t.kind {
                        ToastKind::Info => pal.accent,
                        ToastKind::Success => pal.available,
                        ToastKind::Error => pal.danger,
                    };
                    Frame::NONE
                        .fill(pal.bg_card)
                        .stroke(egui::Stroke::new(1.0_f32, pal.border))
                        .corner_radius(10)
                        .inner_margin(Margin { left: 14, right: 14, top: 10, bottom: 10 })
                        .shadow(egui::Shadow { offset: [0, 4], blur: 18, spread: 0, color: Color32::from_black_alpha(90) })
                        .show(ui, |ui| {
                            ui.set_max_width(320.0);
                            ui.horizontal(|ui| {
                                let (r, _) = ui.allocate_exact_size(vec2(4.0, 20.0), Sense::hover());
                                ui.painter().rect_filled(r, 2, accent);
                                ui.add(egui::Label::new(RichText::new(&t.text).color(pal.text)).wrap());
                            });
                        });
                    ui.add_space(6.0);
                }
            });
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    // ------------------------------------------------------------ actions

    fn apply(&mut self, ctx: &egui::Context, core: &mut Core, action: Action) {
        match action {
            Action::Select(key) => {
                core.select(key);
                if key.is_some() {
                    self.focus_composer = true;
                }
            }
            Action::Call(key) => {
                core.start_call(key);
                core.select(Some(key));
            }
            Action::Hangup => core.hangup(),
            Action::AcceptCall => core.accept_call(),
            Action::DeclineCall => core.decline_call(),
            Action::ToggleMute => core.toggle_mute(),
            Action::ToggleDeafen => core.toggle_deafen(),
            Action::Open(Dialog::AddFriend { code, nickname }) => {
                // opened empty? Then take over a copied code right away
                let code = if code.is_empty() {
                    read_clipboard().map(|t| t.trim().to_string()).filter(|t| t.len() <= 4000 && offer_valid(core, t)).unwrap_or_default()
                } else {
                    code
                };
                self.dialog = Some(Dialog::AddFriend { code, nickname });
            }
            Action::Open(d) => self.dialog = Some(d),
            Action::DismissClip => self.clip_offer = None,
            Action::CloseDialog => {
                self.dialog = None;
                core.cancel_find();
            }
            Action::StartFind(bits) => core.start_find(bits),
            Action::AddFriendCode(c, nick) => match core.add_friend_code(c, &nick) {
                Ok(()) => self.dialog = None,
                Err(e) => core.toast(e, ToastKind::Error),
            },
            Action::CopyShortCode => {
                let c = core.me.short_code();
                self.clip_checked = c.clone();
                ctx.copy_text(c);
                core.toast(tr!("Dein Code wurde kopiert", "Your code was copied"), ToastKind::Success);
            }
            Action::OpenSettings => {
                self.devices = core.list_audio_devices();
                let s = &core.store.config.settings;
                self.dialog = Some(Dialog::Settings(Box::new(SettingsDraft {
                    tab: SettingsTab::General,
                    name: core.my_name().to_string(),
                    port: s.port.to_string(),
                    upnp: s.upnp,
                    lan: s.lan_discovery,
                    relay: s.relay,
                    findable: s.findable,
                    update_check: s.update_check,
                    extra: s.extra_addr.clone(),
                    input: s.input_device.clone(),
                    output: s.output_device.clone(),
                    sounds: s.sounds,
                })));
            }
            Action::DeclineRequest(id) => core.decline_request(id),
            Action::SetTheme(t) => {
                core.store.config.settings.theme = t;
                core.store.save();
            }
            Action::SetLanguage(l) => {
                i18n::set(l);
                core.store.config.settings.language = Some(l);
                core.store.save();
            }
            Action::Send(key, text) => core.send_chat(key, &text),
            Action::CopyCode => {
                let text = core.invite_text();
                // don't offer our own invitation as "detected" right away
                self.clip_checked = text.clone();
                ctx.copy_text(text);
                core.toast(tr!("Einladung kopiert – schicke sie an deine Freunde", "Invitation copied – send it to your friends"), ToastKind::Success);
            }
            Action::PickAvatar => {
                if self.file_rx.is_none() {
                    let (tx, rx) = std::sync::mpsc::channel();
                    let (title, filter) = (tr!("Profilbild wählen", "Choose profile picture"), tr!("Bilder", "Images"));
                    std::thread::spawn(move || {
                        let file = rfd::FileDialog::new().set_title(title).add_filter(filter, &["png", "jpg", "jpeg"]).pick_file();
                        let _ = tx.send(file);
                    });
                    self.file_rx = Some(rx);
                }
            }
            Action::RemoveAvatar => core.set_avatar(None),
            Action::AcceptRequest(id, nick) => {
                core.accept_request(id, &nick);
                self.dialog = None;
            }
            Action::RenameFriend(id, nick) => {
                core.rename_friend(id, &nick);
                self.dialog = None;
            }
            Action::RemoveFriend(id) => {
                core.remove_friend(id);
                self.dialog = None;
            }
            Action::CreateGroup(name, members) => {
                if let Some(g) = core.create_group(&name, &members) {
                    core.select(Some(ChatKey::Group(g)));
                    self.tab = Tab::Chats;
                }
                self.dialog = None;
            }
            Action::AddMembers(g, members) => {
                core.add_group_members(g, &members);
                self.dialog = None;
            }
            Action::RenameGroup(g, name) => {
                core.rename_group(g, &name);
                self.dialog = None;
            }
            Action::LeaveGroup(g) => {
                core.leave_group(g);
                self.dialog = None;
            }
            Action::SetName(name) => core.set_name(&name),
            Action::DropFiles(key, paths) => self.offer_paths(core, key, paths),
            Action::PickFiles(key) => {
                if self.pick_rx.is_none() {
                    let (tx, rx) = std::sync::mpsc::channel();
                    let title = tr!("Dateien senden", "Send files");
                    std::thread::spawn(move || {
                        let files = rfd::FileDialog::new().set_title(title).pick_files().unwrap_or_default();
                        let _ = tx.send(files);
                    });
                    self.pick_rx = Some((key, rx));
                }
            }
            Action::PasteImage(key) => match pending_from_clipboard() {
                Some(f) => self.dialog = Some(Dialog::SendFiles { key, files: vec![f] }),
                None => core.toast(tr!("In der Zwischenablage ist kein Bild", "There is no image on the clipboard"), ToastKind::Error),
            },
            Action::SendFiles(key, files) => {
                core.send_files(key, files);
                self.dialog = None;
            }
            Action::AcceptFile(peer, file_id, name) => self.save_dialog(SaveTarget::Accept(peer, file_id), name),
            Action::SaveImage(bytes, name) => self.save_dialog(SaveTarget::Bytes(bytes), name),
            Action::DeclineFile(peer, file_id) => core.decline_file(peer, file_id),
            Action::CancelFile(file_id) => core.cancel_outgoing(file_id),
            Action::Reveal(path) => reveal_in_folder(&path),
            Action::View(v) => {
                if matches!(v, Viewer::Stream(_)) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
                }
                self.viewer = Some(v);
            }
            Action::CloseViewer => {
                if matches!(self.viewer, Some(Viewer::Stream(_))) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                }
                self.viewer = None;
            }
            Action::OpenShareScreen => {
                let s = &core.store.config.settings;
                self.dialog = Some(Dialog::ShareScreen { monitors: crate::screen::monitors(), sel: 0, quality: s.screen_quality, fps: s.screen_fps });
            }
            Action::StartShare(m, q, f) => {
                core.start_screen_share(m, q, f);
                self.dialog = None;
            }
            Action::StopShare => core.stop_screen_share(),
            Action::Watch(p, w) => core.set_watch(p, w),
            Action::FocusStream(s) => self.focused_stream = Some(s),
            Action::SaveSettings(d) => {
                if !d.name.trim().is_empty() && d.name.trim() != core.my_name() {
                    core.set_name(&d.name);
                }
                let s = &mut core.store.config.settings;
                let port = d.port.trim().parse::<u16>().ok().filter(|p| *p >= 1024).unwrap_or(s.port);
                let restart =
                    port != s.port
                        || d.upnp != s.upnp
                        || d.lan != s.lan_discovery
                        || d.relay != s.relay
                        || d.findable != s.findable
                        || d.extra.trim() != s.extra_addr;
                s.port = port;
                s.upnp = d.upnp;
                s.lan_discovery = d.lan;
                s.relay = d.relay;
                s.findable = d.findable;
                s.update_check = d.update_check;
                s.extra_addr = d.extra.trim().to_string();
                s.input_device = d.input;
                s.output_device = d.output;
                s.sounds = d.sounds;
                core.store.save();
                if restart {
                    core.toast(
                        tr!("Netzwerk-Einstellungen werden nach einem Neustart aktiv", "Network settings take effect after a restart"),
                        ToastKind::Info,
                    );
                }
                self.dialog = None;
            }
        }
    }

    fn save_dialog(&mut self, target: SaveTarget, name: String) {
        if self.save_rx.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let title = tr!("Speichern unter", "Save as");
        std::thread::spawn(move || {
            let mut d = rfd::FileDialog::new().set_title(title).set_file_name(&name);
            if let Some(dir) = directories::UserDirs::new().and_then(|u| u.download_dir().map(|p| p.to_path_buf())) {
                d = d.set_directory(dir);
            }
            let _ = tx.send(d.save_file());
        });
        self.save_rx = Some((target, rx));
    }

    /// Collect the results of the file dialogs.
    fn poll_transfer_dialogs(&mut self, core: &mut Core) {
        if let Some((key, rx)) = &self.pick_rx {
            match rx.try_recv() {
                Ok(paths) => {
                    let key = *key;
                    self.pick_rx = None;
                    self.offer_paths(core, key, paths);
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.pick_rx = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some((_, rx)) = &self.save_rx {
            match rx.try_recv() {
                Ok(path) => {
                    let (target, _) = self.save_rx.take().expect("present");
                    if let Some(path) = path {
                        match target {
                            SaveTarget::Accept(peer, file_id) => core.accept_file(peer, file_id, path),
                            SaveTarget::Bytes(bytes) => match std::fs::write(&path, bytes.as_slice()) {
                                Ok(()) => core.toast(tr!("Bild gespeichert", "Image saved"), ToastKind::Success),
                                Err(e) => core.toast(trf!("Speichern fehlgeschlagen: {e}", "Saving failed: {e}"), ToastKind::Error),
                            },
                        }
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.save_rx = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    fn offer_paths(&mut self, core: &mut Core, key: ChatKey, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let (files, errors) = pending_from_paths(paths);
        for e in errors {
            core.toast(e, ToastKind::Error);
        }
        if !files.is_empty() {
            self.dialog = Some(Dialog::SendFiles { key, files });
        }
    }

    fn poll_file_dialog(&mut self, core: &mut Core) {
        let Some(rx) = &self.file_rx else { return };
        match rx.try_recv() {
            Ok(Some(path)) => {
                self.file_rx = None;
                match crate::store::prepare_avatar(&path) {
                    Ok(png) => {
                        core.set_avatar(Some(png));
                        core.toast(tr!("Profilbild aktualisiert", "Profile picture updated"), ToastKind::Success);
                    }
                    Err(e) => core.toast(e, ToastKind::Error),
                }
            }
            Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => self.file_rx = None,
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let core_arc = self.core.clone();
        let mut guard = core_arc.lock();
        guard.window_focused = ctx.input(|i| i.focused);
        // window became active (again): check the clipboard for a friend code
        if guard.window_focused && !self.was_focused && !guard.my_name().is_empty() {
            self.check_clipboard(&guard);
        }
        self.was_focused = guard.window_focused;
        self.poll_file_dialog(&mut guard);
        self.poll_transfer_dialogs(&mut guard);
        // while a file dialog is open, check for the result regularly
        if self.file_rx.is_some() || self.pick_rx.is_some() || self.save_rx.is_some() {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
        let theme_choice = guard.store.config.settings.theme;
        if self.applied_theme != Some(theme_choice) {
            theme::apply(ctx, theme_choice);
            self.applied_theme = Some(theme_choice);
        }
        let pal = theme::palette(theme_choice);
        let mut acts: Vec<Action> = Vec::new();
        {
            let core: &Core = &guard;
            // does the selected chat still exist?
            let selected = core.selected.filter(|k| match k {
                ChatKey::Direct(p) => core.store.config.friend(p).is_some(),
                ChatKey::Group(g) => core.store.config.group(g).is_some(),
            });

            egui::SidePanel::left("sidebar")
                .exact_width(290.0)
                .resizable(false)
                .show_separator_line(false)
                .frame(Frame::NONE.fill(pal.bg_sidebar))
                .show(ctx, |ui| self.sidebar(ui, core, &pal, &mut acts));

            if let Some(ChatKey::Group(g)) = selected {
                if self.show_members {
                    egui::SidePanel::right("members")
                        .exact_width(230.0)
                        .resizable(false)
                        .show_separator_line(false)
                        .frame(Frame::NONE.fill(pal.bg_sidebar).inner_margin(Margin { left: 8, right: 8, top: 12, bottom: 8 }))
                        .show(ctx, |ui| self.members_panel(ui, core, g, &pal, &mut acts));
                }
            }

            egui::CentralPanel::default().frame(Frame::NONE.fill(pal.bg_main)).show(ctx, |ui| match selected {
                Some(key) => self.chat_view(ui, core, key, &pal, &mut acts),
                None => self.welcome(ui, core, &pal, &mut acts),
            });

            if core.my_name().is_empty() {
                self.onboarding(ctx, core, &pal, &mut acts);
            } else {
                self.dialogs(ctx, core, &pal, &mut acts);
            }
            self.incoming_call(ctx, core, &pal, &mut acts);
            self.viewer(ctx, core, &mut acts);
            self.toasts(ctx, core, &pal);
            if core.call.is_some() {
                ctx.request_repaint_after(Duration::from_millis(120));
            }

            // files via drag & drop into the open chat
            let can_drop = selected.is_some() && self.dialog.is_none() && !core.my_name().is_empty();
            if can_drop && ctx.input(|i| !i.raw.hovered_files.is_empty()) {
                let screen = ctx.screen_rect();
                let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, Id::new("drop_hint")));
                painter.rect_filled(screen, 0, Color32::from_black_alpha(150));
                painter.text(
                    screen.center(),
                    Align2::CENTER_CENTER,
                    tr!("Zum Senden loslassen", "Drop to send"),
                    FontId::proportional(26.0),
                    Color32::WHITE,
                );
            }
            let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
            if let (true, Some(key)) = (can_drop && !dropped.is_empty(), selected) {
                acts.push(Action::DropFiles(key, dropped));
            }

            // Ctrl+V with an image on the clipboard (paste a screenshot)
            let v_down = core.window_focused && ctrl_v_down();
            if v_down && !self.paste_down && self.dialog.is_none() && self.viewer.is_none() {
                let text_pasted = ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Paste(_))));
                if let (false, Some(key)) = (text_pasted, selected) {
                    if let Some(f) = pending_from_clipboard() {
                        self.dialog = Some(Dialog::SendFiles { key, files: vec![f] });
                    }
                }
            }
            self.paste_down = v_down;

            // release image textures whose images are no longer in memory
            if ctx.cumulative_pass_nr().is_multiple_of(300) && !self.img_tex.is_empty() {
                let live: std::collections::HashSet<u64> = core
                    .chats
                    .values()
                    .flat_map(|c| c.messages.iter())
                    .filter_map(|m| m.attachment.as_ref().filter(|a| a.data.is_some()).map(|a| a.file_id))
                    .collect();
                self.img_tex.retain(|id, _| live.contains(id));
            }
        }
        for a in acts {
            self.apply(ctx, &mut guard, a);
        }
        if !guard.my_name().is_empty() {
            self.update_ui(ctx, &mut guard, &pal);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.core.lock().shutdown();
        std::thread::sleep(Duration::from_millis(250));
    }
}

// ---------------------------------------------------------------- helpers

/// What was entered in the code field?
enum AddInput {
    Empty,
    /// short code (must be searched first)
    Short(u64),
    /// invitation or long code (contains ID and addresses)
    Long,
}

fn classify(text: &str) -> AddInput {
    let t = text.trim();
    if t.is_empty() {
        AddInput::Empty
    } else if !t.contains("easytalk:") {
        match crate::identity::parse_short_code(t) {
            Some(bits) => AddInput::Short(bits),
            None => AddInput::Long,
        }
    } else {
        AddInput::Long
    }
}

/// Is it worth offering this code from the clipboard?
fn offer_valid(core: &Core, text: &str) -> bool {
    match classify(text) {
        AddInput::Empty => false,
        AddInput::Short(bits) => bits != core.me.code_bits() && !core.store.config.friends.iter().any(|f| f.id.code_bits() == bits),
        AddInput::Long => core.preview_code(text).is_ok(),
    }
}

/// Shows the state of a short code search; starts it if needed.
fn short_code_status(ui: &mut Ui, core: &Core, bits: u64, pal: &Palette, acts: &mut Vec<Action>) -> Option<FriendCode> {
    use crate::core::FindState;
    let err = |ui: &mut Ui, text: String| {
        ui.add(egui::Label::new(RichText::new(text).size(12.0).color(pal.danger)).wrap());
    };
    if bits == core.me.code_bits() {
        err(ui, tr!("Das ist dein eigener Code", "That is your own code").into());
        return None;
    }
    if let Some(f) = core.store.config.friends.iter().find(|f| f.id.code_bits() == bits) {
        let n = f.display_name();
        err(ui, trf!("{n} ist bereits in deiner Freundesliste", "{n} is already in your friend list"));
        return None;
    }
    match &core.find {
        Some(s) if s.code() == bits => match s {
            FindState::Searching { .. } => {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(14.0));
                    ui.label(RichText::new(tr!("Suche … (in deinem Netzwerk und über deine Freunde)", "Searching … (on your network and through your friends)")).size(12.0).color(pal.text_weak));
                });
                ui.ctx().request_repaint_after(Duration::from_millis(100));
                None
            }
            FindState::Found { person, .. } => match core.check_new_friend(person) {
                Ok(()) => {
                    let who = if person.name.is_empty() { person.id.short() } else { person.name.clone() };
                    ui.label(RichText::new(trf!("Gefunden: {who} (ID {})", "Found: {who} (ID {})", person.id.short())).size(12.0).strong().color(pal.available));
                    Some(person.clone())
                }
                Err(e) => {
                    err(ui, e);
                    None
                }
            },
            FindState::NotFound { .. } => {
                err(
                    ui,
                    tr!(
                        "Nicht gefunden. Ohne Server klappt die Suche, wenn die Person EasyTalk gerade offen hat und ihr im selben Netzwerk seid oder einen gemeinsamen Freund habt. Sonst bitte sie um ihre Einladung (die enthält ihre Adresse).",
                        "Not found. Without a server, the search works if the person has EasyTalk open and you are on the same network or share a friend. Otherwise ask them for their invitation (it contains their address)."
                    )
                    .into(),
                );
                if ui.small_button(tr!("Erneut suchen", "Search again")).clicked() {
                    acts.push(Action::StartFind(bits));
                }
                None
            }
            FindState::Ambiguous { .. } => {
                err(
                    ui,
                    tr!(
                        "Zu diesem Code haben sich mehrere Personen gemeldet. Zur Sicherheit bitte die Einladung (langer Code) verwenden.",
                        "Several people answered for this code. For safety, please use the invitation (long code)."
                    )
                    .into(),
                );
                None
            }
        },
        _ => {
            acts.push(Action::StartFind(bits));
            None
        }
    }
}

fn members_line(total: usize, available: usize) -> String {
    trf!("{total} Mitglieder · {available} erreichbar", "{total} members · {available} available")
}

/// Warns if another friend already has this name – protection against impersonators.
fn clash_warning(ui: &mut Ui, core: &Core, id: &PeerId, name: &str, pal: &Palette) {
    if let Some(existing) = core.name_clash(id, name) {
        ui.add_space(4.0);
        Frame::NONE.fill(pal.danger.gamma_multiply(0.15)).corner_radius(6).inner_margin(Margin::same(8)).show(ui, |ui| {
            ui.label(
                RichText::new(trf!(
                    "Achtung: Du hast schon einen Freund namens „{existing}“. Das hier ist eine andere Person (andere ID). Prüfe, ob die Anfrage wirklich echt ist.",
                    "Warning: you already have a friend called “{existing}”. This is a different person (different ID). Make sure this request is genuine."
                ))
                .size(12.0)
                .color(pal.danger),
            );
        });
    }
}

fn row_bg(selected: bool, hovered: bool, pal: &Palette) -> Color32 {
    if selected {
        pal.bg_selected
    } else if hovered {
        pal.bg_hover
    } else {
        pal.bg_sidebar
    }
}

fn list_row(ui: &mut Ui, height: f32, selected: bool, pal: &Palette) -> (Rect, egui::Response) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if selected || resp.hovered() {
        ui.painter().rect_filled(rect, 8, row_bg(selected, resp.hovered(), pal));
    }
    (rect, resp)
}

/// Avatar on the left, name + subtitle to the right (truncated).
#[allow(clippy::too_many_arguments)]
fn paint_row_content(
    ui: &Ui,
    rect: Rect,
    pal: &Palette,
    avatar: impl FnOnce(&egui::Painter, Rect),
    name: &str,
    sub: &str,
    sub_color: Color32,
    right_reserved: f32,
) {
    let av = Rect::from_center_size(egui::pos2(rect.left() + 26.0, rect.center().y), vec2(36.0, 36.0));
    avatar(ui.painter(), av);
    let text_left = rect.left() + 52.0;
    let clip = Rect::from_min_max(egui::pos2(text_left, rect.top()), egui::pos2(rect.right() - right_reserved, rect.bottom()));
    let painter = ui.painter().with_clip_rect(clip);
    painter.text(egui::pos2(text_left, rect.center().y - 8.0), Align2::LEFT_CENTER, name, FontId::proportional(14.5), pal.text);
    painter.text(egui::pos2(text_left, rect.center().y + 10.0), Align2::LEFT_CENTER, sub, FontId::proportional(12.0), sub_color);
}

fn row_icon(ui: &mut Ui, center: egui::Pos2, icon: Icon, color: Color32, pal: &Palette, tip: &str) -> egui::Response {
    let rect = Rect::from_center_size(center, vec2(28.0, 28.0));
    let tip = tip.to_string();
    let hover_bg = if pal.dark { pal.bg_input } else { pal.bg_selected };
    ui.put(rect, move |ui: &mut Ui| icons::button(ui, icon, 28.0, color, hover_bg, &tip))
}

fn tab_button(ui: &mut Ui, label: &str, selected: bool, badge: usize, width: f32, pal: &Palette) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 34.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let bg = if selected {
        pal.bg_selected
    } else if resp.hovered() {
        pal.bg_hover
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, 8, bg);
    let col = if selected { pal.text } else { pal.text_weak };
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, label, FontId::proportional(14.5), col);
    if badge > 0 {
        widgets::paint_badge(ui.painter(), egui::pos2(rect.right() - 16.0, rect.center().y), badge, pal);
    }
    resp
}

fn wide_action(ui: &mut Ui, icon: Icon, label: &str, pal: &Palette) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let bg = if resp.hovered() { pal.accent_hover } else { pal.accent };
    ui.painter().rect_filled(rect, 8, bg);
    let ir = Rect::from_center_size(egui::pos2(rect.left() + 22.0, rect.center().y), vec2(18.0, 18.0));
    icons::paint(ui.painter(), ir, icon, pal.on_accent);
    ui.painter().text(egui::pos2(rect.left() + 40.0, rect.center().y), Align2::LEFT_CENTER, label, FontId::proportional(14.5), pal.on_accent);
    ui.add_space(4.0);
    resp
}

fn dialog_title(ui: &mut Ui, text: &str, pal: &Palette) {
    ui.label(RichText::new(text).size(19.0).strong().color(pal.text));
    ui.add_space(6.0);
}

fn field_label(ui: &mut Ui, text: &str, pal: &Palette) {
    ui.label(RichText::new(text.to_uppercase()).size(11.0).strong().color(pal.text_faint));
}

fn dialog_buttons(ui: &mut Ui, pal: &Palette, ok_label: &str, ok_enabled: bool, acts: &mut Vec<Action>, make: impl FnOnce() -> Action, enter: bool) {
    ui.add_space(16.0);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        let ok = ui.add_enabled_ui(ok_enabled, |ui| widgets::primary_button(ui, ok_label, pal)).inner;
        if (ok.clicked() || enter) && ok_enabled {
            acts.push(make());
        } else if widgets::secondary_button(ui, tr!("Abbrechen", "Cancel"), pal).clicked() {
            acts.push(Action::CloseDialog);
        }
    });
}

fn danger_buttons(ui: &mut Ui, pal: &Palette, label: &str, acts: &mut Vec<Action>, action: Action) {
    ui.add_space(16.0);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if widgets::danger_button(ui, label, pal).clicked() {
            acts.push(action);
        } else if widgets::secondary_button(ui, tr!("Abbrechen", "Cancel"), pal).clicked() {
            acts.push(Action::CloseDialog);
        }
    });
}

fn friend_picker(ui: &mut Ui, core: &Core, selected: &mut BTreeSet<PeerId>, exclude: &[PeerId], pal: &Palette) {
    let mut friends: Vec<_> = core
        .store
        .config
        .friends
        .iter()
        .filter(|f| f.state == FriendState::Accepted && !exclude.contains(&f.id))
        .collect();
    friends.sort_by_key(|f| f.display_name().to_lowercase());
    if friends.is_empty() {
        ui.label(RichText::new(tr!("Keine (weiteren) Freunde verfügbar.", "No (more) friends available.")).color(pal.text_faint));
        return;
    }
    Frame::NONE.fill(pal.bg_input).corner_radius(8).inner_margin(Margin::same(6)).show(ui, |ui| {
        ScrollArea::vertical().max_height(220.0).auto_shrink([false, true]).show(ui, |ui| {
            for f in friends {
                let mut on = selected.contains(&f.id);
                let status = if core.is_available(&f.id) { format!("  · {}", available_label().to_lowercase()) } else { String::new() };
                if ui
                    .checkbox(&mut on, RichText::new(format!("{}{}", f.display_name(), status)).color(pal.text))
                    .changed()
                {
                    if on {
                        selected.insert(f.id);
                    } else {
                        selected.remove(&f.id);
                    }
                }
            }
        });
    });
}

fn language_picker(ui: &mut Ui, acts: &mut Vec<Action>) {
    let cur = i18n::current();
    egui::ComboBox::from_id_salt("language").width(140.0).selected_text(cur.label()).show_ui(ui, |ui| {
        for l in [Lang::De, Lang::En] {
            if ui.selectable_label(cur == l, l.label()).clicked() && cur != l {
                acts.push(Action::SetLanguage(l));
            }
        }
    });
}

fn settings_tab(ui: &mut Ui, label: &str, selected: bool, pal: &Palette) -> bool {
    let font = FontId::proportional(14.0);
    let w = ui.fonts(|f| f.layout_no_wrap(label.to_string(), font.clone(), pal.text).size().x) + 24.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 32.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let col = if selected || resp.hovered() { pal.text } else { pal.text_weak };
    ui.painter().text(rect.center() - vec2(0.0, 2.0), Align2::CENTER_CENTER, label, font, col);
    if selected {
        let line = Rect::from_min_max(egui::pos2(rect.left() + 6.0, rect.bottom() - 3.0), egui::pos2(rect.right() - 6.0, rect.bottom()));
        ui.painter().rect_filled(line, 2, pal.accent);
    }
    resp.clicked()
}

fn settings_dialog(
    ui: &mut Ui,
    core: &Core,
    d: &mut SettingsDraft,
    devices: &(Vec<String>, Vec<String>),
    pal: &Palette,
    acts: &mut Vec<Action>,
    my_tex: TextureId,
) {
    ui.set_width(460.0);
    dialog_title(ui, tr!("Einstellungen", "Settings"), pal);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        if settings_tab(ui, tr!("Allgemein", "General"), d.tab == SettingsTab::General, pal) {
            d.tab = SettingsTab::General;
        }
        if settings_tab(ui, tr!("Erweiterte Einstellungen", "Advanced settings"), d.tab == SettingsTab::Advanced, pal) {
            d.tab = SettingsTab::Advanced;
        }
    });
    ui.separator();
    // fit small windows so the buttons stay visible
    let max_h = (ui.ctx().screen_rect().height() - 230.0).clamp(160.0, 500.0);
    ScrollArea::vertical().max_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
        ui.set_width(440.0);
        match d.tab {
            SettingsTab::General => general_settings(ui, core, d, devices, pal, acts, my_tex),
            SettingsTab::Advanced => advanced_settings(ui, core, d, pal),
        }
    });
    ui.add_space(12.0);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if widgets::primary_button(ui, tr!("Speichern", "Save"), pal).clicked() {
            acts.push(Action::SaveSettings(Box::new(d.clone())));
        }
        if widgets::secondary_button(ui, tr!("Abbrechen", "Cancel"), pal).clicked() {
            acts.push(Action::CloseDialog);
        }
    });
}

fn general_settings(
    ui: &mut Ui,
    core: &Core,
    d: &mut SettingsDraft,
    devices: &(Vec<String>, Vec<String>),
    pal: &Palette,
    acts: &mut Vec<Action>,
    my_tex: TextureId,
) {
    widgets::section_label(ui, tr!("Profil", "Profile"), pal);
    ui.horizontal(|ui| {
        widgets::avatar(ui, my_tex, 48.0, Presence::Available, false, pal.bg_card, pal);
        if widgets::secondary_button(ui, tr!("Profilbild wählen …", "Choose picture …"), pal).clicked() {
            acts.push(Action::PickAvatar);
        }
        if core.store.avatar.is_some() && widgets::secondary_button(ui, tr!("Profilbild entfernen", "Remove picture"), pal).clicked() {
            acts.push(Action::RemoveAvatar);
        }
    });
    ui.label(
        RichText::new(tr!("Dein Profilbild sehen Freunde, solange du erreichbar bist.", "Friends see your profile picture while you are available."))
            .size(11.5)
            .color(pal.text_faint),
    );
    ui.add_space(6.0);
    field_label(ui, "Name", pal);
    ui.add(TextEdit::singleline(&mut d.name).desired_width(f32::INFINITY).char_limit(crate::util::MAX_NAME_LEN));

    ui.add_space(8.0);
    widgets::section_label(ui, tr!("Dein Code", "Your code"), pal);
    ui.horizontal(|ui| {
        ui.label(RichText::new(core.me.short_code()).monospace().size(22.0).strong().color(pal.text));
        ui.add_space(8.0);
        if widgets::secondary_button(ui, tr!("Kopieren", "Copy"), pal).clicked() {
            acts.push(Action::CopyShortCode);
        }
        if widgets::secondary_button(ui, tr!("Einladung kopieren", "Copy invitation"), pal).clicked() {
            acts.push(Action::CopyCode);
        }
    });
    ui.label(
        RichText::new(tr!(
            "Sag deinen Freunden diesen Code. Die Einladung enthält zusätzlich deine Adresse – damit klappt es auch, wenn ihr noch keinen gemeinsamen Freund habt.",
            "Tell your friends this code. The invitation also contains your address – that works even if you don't share a friend yet."
        ))
        .size(11.5)
        .color(pal.text_faint),
    );

    ui.add_space(8.0);
    widgets::section_label(ui, tr!("Darstellung", "Appearance"), pal);
    ui.horizontal(|ui| {
        ui.add_sized([96.0, 20.0], egui::Label::new(tr!("Design", "Theme")));
        let cur = core.store.config.settings.theme;
        for (t, label) in [(ThemeChoice::Dark, tr!("Dunkel", "Dark")), (ThemeChoice::Light, tr!("Hell", "Light"))] {
            if ui.selectable_label(cur == t, label).clicked() && cur != t {
                acts.push(Action::SetTheme(t));
            }
        }
    });
    ui.horizontal(|ui| {
        ui.add_sized([96.0, 20.0], egui::Label::new(tr!("Sprache", "Language")));
        language_picker(ui, acts);
    });

    ui.add_space(8.0);
    widgets::section_label(ui, tr!("Töne & Audio", "Sounds & audio"), pal);
    ui.checkbox(&mut d.sounds, tr!("Ton bei neuen Nachrichten und Anfragen", "Sound for new messages and requests"));
    device_combo(ui, tr!("Mikrofon", "Microphone"), &mut d.input, &devices.0);
    device_combo(ui, tr!("Lautsprecher", "Speaker"), &mut d.output, &devices.1);
    ui.label(RichText::new(tr!("Tipp: Mit Kopfhörern gibt es kein Echo.", "Tip: use headphones to avoid echo.")).size(11.5).color(pal.text_faint));
}

fn advanced_settings(ui: &mut Ui, core: &Core, d: &mut SettingsDraft, pal: &Palette) {
    let note = |ui: &mut Ui, text: &str| {
        ui.label(RichText::new(text).size(11.5).color(pal.text_faint));
    };
    widgets::section_label(ui, tr!("Verbindung", "Connection"), pal);
    ui.checkbox(&mut d.upnp, tr!("Port automatisch am Router öffnen (UPnP)", "Open port on the router automatically (UPnP)"));
    ui.checkbox(&mut d.lan, tr!("Freunde im lokalen Netzwerk automatisch finden", "Find friends on the local network automatically"));
    ui.checkbox(&mut d.findable, tr!("Über meinen Code auffindbar sein", "Can be found by my code"));
    ui.checkbox(&mut d.update_check, tr!("Beim Start nach Updates suchen (GitHub)", "Check for updates at startup (GitHub)"));
    ui.checkbox(&mut d.relay, tr!("Freunden helfen, sich über mich zu verbinden", "Help friends connect through me"));
    note(
        ui,
        tr!(
            "Erreichen sich zwei deiner Freunde nicht direkt, leitet EasyTalk ihre Verbindung über dich weiter.",
            "If two of your friends can't reach each other directly, EasyTalk relays their connection through you."
        ),
    );
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.label(tr!("Port (TCP):", "Port (TCP):"));
        ui.add(TextEdit::singleline(&mut d.port).desired_width(70.0));
        ui.label(RichText::new(trf!("aktiv: {}", "active: {}", core.port)).size(11.5).color(pal.text_faint));
    });
    field_label(ui, tr!("Feste Adresse (optional, z. B. DynDNS-Name)", "Fixed address (optional, e.g. DynDNS name)"), pal);
    ui.add(TextEdit::singleline(&mut d.extra).hint_text("meinname.dyndns.org:47800").desired_width(f32::INFINITY));
    note(ui, tr!("Änderungen in diesem Bereich werden nach einem Neustart aktiv.", "Changes in this section take effect after a restart."));

    ui.add_space(8.0);
    widgets::section_label(ui, tr!("Status", "Status"), pal);
    for s in &core.net_status {
        ui.label(RichText::new(s).size(11.5).color(pal.text_weak));
    }
    if !core.own_addrs.is_empty() {
        note(ui, &trf!("Erreichbar unter: {}", "Reachable at: {}", core.own_addrs.join(", ")));
    }
    let relayed = core.live.keys().filter(|p| core.relayed_via(p).is_some()).count();
    if relayed > 0 {
        note(ui, &trf!("{relayed} Verbindung(en) laufen über gemeinsame Freunde.", "{relayed} connection(s) run through mutual friends."));
    }

    ui.add_space(8.0);
    widgets::section_label(ui, tr!("Konto", "Account"), pal);
    ui.label(RichText::new(trf!("Deine ID: {}", "Your ID: {}", core.me.to_b58())).monospace().size(11.0).color(pal.text_weak));
    field_label(ui, tr!("Langer Freundescode (mit Adressen)", "Long friend code (with addresses)"), pal);
    let long = core.friend_code();
    Frame::NONE.fill(pal.bg_input).corner_radius(8).inner_margin(Margin::same(8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.add(egui::Label::new(RichText::new(&long).monospace().size(10.5).color(pal.text_weak)).wrap());
    });
    note(
        ui,
        tr!(
            "Dieses Konto gehört zu diesem PC – eine kopierte Kontodatei funktioniert auf anderen Geräten nicht.",
            "This account belongs to this PC – a copied account file does not work on other devices."
        ),
    );
}

fn device_combo(ui: &mut Ui, label: &str, value: &mut Option<String>, options: &[String]) {
    ui.horizontal(|ui| {
        ui.add_sized([96.0, 20.0], egui::Label::new(label));
        let standard = tr!("Standard", "Default");
        let shown = value.clone().unwrap_or_else(|| standard.into());
        egui::ComboBox::from_id_salt(label).width(320.0).selected_text(shown).show_ui(ui, |ui| {
            ui.selectable_value(value, None, standard);
            for o in options {
                ui.selectable_value(value, Some(o.clone()), o);
            }
        });
    });
}

/// Sets the focus only if no other field is focused
/// (otherwise Enter could never remove the focus).
fn focus_once(ui: &Ui, r: &egui::Response) {
    if ui.memory(|m| m.focused().is_none()) {
        r.request_focus();
    }
}

/// Was Enter pressed in this single-line field?
fn submitted(ui: &Ui, r: &egui::Response) -> bool {
    (r.lost_focus() || r.has_focus()) && ui.input(|i| i.key_pressed(Key::Enter))
}
