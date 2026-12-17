//! Nachrichten, die zwischen zwei Peers über den verschlüsselten Kanal laufen.

use crate::identity::PeerId;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

pub const PROTOCOL_VERSION: u32 = 3;
pub const MAX_TEXT_LEN: usize = 4000;
/// Nutzdaten pro Dateistück (passt in einen Noise-Frame).
pub const FILE_CHUNK: usize = 48 * 1024;
/// Größte Datei, die angeboten/angenommen wird.
pub const MAX_FILE_SIZE: u64 = 8 * 1024 * 1024 * 1024;
/// Bilder bis zu dieser Größe werden automatisch geladen und im Chat angezeigt.
pub const IMAGE_AUTO_MAX: u64 = 12 * 1024 * 1024;
/// Größtes Bild der Bildschirmübertragung (JPEG).
pub const MAX_SCREEN_FRAME: usize = 3 * 1024 * 1024;

/// ID einer Gruppe (zufällig erzeugt).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GroupId(pub [u8; 16]);

impl GroupId {
    pub fn random() -> Self {
        Self(rand::random())
    }
    pub fn to_hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }
    pub fn from_hex(s: &str) -> Option<Self> {
        if s.len() != 32 {
            return None;
        }
        let mut out = [0u8; 16];
        for (i, o) in out.iter_mut().enumerate() {
            *o = u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()?;
        }
        Some(Self(out))
    }
}

impl fmt::Debug for GroupId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GroupId({})", &self.to_hex()[..8])
    }
}

impl Serialize for GroupId {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if s.is_human_readable() {
            s.serialize_str(&self.to_hex())
        } else {
            self.0.serialize(s)
        }
    }
}

impl<'de> Deserialize<'de> for GroupId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        if d.is_human_readable() {
            let s = String::deserialize(d)?;
            GroupId::from_hex(&s).ok_or_else(|| serde::de::Error::custom("ungültige GroupId"))
        } else {
            Ok(GroupId(<[u8; 16]>::deserialize(d)?))
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct MemberInfo {
    pub id: PeerId,
    /// Der von der Person selbst gewählte Name.
    pub name: String,
    /// Zuletzt bekannte Adressen (damit sich Mitglieder, die keine Freunde sind, finden).
    pub addrs: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct GroupInfo {
    pub id: GroupId,
    pub name: String,
    pub members: Vec<MemberInfo>,
    /// Zeitstempel (ms) der letzten Änderung – die neuere Version gewinnt.
    pub version: u64,
}

impl GroupInfo {
    pub fn has_member(&self, id: &PeerId) -> bool {
        self.members.iter().any(|m| &m.id == id)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub enum Wire {
    /// Erste Nachricht nach dem Handshake.
    Hello {
        version: u32,
        name: String,
        avatar: Option<Vec<u8>>,
        port: u16,
        addrs: Vec<String>,
        /// Unter welcher Adresse wir die Gegenseite sehen (z. B. öffentliche IP:Port
        /// hinter einem Router) – so lernt jeder seine eigene öffentliche Adresse.
        seen: Option<String>,
    },
    Ping,
    Pong,
    /// Name oder Profilbild hat sich geändert.
    Profile { name: String, avatar: Option<Vec<u8>> },

    FriendRequest { name: String },
    FriendAccept,
    FriendRemove,

    Chat { msg_id: u64, text: String },
    ChatAck { msg_id: u64 },

    GroupSync { group: GroupInfo },
    GroupChat { group_id: GroupId, msg_id: u64, text: String },

    CallInvite { call_id: u64, group_id: Option<GroupId>, participants: Vec<PeerId> },
    CallJoin { call_id: u64, group_id: Option<GroupId> },
    CallDecline { call_id: u64 },
    CallLeave { call_id: u64 },
    /// 20 ms Audio (16 kHz mono, G.711 µ-law).
    Audio { call_id: u64, seq: u32, data: Vec<u8> },

    // ---- Verbindung über einen gemeinsamen Freund (wird vom Netzwerk behandelt)
    /// Bitte an einen Freund: verbinde mich mit `target`.
    RelayConnect { circuit: u64, target: PeerId },
    /// Vom Vermittler an das Ziel: `from` möchte sich über mich verbinden.
    RelayIncoming { circuit: u64, from: PeerId },
    /// Weitergeleitete Bytes. Darin läuft eine eigene Noise-Sitzung zwischen den
    /// beiden Endpunkten – der Vermittler sieht nur verschlüsselte Daten.
    RelayData { circuit: u64, data: Vec<u8> },
    RelayClose { circuit: u64 },
    /// Über eine weitergeleitete Verbindung: jetzt gleichzeitig direkt verbinden
    /// (TCP-Hole-Punching), mit diesen aktuellen Adressen.
    Punch { addrs: Vec<String>, reply: bool },

    // ---- Suche nach einem kurzen Code (ohne Server, über Freunde weitergereicht)
    /// "Wer hat diesen Code?" – wird bis zu `ttl` Mal weitergegeben.
    Find { query: u64, code: u64, ttl: u8 },
    /// Antwort der gesuchten Person selbst; läuft den Weg der Anfrage zurück.
    Found { query: u64, id: PeerId, name: String, addrs: Vec<String> },

    // ---- Dateien und Bilder (nur an erreichbare Freunde/Gruppenmitglieder)
    /// Angebot; die Daten fließen erst nach `FileAccept`.
    FileOffer { file_id: u64, group_id: Option<GroupId>, name: String, size: u64, image: bool },
    FileAccept { file_id: u64 },
    /// Ablehnen (Empfänger) bzw. Abbrechen (beide Seiten).
    FileCancel { file_id: u64 },
    /// Teil einer Datei – lückenlos in Reihenfolge.
    FileChunk { file_id: u64, offset: u64, data: Vec<u8> },
    /// Alles gesendet; SHA-256 über den ganzen Inhalt zur Prüfung.
    FileDone { file_id: u64, sha256: [u8; 32] },

    // ---- Bildschirmübertragung (innerhalb eines Anrufs)
    ScreenStart { call_id: u64, width: u32, height: u32, fps: u8 },
    ScreenStop { call_id: u64 },
    /// Zuschauen an/aus – Bilder gehen nur an Zuschauer.
    ScreenWatch { call_id: u64, watch: bool },
    /// Ein Bild (JPEG).
    ScreenFrame { call_id: u64, seq: u32, jpeg: Vec<u8> },
}
