//! Local storage: profile, friends, groups, settings.
//! Message history is deliberately NOT stored.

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
    /// Mutual friends.
    Accepted,
    /// We sent a request that has not been accepted yet.
    Outgoing,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Friend {
    pub id: PeerId,
    /// Name given by us (empty = use the person's own name).
    #[serde(default)]
    pub nickname: String,
    /// The name the person chose themselves.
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
    /// Optional fixed address (e.g. dynamic DNS name or public IP with port forwarding).
    #[serde(default)]
    pub extra_addr: String,
    #[serde(default)]
    pub input_device: Option<String>,
    #[serde(default)]
    pub output_device: Option<String>,
    #[serde(default = "yes")]
    pub sounds: bool,
    /// UI language (None = system language).
    #[serde(default)]
    pub language: Option<crate::i18n::Lang>,
    /// Relay connections between our own friends if they can't reach each other
    /// directly (end-to-end encrypted, we see no content).
    #[serde(default = "yes")]
    pub relay: bool,
    /// Friends may find me by my short code.
    #[serde(default = "yes")]
    pub findable: bool,
    /// Last chosen screen sharing settings.
    #[serde(default)]
    pub screen_quality: crate::screen::Quality,
    #[serde(default = "default_fps")]
    pub screen_fps: u8,
    /// Check GitHub for a new version at startup.
    #[serde(default = "yes")]
    pub update_check: bool,
    /// Start EasyTalk when the user logs in.
    #[serde(default = "yes")]
    pub autostart: bool,
    /// Closing the window keeps EasyTalk running in the background (tray).
    #[serde(default = "yes")]
    pub background: bool,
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
            autostart: true,
            background: true,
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
    /// Left groups (ID -> version when leaving), so they don't reappear
    /// through old synchronizations.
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
        let path = dir.join("config.json");
        let config = match std::fs::read_to_string(&path) {
            // a byte order mark (e.g. after editing with Notepad) is not an error
            Ok(s) => match serde_json::from_str(s.trim_start_matches('\u{feff}')) {
                Ok(c) => c,
                Err(_) => {
                    // keep the unreadable file instead of overwriting friends and groups later
                    let _ = std::fs::copy(&path, dir.join("config.broken.json"));
                    Config::default()
                }
            },
            Err(_) => Config::default(),
        };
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

/// Loads an image, crops it square and scales it to 128x128 (PNG).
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


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_with_bom_loads_and_broken_config_is_kept() {
        let dir = std::env::temp_dir().join(format!("easytalk-store-{}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = Config { name: "Anna".into(), ..Default::default() };
        let json = serde_json::to_string(&cfg).unwrap();
        std::fs::write(dir.join("config.json"), format!("\u{feff}{json}")).unwrap();
        assert_eq!(Store::load(&dir).config.name, "Anna", "a byte order mark must not reset the settings");

        std::fs::write(dir.join("config.json"), "{ broken").unwrap();
        assert_eq!(Store::load(&dir).config.name, "");
        assert!(dir.join("config.broken.json").exists(), "the unreadable file is kept");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
