//! Messages exchanged between two peers over the encrypted channel.

use crate::identity::PeerId;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

pub const PROTOCOL_VERSION: u32 = 3;
pub const MAX_TEXT_LEN: usize = 4000;
/// Payload per file chunk (fits into one Noise frame).
pub const FILE_CHUNK: usize = 48 * 1024;
/// Largest file that is offered/accepted.
pub const MAX_FILE_SIZE: u64 = 8 * 1024 * 1024 * 1024;
/// Images up to this size are loaded automatically and shown in the chat.
pub const IMAGE_AUTO_MAX: u64 = 12 * 1024 * 1024;
/// Largest screen sharing frame (JPEG).
pub const MAX_SCREEN_FRAME: usize = 3 * 1024 * 1024;

/// ID of a group (randomly generated).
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
            GroupId::from_hex(&s).ok_or_else(|| serde::de::Error::custom("invalid GroupId"))
        } else {
            Ok(GroupId(<[u8; 16]>::deserialize(d)?))
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct MemberInfo {
    pub id: PeerId,
    /// The name the person chose themselves.
    pub name: String,
    /// Last known addresses (so that members who aren't friends can find each other).
    pub addrs: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct GroupInfo {
    pub id: GroupId,
    pub name: String,
    pub members: Vec<MemberInfo>,
    /// Timestamp (ms) of the last change – the newer version wins.
    pub version: u64,
}

impl GroupInfo {
    pub fn has_member(&self, id: &PeerId) -> bool {
        self.members.iter().any(|m| &m.id == id)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub enum Wire {
    /// First message after the handshake.
    Hello {
        version: u32,
        name: String,
        avatar: Option<Vec<u8>>,
        port: u16,
        addrs: Vec<String>,
        /// The address under which we see the other side (e.g. public IP:port
        /// behind a router) – this way everyone learns their own public address.
        seen: Option<String>,
    },
    Ping,
    Pong,
    /// Name or profile picture changed.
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
    /// 20 ms of audio (16 kHz mono, G.711 µ-law).
    Audio { call_id: u64, seq: u32, data: Vec<u8> },

    // ---- connection through a mutual friend (handled by the network layer)
    /// Request to a friend: connect me with `target`.
    RelayConnect { circuit: u64, target: PeerId },
    /// From the relay to the target: `from` wants to connect through me.
    RelayIncoming { circuit: u64, from: PeerId },
    /// Relayed bytes. A separate Noise session runs inside them between the
    /// two endpoints – the relay only sees encrypted data.
    RelayData { circuit: u64, data: Vec<u8> },
    RelayClose { circuit: u64 },
    /// Over a relayed connection: now connect directly at the same time
    /// (TCP hole punching), using these current addresses.
    Punch { addrs: Vec<String>, reply: bool },

    // ---- search for a short code (no server, passed on through friends)
    /// "Who has this code?" – passed on up to `ttl` times.
    Find { query: u64, code: u64, ttl: u8 },
    /// Answer from the searched person themselves; travels back along the request's path.
    Found { query: u64, id: PeerId, name: String, addrs: Vec<String> },

    // ---- files and images (only to available friends/group members)
    /// Offer; the data only flows after `FileAccept`.
    FileOffer { file_id: u64, group_id: Option<GroupId>, name: String, size: u64, image: bool },
    FileAccept { file_id: u64 },
    /// Decline (recipient) or cancel (either side).
    FileCancel { file_id: u64 },
    /// Part of a file – contiguous and in order.
    FileChunk { file_id: u64, offset: u64, data: Vec<u8> },
    /// Everything sent; SHA-256 over the whole content for verification.
    FileDone { file_id: u64, sha256: [u8; 32] },

    // ---- screen sharing (within a call)
    ScreenStart { call_id: u64, width: u32, height: u32, fps: u8 },
    ScreenStop { call_id: u64 },
    /// Watching on/off – frames only go to viewers.
    ScreenWatch { call_id: u64, watch: bool },
    /// One frame (JPEG).
    ScreenFrame { call_id: u64, seq: u32, jpeg: Vec<u8> },
}
