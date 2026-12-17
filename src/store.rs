//! Lokale Speicherung: Profil, Freunde, Gruppen, Einstellungen.
//! Nachrichtenverläufe werden bewusst NICHT gespeichert.

use crate::identity::PeerId;
use crate::proto::{GroupId, GroupInfo};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ThemeChoice {
    #[default]
    Dark,
    Light,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum FriendState {
    /// Gegenseitig befreundet.
    Accepted,
    /// Wir haben eine Anfrage gesendet, die noch nicht angenommen wurde.
    Outgoing,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Friend {
    pub id: PeerId,
    /// Selbst vergebener Name (leer = Name der Person verwenden).
    #[serde(default)]
    pub nickname: String,
    /// Der Name, den die Person selbst gewählt hat.
    pub their_name: String,
    #[serde(default)]
    pub addrs: Vec<String>,
    pub state: FriendState,
}

impl Friend {
    pub fn display_name(&self) -> &str {
        if self.nickname.trim().is_empty() {
            &self.their_name
        } else {
            &self.nickname
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Settings {
    #[serde(default)]
    pub theme: ThemeChoice,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "yes")]
    pub upnp: bool,
    #[serde(default = "yes")]
    pub lan_discovery: bool,
    /// Optionale feste Adresse (z. B. DynDNS-Name oder öffentliche IP mit Port-Weiterleitung).
    #[serde(default)]
    pub extra_addr: String,
    #[serde(default)]
    pub input_device: Option<String>,
    #[serde(default)]
    pub output_device: Option<String>,
    #[serde(default = "yes")]
    pub sounds: bool,
    /// Sprache der Oberfläche (None = Systemsprache).
    #[serde(default)]
    pub language: Option<crate::i18n::Lang>,
    /// Verbindungen zwischen eigenen Freunden weiterleiten, wenn diese sich nicht
    /// direkt erreichen (Ende-zu-Ende-verschlüsselt, wir sehen keine Inhalte).
    #[serde(default = "yes")]
    pub relay: bool,
    /// Freunde dürfen mich über meinen kurzen Code finden.
    #[serde(default = "yes")]
    pub findable: bool,
    /// Zuletzt gewählte Einstellungen der Bildschirmübertragung.
    #[serde(default)]
    pub screen_quality: crate::screen::Quality,
    #[serde(default = "default_fps")]
    pub screen_fps: u8,
    /// Beim Start auf GitHub nach einer neuen Version suchen.
    #[serde(default = "yes")]
    pub update_check: bool,
}

fn default_port() -> u16 {
    crate::net::DEFAULT_PORT
}
fn default_fps() -> u8 {
    30
}
fn yes() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::Dark,
            port: default_port(),
            upnp: true,
            lan_discovery: true,
            extra_addr: String::new(),
            input_device: None,
            output_device: None,
            sounds: true,
            language: None,
            relay: true,
            findable: true,
            screen_quality: crate::screen::Quality::Medium,
            screen_fps: 30,
            update_check: true,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Config {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub friends: Vec<Friend>,
    #[serde(default)]
    pub groups: Vec<GroupInfo>,
    /// Verlassene Gruppen (ID -> Version beim Verlassen), damit sie nicht durch
    /// alte Synchronisationen wieder auftauchen.
    #[serde(default)]
    pub left_groups: HashMap<String, u64>,
    #[serde(default)]
    pub settings: Settings,
}

impl Config {
    pub fn friend(&self, id: &PeerId) -> Option<&Friend> {
        self.friends.iter().find(|f| &f.id == id)
    }
    pub fn friend_mut(&mut self, id: &PeerId) -> Option<&mut Friend> {
        self.friends.iter_mut().find(|f| &f.id == id)
    }
    pub fn group(&self, id: &GroupId) -> Option<&GroupInfo> {
        self.groups.iter().find(|g| &g.id == id)
    }
    pub fn group_mut(&mut self, id: &GroupId) -> Option<&mut GroupInfo> {
        self.groups.iter_mut().find(|g| &g.id == id)
    }
}

pub struct Store {
    pub dir: PathBuf,
    pub config: Config,
    pub avatar: Option<Vec<u8>>,
}

impl Store {
    pub fn load(dir: &Path) -> Self {
        let config = std::fs::read_to_string(dir.join("config.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let avatar = std::fs::read(dir.join("avatar.png")).ok();
        Self { dir: dir.to_path_buf(), config, avatar }
    }

    pub fn save(&self) {
        let _ = crate::account::ensure_dir(&self.dir);
        let tmp = self.dir.join("config.json.tmp");
        if let Ok(json) = serde_json::to_string_pretty(&self.config) {
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, self.dir.join("config.json"));
            }
        }
    }

    pub fn set_avatar(&mut self, png: Option<Vec<u8>>) {
        let path = self.dir.join("avatar.png");
        match &png {
            Some(bytes) => {
                let _ = crate::account::ensure_dir(&self.dir);
                let _ = std::fs::write(path, bytes);
            }
            None => {
                let _ = std::fs::remove_file(path);
            }
        }
        self.avatar = png;
    }
}

/// Lädt ein Bild, schneidet es quadratisch zu und skaliert es auf 128x128 (PNG).
pub fn prepare_avatar(path: &Path) -> Result<Vec<u8>, String> {
    let img = image::open(path).map_err(|e| crate::trf!("Bild konnte nicht geladen werden: {e}", "Could not load image: {e}"))?;
    let (w, h) = (img.width(), img.height());
    let side = w.min(h);
    let cropped = img.crop_imm((w - side) / 2, (h - side) / 2, side, side);
    for size in [128u32, 96, 64] {
        let small = cropped.resize_exact(size, size, image::imageops::FilterType::Lanczos3).to_rgba8();
        let mut out = std::io::Cursor::new(Vec::new());
        small
            .write_to(&mut out, image::ImageFormat::Png)
            .map_err(|e| e.to_string())?;
        let bytes = out.into_inner();
        if bytes.len() <= 60_000 {
            return Ok(bytes);
        }
    }
    Err(crate::tr!("Bild ist zu groß", "Image is too large").into())
}

