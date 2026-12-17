//! In die .exe eingebettete Assets (erzeugt mit `cargo run --example gen_assets`).

pub const ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");
pub const AVATAR_DEFAULT: &[u8] = include_bytes!("../assets/avatar_default.png");
pub const AVATAR_OFFLINE: &[u8] = include_bytes!("../assets/avatar_offline.png");
