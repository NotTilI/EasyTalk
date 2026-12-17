//! Anwendungslogik: Freunde, Anfragen, Gruppen, Chats und Anrufe.
//!
//! `Core` wird zwischen UI-Thread und Event-Thread geteilt (`Arc<Mutex<Core>>`).
//! Netzwerk-Ereignisse werden hier verarbeitet – auch wenn das Fenster minimiert ist.

use crate::audio::{AudioCmd, AudioShared, Tone};
use crate::identity::{FriendCode, PeerId};
use crate::net::{FileDest, FileSource, NetCmd, NetEvent};
use crate::proto::{GroupId, GroupInfo, MemberInfo, Wire, IMAGE_AUTO_MAX, MAX_FILE_SIZE};
use crate::screen::{Monitor, Quality, ScreenShared};
use crate::store::{Friend, FriendState, Store};
use crate::util::{clean_file_name, clean_name, clean_text, clock_time, is_image_name, merge_addrs, now_ms};
use crate::{tr, trf};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

const ACK_TIMEOUT: Duration = Duration::from_secs(10);
const RING_TIMEOUT: Duration = Duration::from_secs(45);
const TOAST_TIME: Duration = Duration::from_secs(5);
const FIND_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_GROUP_MEMBERS: usize = 32;
const MAX_MESSAGES_PER_CHAT: usize = 2000;
/// Offene Freundschaftsanfragen (Schutz vor Überflutung mit Wegwerf-Identitäten).
const MAX_REQUESTS: usize = 50;
/// Unbeantwortete Dateiangebote pro Absender.
const MAX_PENDING_OFFERS: usize = 20;
/// Höchstens so viel Speicher für Bilder im Chat; ältere werden freigegeben.
const IMAGE_MEMORY: usize = 256 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ChatKey {
    Direct(PeerId),
    Group(GroupId),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MsgStatus {
    Sending,
    Delivered,
    Failed,
    Received,
    System,
}

#[derive(Clone, Debug)]
pub struct ChatMessage {
    pub from: Option<PeerId>,
    pub text: String,
    pub time: String,
    pub status: MsgStatus,
    pub msg_id: u64,
    pub attachment: Option<Attachment>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FileState {
    /// Eingehend: wartet auf deine Entscheidung.
    Offered,
    /// Ausgehend: wartet auf Annahme.
    Waiting,
    Transferring,
    Done,
    Failed,
    Declined,
    Cancelled,
}

/// Datei oder Bild in einer Nachricht. Bilddaten liegen nur im Speicher.
#[derive(Clone, Debug)]
pub struct Attachment {
    pub file_id: u64,
    pub name: String,
    pub size: u64,
    pub image: bool,
    pub state: FileState,
    pub bytes: u64,
    pub error: Option<String>,
    pub data: Option<Arc<Vec<u8>>>,
    /// Eingehend: hier gespeichert.
    pub saved: Option<PathBuf>,
    /// Gruppe, ausgehend: an wie viele fertig übertragen.
    pub done_count: usize,
}

/// Vom Nutzer ausgewählte Datei, bereit zum Senden.
#[derive(Clone)]
pub struct PendingFile {
    pub name: String,
    pub size: u64,
    pub source: FileSource,
    /// Bildvorschau (nur bei Bildern bis `IMAGE_AUTO_MAX`).
    pub image: Option<Arc<Vec<u8>>>,
}

struct OutgoingFile {
    key: ChatKey,
    source: FileSource,
    /// Wem angeboten (noch offen oder in Übertragung).
    targets: HashSet<PeerId>,
    active: HashSet<PeerId>,
    done: usize,
    failed: Option<String>,
}

/// Fremde Bildschirmübertragung im Anruf.
#[derive(Clone, Copy, Debug)]
pub struct StreamInfo {
    pub width: u32,
    pub height: u32,
    pub fps: u8,
}

#[derive(Clone, Copy, Debug)]
pub struct MyShare {
    pub fps: u8,
    pub width: u32,
    pub height: u32,
}

#[derive(Default)]
pub struct Chat {
    pub messages: Vec<ChatMessage>,
    pub unread: usize,
    pub last_activity: u64,
}

pub struct LivePeer {
    pub name: String,
    pub avatar: Option<Vec<u8>>,
    pub avatar_rev: u64,
    pub addrs: Vec<String>,
}

/// Suche nach einem kurzen Code.
pub enum FindState {
    Searching { query: u64, code: u64, since: Instant },
    Found { query: u64, code: u64, person: FriendCode },
    /// Niemand hat sich gemeldet.
    NotFound { code: u64 },
    /// Mehrere verschiedene Personen haben denselben Code – sicherheitshalber abgelehnt.
    Ambiguous { code: u64 },
}

impl FindState {
    pub fn code(&self) -> u64 {
        match self {
            FindState::Searching { code, .. }
            | FindState::Found { code, .. }
            | FindState::NotFound { code }
            | FindState::Ambiguous { code } => *code,
        }
    }
}

pub struct FriendRequestIn {
    pub id: PeerId,
    pub name: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CallPhase {
    /// Ausgehender 1:1-Anruf, es klingelt noch.
    Ringing,
    Active,
}

pub struct Call {
    pub call_id: u64,
    pub group: Option<GroupId>,
    pub peer: Option<PeerId>,
    pub participants: BTreeSet<PeerId>,
    pub phase: CallPhase,
    pub started: Instant,
    pub connected_at: Option<Instant>,
    /// Eigene Bildschirmübertragung.
    pub my_share: Option<MyShare>,
    /// Wer bei mir zuschaut.
    pub viewers: BTreeSet<PeerId>,
    /// Wer gerade seinen Bildschirm teilt.
    pub streams: BTreeMap<PeerId, StreamInfo>,
    /// Übertragungen, die ich ausgeblendet habe.
    pub hidden: BTreeSet<PeerId>,
}

impl Call {
    pub fn key(&self) -> Option<ChatKey> {
        match (self.group, self.peer) {
            (Some(g), _) => Some(ChatKey::Group(g)),
            (None, Some(p)) => Some(ChatKey::Direct(p)),
            _ => None,
        }
    }
}

pub struct IncomingCall {
    pub call_id: u64,
    pub from: PeerId,
    pub group: Option<GroupId>,
    pub participants: Vec<PeerId>,
    pub since: Instant,
}

pub struct GroupCallInfo {
    pub call_id: u64,
    pub participants: BTreeSet<PeerId>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Error,
}

pub struct Toast {
    pub text: String,
    pub kind: ToastKind,
    pub at: Instant,
}

pub struct Core {
    pub me: PeerId,
    pub store: Store,
    net: UnboundedSender<NetCmd>,
    audio_tx: Sender<AudioCmd>,
    pub audio: Arc<AudioShared>,
    pub screen: Arc<ScreenShared>,
    pub live: HashMap<PeerId, LivePeer>,
    pub requests: Vec<FriendRequestIn>,
    pub chats: HashMap<ChatKey, Chat>,
    pub selected: Option<ChatKey>,
    pub window_focused: bool,
    pub call: Option<Call>,
    pub incoming: Option<IncomingCall>,
    pub group_calls: HashMap<GroupId, GroupCallInfo>,
    /// Peers, die gerade über einen gemeinsamen Freund verbunden sind.
    relayed: HashMap<PeerId, PeerId>,
    /// Laufende/abgeschlossene Suche nach einem kurzen Code.
    pub find: Option<FindState>,
    pub own_addrs: Vec<String>,
    pub port: u16,
    pub net_status: Vec<String>,
    pub toasts: Vec<Toast>,
    pending_acks: HashMap<u64, (ChatKey, Instant)>,
    outgoing_files: HashMap<u64, OutgoingFile>,
    /// Eingehende Dateien: (Absender, ID) -> Chat.
    incoming_files: HashMap<(PeerId, u64), ChatKey>,
    pub my_avatar_rev: u64,
    rev: u64,
}

impl Core {
    pub fn new(
        me: PeerId,
        store: Store,
        net: UnboundedSender<NetCmd>,
        audio_tx: Sender<AudioCmd>,
        audio: Arc<AudioShared>,
        screen: Arc<ScreenShared>,
    ) -> Self {
        let port = store.config.settings.port;
        Self {
            me,
            store,
            net,
            audio_tx,
            audio,
            screen,
            live: HashMap::new(),
            requests: Vec::new(),
            chats: HashMap::new(),
            selected: None,
            window_focused: true,
            call: None,
            incoming: None,
            group_calls: HashMap::new(),
            relayed: HashMap::new(),
            find: None,
            own_addrs: Vec::new(),
            port,
            net_status: Vec::new(),
            toasts: Vec::new(),
            pending_acks: HashMap::new(),
            outgoing_files: HashMap::new(),
            incoming_files: HashMap::new(),
            my_avatar_rev: 1,
            rev: 1,
        }
    }

    fn next_rev(&mut self) -> u64 {
        self.rev += 1;
        self.rev
    }

    fn send(&self, to: PeerId, msg: Wire) {
        let _ = self.net.send(NetCmd::Send(to, msg));
    }

    pub fn toast(&mut self, text: impl Into<String>, kind: ToastKind) {
        self.toasts.push(Toast { text: text.into(), kind, at: Instant::now() });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
    }

    fn tone(&self, tone: Option<Tone>) {
        let _ = self.audio_tx.send(AudioCmd::Tone(tone, self.store.config.settings.output_device.clone()));
    }

    // ------------------------------------------------------------ Abfragen

    pub fn my_name(&self) -> &str {
        &self.store.config.name
    }

    /// "Erreichbar" = es besteht gerade eine verschlüsselte Verbindung.
    pub fn is_available(&self, id: &PeerId) -> bool {
        self.live.contains_key(id)
    }

    /// Läuft die Verbindung über einen gemeinsamen Freund? Liefert dessen ID.
    pub fn relayed_via(&self, id: &PeerId) -> Option<PeerId> {
        self.relayed.get(id).copied()
    }

    /// Schutz vor Nachahmern: Gibt es schon einen ANDEREN Freund mit diesem Namen?
    pub fn name_clash(&self, id: &PeerId, name: &str) -> Option<String> {
        let n = name.trim().to_lowercase();
        if n.is_empty() {
            return None;
        }
        self.store
            .config
            .friends
            .iter()
            .filter(|f| f.id != *id)
            .find(|f| f.their_name.trim().to_lowercase() == n || f.nickname.trim().to_lowercase() == n)
            .map(|f| f.display_name().to_string())
    }

    /// Anzeigename: eigener Spitzname > Name des Freundes > Name aus Gruppe/Verbindung > Kurz-ID.
    pub fn display_name(&self, id: &PeerId) -> String {
        if id == &self.me {
            return self.store.config.name.clone();
        }
        if let Some(f) = self.store.config.friend(id) {
            let n = f.display_name();
            if !n.is_empty() {
                return n.to_string();
            }
        }
        if let Some(l) = self.live.get(id) {
            if !l.name.is_empty() {
                return l.name.clone();
            }
        }
        for g in &self.store.config.groups {
            if let Some(m) = g.members.iter().find(|m| &m.id == id) {
                if !m.name.is_empty() {
                    return m.name.clone();
                }
            }
        }
        trf!("Unbekannt ({})", "Unknown ({})", id.short())
    }

    /// Der Name, den die Person selbst gewählt hat (für ausgegraute Platzhalter).
    pub fn their_name(&self, id: &PeerId) -> String {
        if let Some(l) = self.live.get(id) {
            if !l.name.is_empty() {
                return l.name.clone();
            }
        }
        self.store.config.friend(id).map(|f| f.their_name.clone()).unwrap_or_default()
    }

    pub fn is_friend(&self, id: &PeerId) -> bool {
        matches!(self.store.config.friend(id), Some(f) if f.state == FriendState::Accepted)
    }

    pub fn friend_code(&self) -> String {
        // die wichtigsten Adressen genügen – so bleibt der Code kurz
        let addrs = self.own_addrs.iter().take(6).cloned().collect();
        FriendCode { id: self.me, name: self.store.config.name.clone(), addrs }.encode()
    }

    /// Einladungstext zum Verschicken: kurzer Code zum Merken plus langer Code,
    /// der auch ohne gemeinsame Freunde funktioniert (enthält die Adressen).
    pub fn invite_text(&self) -> String {
        let short = self.me.short_code();
        let code = self.friend_code();
        trf!(
            "Schreib mir bei EasyTalk! Mein Code: {short}\nKlicke in EasyTalk auf „Freund hinzufügen“ und gib den Code ein – oder kopiere diese ganze Nachricht:\n{code}",
            "Chat with me on EasyTalk! My code: {short}\nClick “Add friend” in EasyTalk and enter the code – or copy this whole message:\n{code}"
        )
    }

    /// Sucht nach einem kurzen Code (im lokalen Netz und über Freunde).
    pub fn start_find(&mut self, code: u64) {
        let query: u64 = rand::random();
        self.find = Some(FindState::Searching { query, code, since: Instant::now() });
        let _ = self.net.send(NetCmd::Find { query, code });
    }

    pub fn cancel_find(&mut self) {
        self.find = None;
    }

    pub fn chat(&self, key: &ChatKey) -> Option<&Chat> {
        self.chats.get(key)
    }

    pub fn total_unread(&self) -> usize {
        self.chats.values().map(|c| c.unread).sum()
    }

    pub fn group_available_count(&self, g: &GroupInfo) -> usize {
        g.members.iter().filter(|m| m.id == self.me || self.is_available(&m.id)).count()
    }

    // ------------------------------------------------------------ Kontakte

    /// Teilt dem Netzwerk mit, wen es anwählen bzw. verbunden lassen soll.
    pub fn sync_contacts(&self) {
        let mut map: HashMap<PeerId, Vec<String>> = HashMap::new();
        for f in &self.store.config.friends {
            merge_addrs(map.entry(f.id).or_default(), f.addrs.iter().rev().cloned());
        }
        for g in &self.store.config.groups {
            for m in &g.members {
                if m.id != self.me {
                    merge_addrs(map.entry(m.id).or_default(), m.addrs.iter().rev().cloned());
                }
            }
        }
        let keep = self.requests.iter().map(|r| r.id).collect();
        let _ = self.net.send(NetCmd::SetContacts { dial: map.into_iter().collect(), keep });
    }

    fn shares_group(&self, id: &PeerId) -> bool {
        self.store.config.groups.iter().any(|g| g.has_member(id))
    }

    // ------------------------------------------------------------ Profil

    pub fn set_name(&mut self, name: &str) {
        let name = clean_name(name);
        if name.is_empty() {
            return;
        }
        self.store.config.name = name.clone();
        self.store.save();
        let _ = self.net.send(NetCmd::SetProfile { name, avatar: self.store.avatar.clone() });
    }

    pub fn set_avatar(&mut self, png: Option<Vec<u8>>) {
        self.store.set_avatar(png);
        self.my_avatar_rev = self.next_rev();
        let _ = self.net.send(NetCmd::SetProfile { name: self.store.config.name.clone(), avatar: self.store.avatar.clone() });
    }

    // ------------------------------------------------------------ Freunde

    /// Prüft einen Freundescode und liefert den darin enthaltenen Namen.
    pub fn preview_code(&self, code: &str) -> Result<FriendCode, String> {
        let c = FriendCode::decode(code).ok_or_else(|| tr!("Ungültiger Freundescode", "Invalid friend code").to_string())?;
        self.check_new_friend(&c)?;
        Ok(c)
    }

    /// Darf diese Person als Freund hinzugefügt werden?
    pub fn check_new_friend(&self, c: &FriendCode) -> Result<(), String> {
        if c.id == self.me {
            return Err(tr!("Das ist dein eigener Code", "That is your own code").into());
        }
        if let Some(f) = self.store.config.friend(&c.id) {
            let n = f.display_name();
            return Err(match f.state {
                FriendState::Accepted => trf!("{n} ist bereits dein Freund", "{n} is already your friend"),
                FriendState::Outgoing => trf!("Anfrage an {n} wurde bereits gesendet", "A request to {n} has already been sent"),
            });
        }
        Ok(())
    }

    /// Fügt eine Person hinzu, die per Einladung oder kurzem Code gefunden wurde.
    pub fn add_friend_code(&mut self, c: FriendCode, nickname: &str) -> Result<(), String> {
        self.check_new_friend(&c)?;
        self.find = None;
        // Hat die Person uns bereits angefragt? Dann direkt annehmen.
        if self.requests.iter().any(|r| r.id == c.id) {
            self.accept_request(c.id, nickname);
            return Ok(());
        }
        let nickname = clean_name(nickname);
        let their_name = if c.name.is_empty() { trf!("Freund {}", "Friend {}", c.id.short()) } else { c.name.clone() };
        self.store.config.friends.push(Friend {
            id: c.id,
            nickname,
            their_name,
            addrs: c.addrs.clone(),
            state: FriendState::Outgoing,
        });
        self.store.save();
        self.sync_contacts();
        if self.is_available(&c.id) {
            let name = self.store.config.name.clone();
            self.send(c.id, Wire::FriendRequest { name });
            self.toast(tr!("Freundschaftsanfrage gesendet", "Friend request sent"), ToastKind::Info);
        } else {
            let _ = self.net.send(NetCmd::DialNow(c.id, c.addrs));
            self.toast(
                tr!(
                    "Freundschaftsanfrage wird gesendet, sobald die Person erreichbar ist",
                    "The friend request will be sent as soon as the person is available"
                ),
                ToastKind::Info,
            );
        }
        Ok(())
    }

    pub fn accept_request(&mut self, id: PeerId, nickname: &str) {
        let Some(pos) = self.requests.iter().position(|r| r.id == id) else { return };
        let req = self.requests.remove(pos);
        let addrs = self.live.get(&id).map(|l| l.addrs.clone()).unwrap_or_default();
        let their_name = if req.name.is_empty() { trf!("Freund {}", "Friend {}", id.short()) } else { req.name };
        if let Some(f) = self.store.config.friend_mut(&id) {
            f.state = FriendState::Accepted;
        } else {
            self.store.config.friends.push(Friend {
                id,
                nickname: clean_name(nickname),
                their_name,
                addrs,
                state: FriendState::Accepted,
            });
        }
        self.store.save();
        self.sync_contacts();
        self.send(id, Wire::FriendAccept);
        let name = self.display_name(&id);
        self.toast(trf!("Du bist jetzt mit {name} befreundet", "You are now friends with {name}"), ToastKind::Success);
    }

    pub fn decline_request(&mut self, id: PeerId) {
        self.requests.retain(|r| r.id != id);
        self.send(id, Wire::FriendRemove);
        self.sync_contacts();
        if !self.shares_group(&id) && self.store.config.friend(&id).is_none() {
            let _ = self.net.send(NetCmd::Disconnect(id));
        }
    }

    pub fn rename_friend(&mut self, id: PeerId, nickname: &str) {
        if let Some(f) = self.store.config.friend_mut(&id) {
            f.nickname = clean_name(nickname);
            self.store.save();
        }
    }

    pub fn remove_friend(&mut self, id: PeerId) {
        self.store.config.friends.retain(|f| f.id != id);
        self.requests.retain(|r| r.id != id);
        self.store.save();
        self.send(id, Wire::FriendRemove);
        if matches!(&self.call, Some(c) if c.peer == Some(id) && c.group.is_none()) {
            self.hangup();
        }
        self.chats.remove(&ChatKey::Direct(id));
        if self.selected == Some(ChatKey::Direct(id)) {
            self.selected = None;
        }
        self.sync_contacts();
        if !self.shares_group(&id) {
            let _ = self.net.send(NetCmd::Disconnect(id));
        }
    }

    // ------------------------------------------------------------ Chats

    pub fn select(&mut self, key: Option<ChatKey>) {
        self.selected = key;
        if let Some(k) = key {
            if let Some(c) = self.chats.get_mut(&k) {
                c.unread = 0;
            }
        }
    }

    fn push_message(&mut self, key: ChatKey, msg: ChatMessage) {
        let incoming = msg.status == MsgStatus::Received;
        let visible = self.selected == Some(key) && self.window_focused;
        let chat = self.chats.entry(key).or_default();
        chat.messages.push(msg);
        if chat.messages.len() > MAX_MESSAGES_PER_CHAT {
            chat.messages.remove(0);
        }
        chat.last_activity = now_ms();
        if incoming {
            if self.selected != Some(key) {
                chat.unread += 1;
            }
            if !visible && self.store.config.settings.sounds && self.call.is_none() {
                self.tone(Some(Tone::Message));
            }
        }
    }

    fn push_system(&mut self, key: ChatKey, text: impl Into<String>) {
        self.push_message(
            key,
            ChatMessage { from: None, text: text.into(), time: clock_time(), status: MsgStatus::System, msg_id: 0, attachment: None },
        );
    }

    pub fn send_chat(&mut self, key: ChatKey, text: &str) {
        let text = clean_text(text);
        if text.is_empty() {
            return;
        }
        let msg_id: u64 = rand::random();
        match key {
            ChatKey::Direct(p) => {
                if !self.is_friend(&p) {
                    self.toast(tr!("Nur an Freunde möglich", "Only possible with friends"), ToastKind::Error);
                    return;
                }
                let available = self.is_available(&p);
                if available {
                    self.send(p, Wire::Chat { msg_id, text: text.clone() });
                    self.pending_acks.insert(msg_id, (key, Instant::now()));
                } else {
                    let n = self.display_name(&p);
                    self.toast(trf!("{n} ist offline – Nachricht wurde nicht zugestellt", "{n} is offline – message was not delivered"), ToastKind::Error);
                }
                let status = if available { MsgStatus::Sending } else { MsgStatus::Failed };
                self.push_message(key, ChatMessage { from: Some(self.me), text, time: clock_time(), status, msg_id, attachment: None });
            }
            ChatKey::Group(g) => {
                let Some(group) = self.store.config.group(&g) else { return };
                let recipients: Vec<PeerId> =
                    group.members.iter().map(|m| m.id).filter(|id| *id != self.me && self.is_available(id)).collect();
                for r in &recipients {
                    self.send(*r, Wire::GroupChat { group_id: g, msg_id, text: text.clone() });
                }
                let status = if recipients.is_empty() {
                    self.toast(
                        tr!(
                            "Niemand aus der Gruppe ist erreichbar – Nachricht wurde nicht zugestellt",
                            "Nobody in the group is available – message was not delivered"
                        ),
                        ToastKind::Error,
                    );
                    MsgStatus::Failed
                } else {
                    MsgStatus::Delivered
                };
                self.push_message(key, ChatMessage { from: Some(self.me), text, time: clock_time(), status, msg_id, attachment: None });
            }
        }
    }

    fn set_msg_status(&mut self, key: ChatKey, msg_id: u64, status: MsgStatus) {
        if let Some(chat) = self.chats.get_mut(&key) {
            if let Some(m) = chat.messages.iter_mut().rev().find(|m| m.msg_id == msg_id && m.from == Some(self.me)) {
                m.status = status;
            }
        }
    }

    // ------------------------------------------------------------ Gruppen

    fn member_info(&self, id: &PeerId) -> MemberInfo {
        if id == &self.me {
            return MemberInfo { id: self.me, name: self.store.config.name.clone(), addrs: self.own_addrs.clone() };
        }
        let name = {
            let n = self.their_name(id);
            if n.is_empty() {
                self.display_name(id)
            } else {
                n
            }
        };
        let addrs = self.store.config.friend(id).map(|f| f.addrs.clone()).unwrap_or_default();
        MemberInfo { id: *id, name, addrs }
    }

    fn broadcast_group(&self, g: &GroupInfo, extra: Option<PeerId>) {
        for m in &g.members {
            if m.id != self.me && self.is_available(&m.id) {
                self.send(m.id, Wire::GroupSync { group: g.clone() });
            }
        }
        if let Some(x) = extra {
            if !g.has_member(&x) && self.is_available(&x) {
                self.send(x, Wire::GroupSync { group: g.clone() });
            }
        }
    }

    pub fn create_group(&mut self, name: &str, members: &[PeerId]) -> Option<GroupId> {
        let name = clean_name(name);
        let name = if name.is_empty() { tr!("Neue Gruppe", "New group").to_string() } else { name };
        let mut infos = vec![self.member_info(&self.me)];
        for m in members.iter().take(MAX_GROUP_MEMBERS - 1) {
            if self.is_friend(m) {
                infos.push(self.member_info(m));
            }
        }
        let g = GroupInfo { id: GroupId::random(), name, members: infos, version: now_ms() };
        let id = g.id;
        self.broadcast_group(&g, None);
        self.store.config.groups.push(g);
        self.store.save();
        self.sync_contacts();
        self.push_system(ChatKey::Group(id), tr!("Gruppe erstellt", "Group created"));
        Some(id)
    }

    pub fn add_group_members(&mut self, gid: GroupId, members: &[PeerId]) {
        let infos: Vec<MemberInfo> = members.iter().filter(|m| self.is_friend(m)).map(|m| self.member_info(m)).collect();
        let Some(g) = self.store.config.group_mut(&gid) else { return };
        let mut added = Vec::new();
        for i in infos {
            if !g.has_member(&i.id) && g.members.len() < MAX_GROUP_MEMBERS {
                added.push(i.name.clone());
                g.members.push(i);
            }
        }
        if added.is_empty() {
            return;
        }
        g.version = now_ms().max(g.version + 1);
        let g = g.clone();
        self.store.save();
        self.broadcast_group(&g, None);
        self.sync_contacts();
        self.push_system(ChatKey::Group(gid), trf!("Hinzugefügt: {}", "Added: {}", added.join(", ")));
    }

    pub fn rename_group(&mut self, gid: GroupId, name: &str) {
        let name = clean_name(name);
        if name.is_empty() {
            return;
        }
        let Some(g) = self.store.config.group_mut(&gid) else { return };
        g.name = name.clone();
        g.version = now_ms().max(g.version + 1);
        let g = g.clone();
        self.store.save();
        self.broadcast_group(&g, None);
        self.push_system(ChatKey::Group(gid), trf!("Gruppe umbenannt in „{name}“", "Group renamed to “{name}”"));
    }

    pub fn leave_group(&mut self, gid: GroupId) {
        if matches!(&self.call, Some(c) if c.group == Some(gid)) {
            self.hangup();
        }
        let Some(pos) = self.store.config.groups.iter().position(|g| g.id == gid) else { return };
        let mut g = self.store.config.groups.remove(pos);
        g.members.retain(|m| m.id != self.me);
        g.version = now_ms().max(g.version + 1);
        self.broadcast_group(&g, None);
        self.store.config.left_groups.insert(gid.to_hex(), g.version);
        self.store.save();
        self.chats.remove(&ChatKey::Group(gid));
        self.group_calls.remove(&gid);
        if self.selected == Some(ChatKey::Group(gid)) {
            self.selected = None;
        }
        self.sync_contacts();
    }

    fn on_group_sync(&mut self, from: PeerId, mut g: GroupInfo) {
        g.name = clean_name(&g.name);
        if g.name.is_empty() {
            g.name = tr!("Gruppe", "Group").into();
        }
        let mut seen = std::collections::HashSet::new();
        g.members.retain(|m| seen.insert(m.id));
        g.members.truncate(MAX_GROUP_MEMBERS);
        for m in &mut g.members {
            m.name = clean_name(&m.name);
            m.addrs.truncate(12);
        }
        let key = g.id.to_hex();
        if let Some(&left_v) = self.store.config.left_groups.get(&key) {
            if g.version <= left_v {
                return;
            }
        }
        // Zeitstempel weit in der Zukunft würden die Gruppe für immer "einfrieren".
        if g.version > now_ms() + 24 * 3600 * 1000 {
            return;
        }
        let me_in = g.has_member(&self.me);
        let gid = g.id;
        match self.store.config.group(&gid).cloned() {
            None => {
                // Neue Gruppen nur von Freunden – Fremde dürfen uns nirgends hinzufügen.
                if !me_in || !g.has_member(&from) || !self.is_friend(&from) {
                    return;
                }
                self.store.config.left_groups.remove(&key);
                let name = g.name.clone();
                self.store.config.groups.push(g);
                self.store.save();
                self.sync_contacts();
                let by = self.display_name(&from);
                self.push_system(ChatKey::Group(gid), trf!("{by} hat dich zur Gruppe hinzugefügt", "{by} added you to the group"));
                self.toast(trf!("Du wurdest zur Gruppe „{name}“ hinzugefügt", "You were added to the group “{name}”"), ToastKind::Info);
            }
            Some(local) => {
                // Nur aktuelle Mitglieder dürfen die Gruppe ändern.
                if !local.has_member(&from) {
                    return;
                }
                if g.version > local.version {
                    if !me_in {
                        // Wir sind nicht (mehr) Mitglied
                        self.store.config.groups.retain(|x| x.id != gid);
                        self.store.save();
                        self.chats.remove(&ChatKey::Group(gid));
                        self.sync_contacts();
                        return;
                    }
                    for m in &mut g.members {
                        if let Some(lm) = local.members.iter().find(|l| l.id == m.id) {
                            let mut merged = lm.addrs.clone();
                            merge_addrs(&mut merged, m.addrs.iter().rev().cloned());
                            m.addrs = merged;
                        }
                    }
                    let mut notes = Vec::new();
                    for m in &g.members {
                        if !local.has_member(&m.id) {
                            let known = self.store.config.friend(&m.id).is_some() || self.live.contains_key(&m.id) || m.id == self.me;
                            let n = if known || m.name.is_empty() { self.display_name(&m.id) } else { m.name.clone() };
                            notes.push(trf!("{n} ist der Gruppe beigetreten", "{n} joined the group"));
                        }
                    }
                    for m in &local.members {
                        if !g.has_member(&m.id) {
                            notes.push(trf!("{} hat die Gruppe verlassen", "{} left the group", self.display_name(&m.id)));
                        }
                    }
                    if g.name != local.name {
                        notes.push(trf!("Gruppe umbenannt in „{}“", "Group renamed to “{}”", g.name));
                    }
                    if let Some(slot) = self.store.config.group_mut(&gid) {
                        *slot = g;
                    }
                    self.store.save();
                    self.sync_contacts();
                    for n in notes {
                        self.push_system(ChatKey::Group(gid), n);
                    }
                } else if g.version < local.version && local.has_member(&from) {
                    self.send(from, Wire::GroupSync { group: local });
                }
            }
        }
    }

    // ------------------------------------------------------------ Anrufe

    fn start_audio(&self) {
        let s = &self.store.config.settings;
        let _ = self.audio_tx.send(AudioCmd::StartCall { input: s.input_device.clone(), output: s.output_device.clone() });
    }

    fn update_net_call(&self) {
        let v = self.call.as_ref().map(|c| (c.call_id, c.participants.iter().copied().collect()));
        let _ = self.net.send(NetCmd::SetCall(v));
    }

    pub fn start_call(&mut self, key: ChatKey) {
        if let ChatKey::Group(g) = key {
            if self.group_calls.contains_key(&g) {
                self.join_group_call(g);
                return;
            }
        }
        if self.call.is_some() {
            self.hangup();
        }
        let call_id: u64 = rand::random();
        match key {
            ChatKey::Direct(p) => {
                if !self.is_available(&p) || !self.is_friend(&p) {
                    let n = self.display_name(&p);
                    self.toast(trf!("{n} ist nicht erreichbar", "{n} is not available"), ToastKind::Error);
                    return;
                }
                self.call = Some(Call {
                    call_id,
                    group: None,
                    peer: Some(p),
                    participants: BTreeSet::new(),
                    phase: CallPhase::Ringing,
                    started: Instant::now(),
                    connected_at: None,
                    my_share: None,
                    viewers: BTreeSet::new(),
                    streams: BTreeMap::new(),
                    hidden: BTreeSet::new(),
                });
                self.send(p, Wire::CallInvite { call_id, group_id: None, participants: vec![self.me] });
                self.tone(Some(Tone::Outgoing));
            }
            ChatKey::Group(g) => {
                let Some(group) = self.store.config.group(&g) else { return };
                let targets: Vec<PeerId> =
                    group.members.iter().map(|m| m.id).filter(|id| *id != self.me && self.is_available(id)).collect();
                if targets.is_empty() {
                    self.toast(tr!("Niemand aus der Gruppe ist erreichbar", "Nobody in the group is available"), ToastKind::Error);
                    return;
                }
                for t in &targets {
                    self.send(*t, Wire::CallInvite { call_id, group_id: Some(g), participants: vec![self.me] });
                }
                self.call = Some(Call {
                    call_id,
                    group: Some(g),
                    peer: None,
                    participants: BTreeSet::new(),
                    phase: CallPhase::Active,
                    started: Instant::now(),
                    connected_at: Some(Instant::now()),
                    my_share: None,
                    viewers: BTreeSet::new(),
                    streams: BTreeMap::new(),
                    hidden: BTreeSet::new(),
                });
                self.group_calls.insert(g, GroupCallInfo { call_id, participants: [self.me].into_iter().collect() });
                self.push_system(key, tr!("Du hast einen Gruppenanruf gestartet", "You started a group call"));
            }
        }
        self.audio.muted.store(false, Ordering::Relaxed);
        self.start_audio();
        self.update_net_call();
    }

    pub fn join_group_call(&mut self, g: GroupId) {
        let Some(info) = self.group_calls.get(&g) else { return };
        let call_id = info.call_id;
        if matches!(&self.call, Some(c) if c.call_id == call_id) {
            return;
        }
        let participants: Vec<PeerId> = info.participants.iter().copied().filter(|p| *p != self.me).collect();
        let from = participants.first().copied().unwrap_or(self.me);
        self.incoming = Some(IncomingCall { call_id, from, group: Some(g), participants, since: Instant::now() });
        self.accept_call();
    }

    pub fn accept_call(&mut self) {
        let Some(inc) = self.incoming.take() else { return };
        self.tone(None);
        if self.call.is_some() {
            self.hangup();
        }
        let mut participants: BTreeSet<PeerId> = inc.participants.iter().copied().collect();
        participants.insert(inc.from);
        participants.remove(&self.me);
        participants.retain(|p| self.is_available(p));
        match inc.group {
            None => {
                self.send(inc.from, Wire::CallJoin { call_id: inc.call_id, group_id: None });
            }
            Some(g) => {
                if let Some(group) = self.store.config.group(&g) {
                    for m in &group.members {
                        if m.id != self.me && self.is_available(&m.id) {
                            self.send(m.id, Wire::CallJoin { call_id: inc.call_id, group_id: Some(g) });
                        }
                    }
                }
                let entry = self
                    .group_calls
                    .entry(g)
                    .or_insert_with(|| GroupCallInfo { call_id: inc.call_id, participants: BTreeSet::new() });
                entry.participants.insert(self.me);
            }
        }
        self.call = Some(Call {
            call_id: inc.call_id,
            group: inc.group,
            peer: if inc.group.is_none() { Some(inc.from) } else { None },
            participants,
            phase: CallPhase::Active,
            started: Instant::now(),
            connected_at: Some(Instant::now()),
            my_share: None,
            viewers: BTreeSet::new(),
            streams: BTreeMap::new(),
            hidden: BTreeSet::new(),
        });
        self.audio.muted.store(false, Ordering::Relaxed);
        self.start_audio();
        self.update_net_call();
        let key = match inc.group {
            Some(g) => ChatKey::Group(g),
            None => ChatKey::Direct(inc.from),
        };
        self.select(Some(key));
    }

    pub fn decline_call(&mut self) {
        let Some(inc) = self.incoming.take() else { return };
        self.tone(None);
        if inc.group.is_none() {
            self.send(inc.from, Wire::CallDecline { call_id: inc.call_id });
        }
    }

    pub fn hangup(&mut self) {
        let Some(call) = self.call.take() else { return };
        self.screen_call_ended();
        self.tone(None);
        match call.group {
            None => {
                if let Some(p) = call.peer {
                    self.send(p, Wire::CallLeave { call_id: call.call_id });
                }
            }
            Some(g) => {
                if let Some(group) = self.store.config.group(&g) {
                    for m in &group.members {
                        if m.id != self.me && self.is_available(&m.id) {
                            self.send(m.id, Wire::CallLeave { call_id: call.call_id });
                        }
                    }
                }
                if let Some(info) = self.group_calls.get_mut(&g) {
                    info.participants.remove(&self.me);
                    if info.participants.is_empty() {
                        self.group_calls.remove(&g);
                    }
                }
            }
        }
        let _ = self.audio_tx.send(AudioCmd::StopCall);
        self.update_net_call();
        if let Some(key) = call.key() {
            let text = match call.connected_at {
                Some(t) => trf!("Anruf beendet ({})", "Call ended ({})", fmt_duration(t.elapsed())),
                None => tr!("Anruf abgebrochen", "Call cancelled").to_string(),
            };
            self.push_system(key, text);
        }
    }

    pub fn toggle_mute(&mut self) {
        let m = !self.audio.muted.load(Ordering::Relaxed);
        self.audio.muted.store(m, Ordering::Relaxed);
    }

    pub fn toggle_deafen(&mut self) {
        let d = !self.audio.deafened.load(Ordering::Relaxed);
        self.audio.deafened.store(d, Ordering::Relaxed);
    }

    /// Person hat einen Anruf verlassen (oder ist offline gegangen).
    fn on_call_leave(&mut self, peer: PeerId, call_id: Option<u64>) {
        let matches_id = |id: u64| call_id.map(|c| c == id).unwrap_or(true);

        if let Some(inc) = &self.incoming {
            if inc.from == peer && inc.group.is_none() && matches_id(inc.call_id) {
                let name = self.display_name(&peer);
                self.incoming = None;
                self.tone(None);
                self.push_system(ChatKey::Direct(peer), trf!("Verpasster Anruf von {name}", "Missed call from {name}"));
            }
        }
        let mut emptied = Vec::new();
        for (g, info) in self.group_calls.iter_mut() {
            if matches_id(info.call_id) && info.participants.remove(&peer) && info.participants.is_empty() {
                emptied.push(*g);
            }
        }
        for g in emptied {
            self.group_calls.remove(&g);
            if matches!(&self.incoming, Some(i) if i.group == Some(g)) {
                self.incoming = None;
                self.tone(None);
            }
        }
        let mut end = false;
        let mut left_group = None;
        if let Some(call) = &mut self.call {
            if matches_id(call.call_id) {
                if call.group.is_none() && call.peer == Some(peer) {
                    end = true;
                } else if call.participants.remove(&peer) {
                    left_group = call.group;
                }
            }
        }
        if end {
            let call = self.call.take().unwrap();
            self.screen_call_ended();
            self.tone(None);
            let _ = self.audio_tx.send(AudioCmd::StopCall);
            let text = match call.connected_at {
                Some(t) => trf!("Anruf beendet ({})", "Call ended ({})", fmt_duration(t.elapsed())),
                None => tr!("Anruf wurde nicht angenommen", "Call was not answered").to_string(),
            };
            self.push_system(ChatKey::Direct(peer), text);
        }
        if let Some(g) = left_group {
            let n = self.display_name(&peer);
            self.push_system(ChatKey::Group(g), trf!("{n} hat den Anruf verlassen", "{n} left the call"));
        }
        self.screen_member_left(peer);
        self.audio.remove_peer(&peer);
        self.update_net_call();
    }

    // ------------------------------------------------------------ Dateien

    /// Empfänger einer Datei/Nachricht in diesem Chat, die gerade erreichbar sind.
    fn reachable_recipients(&self, key: ChatKey) -> Vec<PeerId> {
        match key {
            ChatKey::Direct(p) => {
                if self.is_friend(&p) && self.is_available(&p) {
                    vec![p]
                } else {
                    vec![]
                }
            }
            ChatKey::Group(g) => self
                .store
                .config
                .group(&g)
                .map(|group| group.members.iter().map(|m| m.id).filter(|id| *id != self.me && self.is_available(id)).collect())
                .unwrap_or_default(),
        }
    }

    pub fn send_files(&mut self, key: ChatKey, files: Vec<PendingFile>) {
        let recipients = self.reachable_recipients(key);
        let group_id = match key {
            ChatKey::Group(g) => Some(g),
            ChatKey::Direct(_) => None,
        };
        for f in files {
            let file_id: u64 = rand::random();
            let name = clean_file_name(&f.name);
            let image = f.image.is_some() && f.size <= IMAGE_AUTO_MAX;
            let mut att = Attachment {
                file_id,
                name: name.clone(),
                size: f.size,
                image,
                state: FileState::Waiting,
                bytes: 0,
                error: None,
                data: f.image.clone(),
                saved: None,
                done_count: 0,
            };
            if f.size > MAX_FILE_SIZE {
                att.state = FileState::Failed;
                att.error = Some(tr!("Datei ist zu groß (höchstens 8 GB)", "File is too large (8 GB max)").into());
            } else if recipients.is_empty() {
                att.state = FileState::Failed;
                att.error = Some(tr!("Empfänger ist nicht erreichbar", "Recipient is not available").into());
            } else {
                for r in &recipients {
                    self.send(*r, Wire::FileOffer { file_id, group_id, name: name.clone(), size: f.size, image });
                }
                self.outgoing_files.insert(
                    file_id,
                    OutgoingFile { key, source: f.source, targets: recipients.iter().copied().collect(), active: HashSet::new(), done: 0, failed: None },
                );
            }
            self.push_message(
                key,
                ChatMessage { from: Some(self.me), text: String::new(), time: clock_time(), status: MsgStatus::Delivered, msg_id: 0, attachment: Some(att) },
            );
        }
        self.trim_image_memory();
    }

    fn attachment_mut(&mut self, key: ChatKey, from: PeerId, file_id: u64) -> Option<&mut Attachment> {
        self.chats
            .get_mut(&key)?
            .messages
            .iter_mut()
            .rev()
            .find(|m| m.from == Some(from) && m.attachment.as_ref().map(|a| a.file_id) == Some(file_id))?
            .attachment
            .as_mut()
    }

    /// Eingehende Datei annehmen und unter `path` speichern.
    pub fn accept_file(&mut self, peer: PeerId, file_id: u64, path: PathBuf) {
        let Some(key) = self.incoming_files.get(&(peer, file_id)).copied() else { return };
        let available = self.is_available(&peer);
        let Some(att) = self.attachment_mut(key, peer, file_id) else { return };
        if att.state != FileState::Offered {
            return;
        }
        if !available {
            if let Some(att) = self.attachment_mut(key, peer, file_id) {
                att.state = FileState::Failed;
                att.error = Some(tr!("Absender ist nicht mehr erreichbar", "Sender is no longer available").into());
            }
            self.incoming_files.remove(&(peer, file_id));
            return;
        }
        let size = att.size;
        att.state = FileState::Transferring;
        att.saved = Some(path.clone());
        let _ = self.net.send(NetCmd::ReceiveFile { peer, file_id, size, dest: FileDest::Path(path) });
        self.send(peer, Wire::FileAccept { file_id });
    }

    /// Eingehende Datei ablehnen bzw. laufenden Empfang abbrechen.
    pub fn decline_file(&mut self, peer: PeerId, file_id: u64) {
        let Some(key) = self.incoming_files.remove(&(peer, file_id)) else { return };
        self.send(peer, Wire::FileCancel { file_id });
        let _ = self.net.send(NetCmd::CancelFile { peer, file_id });
        if let Some(att) = self.attachment_mut(key, peer, file_id) {
            att.state = if att.state == FileState::Offered { FileState::Declined } else { FileState::Cancelled };
            att.saved = None;
        }
    }

    /// Eigenes Angebot zurückziehen bzw. laufende Übertragung abbrechen.
    pub fn cancel_outgoing(&mut self, file_id: u64) {
        let Some(o) = self.outgoing_files.remove(&file_id) else { return };
        for t in &o.targets {
            self.send(*t, Wire::FileCancel { file_id });
            let _ = self.net.send(NetCmd::CancelFile { peer: *t, file_id });
        }
        let me = self.me;
        if let Some(att) = self.attachment_mut(o.key, me, file_id) {
            att.state = FileState::Cancelled;
        }
    }

    fn on_file_offer(&mut self, peer: PeerId, file_id: u64, group_id: Option<GroupId>, name: String, size: u64, image: bool) {
        let allowed = match group_id {
            Some(g) => self.store.config.group(&g).map(|x| x.has_member(&peer) && x.has_member(&self.me)).unwrap_or(false),
            None => self.is_friend(&peer),
        };
        if !allowed || self.incoming_files.contains_key(&(peer, file_id)) {
            return;
        }
        let pending = self.incoming_files.keys().filter(|(p, _)| *p == peer).count();
        if size == 0 || size > MAX_FILE_SIZE || pending >= MAX_PENDING_OFFERS {
            self.send(peer, Wire::FileCancel { file_id });
            return;
        }
        let name = clean_file_name(&name);
        let image = image && is_image_name(&name) && size <= IMAGE_AUTO_MAX;
        let key = group_id.map(ChatKey::Group).unwrap_or(ChatKey::Direct(peer));
        let state = if image { FileState::Transferring } else { FileState::Offered };
        if image {
            // Bilder werden sofort geladen und nur im Speicher gehalten.
            let _ = self.net.send(NetCmd::ReceiveFile { peer, file_id, size, dest: FileDest::Memory });
            self.send(peer, Wire::FileAccept { file_id });
        }
        self.incoming_files.insert((peer, file_id), key);
        let att = Attachment { file_id, name, size, image, state, bytes: 0, error: None, data: None, saved: None, done_count: 0 };
        self.push_message(
            key,
            ChatMessage { from: Some(peer), text: String::new(), time: clock_time(), status: MsgStatus::Received, msg_id: 0, attachment: Some(att) },
        );
    }

    fn on_file_accept(&mut self, peer: PeerId, file_id: u64) {
        let Some(o) = self.outgoing_files.get_mut(&file_id) else { return };
        if !o.targets.contains(&peer) || !o.active.insert(peer) {
            return;
        }
        let (key, source) = (o.key, o.source.clone());
        let _ = self.net.send(NetCmd::SendFile { peer, file_id, source });
        let me = self.me;
        if let Some(att) = self.attachment_mut(key, me, file_id) {
            if att.state == FileState::Waiting {
                att.state = FileState::Transferring;
            }
        }
    }

    /// Gegenseite hat abgelehnt bzw. abgebrochen.
    fn on_file_cancel(&mut self, peer: PeerId, file_id: u64) {
        if let Some(key) = self.incoming_files.remove(&(peer, file_id)) {
            let _ = self.net.send(NetCmd::CancelFile { peer, file_id });
            if let Some(att) = self.attachment_mut(key, peer, file_id) {
                att.state = FileState::Cancelled;
                att.error = Some(tr!("Vom Absender abgebrochen", "Cancelled by the sender").into());
                att.saved = None;
            }
            return;
        }
        let was_active = match self.outgoing_files.get_mut(&file_id) {
            Some(o) if o.targets.contains(&peer) => {
                o.targets.remove(&peer);
                o.active.remove(&peer)
            }
            _ => return,
        };
        let _ = self.net.send(NetCmd::CancelFile { peer, file_id });
        let reason = if was_active { tr!("Vom Empfänger abgebrochen", "Cancelled by the recipient") } else { tr!("Abgelehnt", "Declined") };
        self.finish_outgoing_target(file_id, Err(reason.into()), !was_active);
    }

    /// Ein Empfänger einer ausgehenden Datei ist fertig (oder gescheitert).
    fn finish_outgoing_target(&mut self, file_id: u64, result: Result<(), String>, declined: bool) {
        let Some(o) = self.outgoing_files.get_mut(&file_id) else { return };
        match result {
            Ok(()) => o.done += 1,
            Err(e) => o.failed = Some(e),
        }
        let (key, done, open, failed) = (o.key, o.done, o.targets.len(), o.failed.clone());
        let direct = matches!(key, ChatKey::Direct(_));
        if open == 0 {
            self.outgoing_files.remove(&file_id);
        }
        let me = self.me;
        if let Some(att) = self.attachment_mut(key, me, file_id) {
            att.done_count = done;
            if open == 0 {
                if done > 0 {
                    att.state = FileState::Done;
                    att.bytes = att.size;
                } else if declined && direct {
                    att.state = FileState::Declined;
                } else {
                    att.state = FileState::Failed;
                    att.error = failed;
                }
            }
        }
    }

    fn on_file_progress(&mut self, peer: PeerId, file_id: u64, outgoing: bool, bytes: u64) {
        let target = if outgoing {
            self.outgoing_files.get(&file_id).map(|o| (o.key, self.me))
        } else {
            self.incoming_files.get(&(peer, file_id)).map(|k| (*k, peer))
        };
        if let Some((key, from)) = target {
            if let Some(att) = self.attachment_mut(key, from, file_id) {
                att.bytes = bytes.min(att.size);
            }
        }
    }

    fn on_file_finished(&mut self, peer: PeerId, file_id: u64, outgoing: bool, result: Result<Option<Vec<u8>>, String>) {
        if outgoing {
            let still_open = match self.outgoing_files.get_mut(&file_id) {
                Some(o) if o.targets.contains(&peer) => {
                    o.targets.remove(&peer);
                    o.active.remove(&peer);
                    true
                }
                _ => false,
            };
            if still_open {
                self.finish_outgoing_target(file_id, result.map(|_| ()), false);
            }
            return;
        }
        let Some(key) = self.incoming_files.remove(&(peer, file_id)) else { return };
        if let Some(att) = self.attachment_mut(key, peer, file_id) {
            match result {
                Ok(data) => {
                    att.state = FileState::Done;
                    att.bytes = att.size;
                    if let Some(d) = data {
                        att.data = Some(Arc::new(d));
                    }
                }
                Err(e) => {
                    att.state = FileState::Failed;
                    att.error = Some(e);
                    att.saved = None;
                }
            }
        }
        self.trim_image_memory();
    }

    /// Person ist offline gegangen: offene Angebote verfallen.
    fn files_peer_gone(&mut self, peer: PeerId) {
        let offers: Vec<(u64, ChatKey)> = self.incoming_files.iter().filter(|((p, _), _)| *p == peer).map(|((_, id), k)| (*id, *k)).collect();
        for (file_id, key) in offers {
            let offered = self.attachment_mut(key, peer, file_id).map(|a| a.state == FileState::Offered).unwrap_or(false);
            if offered {
                self.incoming_files.remove(&(peer, file_id));
                if let Some(att) = self.attachment_mut(key, peer, file_id) {
                    att.state = FileState::Failed;
                    att.error = Some(tr!("Absender ist offline gegangen", "Sender went offline").into());
                }
            }
        }
        let waiting: Vec<u64> = self
            .outgoing_files
            .iter()
            .filter(|(_, o)| o.targets.contains(&peer) && !o.active.contains(&peer))
            .map(|(id, _)| *id)
            .collect();
        for file_id in waiting {
            if let Some(o) = self.outgoing_files.get_mut(&file_id) {
                o.targets.remove(&peer);
            }
            self.finish_outgoing_target(file_id, Err(tr!("Empfänger ist offline gegangen", "Recipient went offline").into()), false);
        }
    }

    /// Hält den Speicher für Bilder begrenzt (älteste zuerst freigeben).
    fn trim_image_memory(&mut self) {
        let mut all: Vec<(u64, &mut Attachment)> = Vec::new();
        for chat in self.chats.values_mut() {
            let n = chat.messages.len() as u64;
            for (i, m) in chat.messages.iter_mut().enumerate() {
                if let Some(a) = m.attachment.as_mut() {
                    if a.data.is_some() {
                        all.push((chat.last_activity.saturating_sub(n - i as u64), a));
                    }
                }
            }
        }
        all.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
        let mut used = 0usize;
        for (_, a) in all {
            used += a.data.as_ref().map(|d| d.len()).unwrap_or(0);
            if used > IMAGE_MEMORY {
                a.data = None;
            }
        }
    }

    // ------------------------------------------------------------ Bildschirmübertragung

    fn call_members(&self) -> Vec<PeerId> {
        self.call.as_ref().map(|c| c.participants.iter().copied().collect()).unwrap_or_default()
    }

    fn update_net_screen(&self) {
        let out = self.call.as_ref().and_then(|c| c.my_share.map(|_| (c.call_id, c.viewers.iter().copied().collect::<Vec<_>>())));
        let n = out.as_ref().map(|(_, v)| v.len()).unwrap_or(0);
        self.screen.viewers.store(n as u32, Ordering::Relaxed);
        let _ = self.net.send(NetCmd::SetScreenViewers(out));
    }

    pub fn start_screen_share(&mut self, monitor: Monitor, quality: Quality, fps: u8) {
        let Some(call) = self.call.as_mut() else { return };
        if call.phase != CallPhase::Active {
            return;
        }
        let (width, height) = crate::screen::target_size(monitor.width, monitor.height, quality);
        call.my_share = Some(MyShare { fps, width, height });
        call.viewers.clear();
        let call_id = call.call_id;
        let net = self.net.clone();
        self.screen.start_capture(
            monitor,
            quality,
            fps,
            Arc::new(move |jpeg| {
                let _ = net.send(NetCmd::ScreenFrame(jpeg));
            }),
        );
        for p in self.call_members() {
            self.send(p, Wire::ScreenStart { call_id, width, height, fps });
        }
        let s = &mut self.store.config.settings;
        s.screen_quality = quality;
        s.screen_fps = fps;
        self.store.save();
        self.update_net_screen();
    }

    pub fn stop_screen_share(&mut self) {
        self.screen.stop_capture();
        let Some(call) = self.call.as_mut() else { return };
        if call.my_share.take().is_none() {
            return;
        }
        call.viewers.clear();
        let call_id = call.call_id;
        for p in self.call_members() {
            self.send(p, Wire::ScreenStop { call_id });
        }
        self.update_net_screen();
    }

    /// Fremde Übertragung ansehen oder ausblenden.
    pub fn set_watch(&mut self, peer: PeerId, watch: bool) {
        let Some(call) = self.call.as_mut() else { return };
        if !call.streams.contains_key(&peer) {
            return;
        }
        let call_id = call.call_id;
        if watch {
            call.hidden.remove(&peer);
            self.screen.expect(peer);
        } else {
            call.hidden.insert(peer);
            self.screen.forget(&peer);
        }
        self.send(peer, Wire::ScreenWatch { call_id, watch });
    }

    /// Aufräumen, wenn der Anruf endet.
    fn screen_call_ended(&mut self) {
        self.screen.stop_capture();
        self.screen.forget_all();
        self.update_net_screen();
    }

    /// Eine Person ist dem Anruf beigetreten: läuft unsere Übertragung, bekommt sie Bescheid.
    fn screen_member_joined(&mut self, peer: PeerId) {
        let Some(call) = &self.call else { return };
        if let Some(s) = call.my_share {
            self.send(peer, Wire::ScreenStart { call_id: call.call_id, width: s.width, height: s.height, fps: s.fps });
        }
    }

    fn screen_member_left(&mut self, peer: PeerId) {
        if let Some(call) = self.call.as_mut() {
            call.streams.remove(&peer);
            call.hidden.remove(&peer);
            call.viewers.remove(&peer);
        }
        self.screen.forget(&peer);
        self.update_net_screen();
    }

    fn in_my_call(&self, peer: &PeerId, call_id: u64) -> bool {
        matches!(&self.call, Some(c) if c.call_id == call_id && c.phase == CallPhase::Active && c.participants.contains(peer))
    }

    fn on_screen_msg(&mut self, peer: PeerId, msg: Wire) {
        match msg {
            Wire::ScreenStart { call_id, width, height, fps } => {
                if !self.in_my_call(&peer, call_id) || width == 0 || height == 0 || width > 16384 || height > 16384 {
                    return;
                }
                let info = StreamInfo { width, height, fps: fps.clamp(1, 60) };
                let Some(call) = self.call.as_mut() else { return };
                let new = call.streams.insert(peer, info).is_none();
                let hidden = call.hidden.contains(&peer);
                let key = call.key();
                if !hidden {
                    self.screen.expect(peer);
                    self.send(peer, Wire::ScreenWatch { call_id, watch: true });
                }
                if new {
                    if let Some(k) = key {
                        let n = self.display_name(&peer);
                        self.push_system(k, trf!("{n} teilt den Bildschirm", "{n} is sharing their screen"));
                    }
                }
            }
            Wire::ScreenStop { call_id } => {
                if !self.in_my_call(&peer, call_id) {
                    return;
                }
                if let Some(call) = self.call.as_mut() {
                    call.streams.remove(&peer);
                    call.hidden.remove(&peer);
                }
                self.screen.forget(&peer);
            }
            Wire::ScreenWatch { call_id, watch } => {
                if !self.in_my_call(&peer, call_id) {
                    return;
                }
                if let Some(call) = self.call.as_mut() {
                    if call.my_share.is_none() {
                        return;
                    }
                    if watch {
                        call.viewers.insert(peer);
                    } else {
                        call.viewers.remove(&peer);
                    }
                }
                self.update_net_screen();
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------ Ereignisse

    pub fn handle(&mut self, ev: NetEvent) {
        match ev {
            NetEvent::Listening { port } => self.port = port,
            NetEvent::OwnAddrs(a) => self.own_addrs = a,
            NetEvent::Status(s) => {
                self.net_status.push(s);
                if self.net_status.len() > 6 {
                    self.net_status.remove(0);
                }
            }
            NetEvent::Connected { peer, hello, observed, via } => {
                if let Some(v) = via {
                    self.relayed.insert(peer, v);
                } else {
                    self.relayed.remove(&peer);
                }
                self.on_connected(peer, hello, observed)
            }
            NetEvent::Found { query, id, name, addrs } => {
                self.find = match self.find.take() {
                    Some(FindState::Searching { query: q, code, .. }) if q == query => {
                        Some(FindState::Found { query, code, person: FriendCode { id, name, addrs } })
                    }
                    Some(FindState::Found { query: q, code, mut person }) if q == query => {
                        if person.id == id {
                            // dieselbe Person über einen weiteren Weg: Name/Adressen ergänzen
                            if person.name.is_empty() {
                                person.name = name;
                            }
                            merge_addrs(&mut person.addrs, addrs);
                            Some(FindState::Found { query, code, person })
                        } else {
                            Some(FindState::Ambiguous { code })
                        }
                    }
                    other => other,
                };
            }
            NetEvent::IdentityConflict => self.toast(
                tr!(
                    "Achtung: Dein Konto wird gerade auf einem anderen Gerät benutzt. Jemand hat deine Identität kopiert.",
                    "Warning: your account is being used on another device. Someone has copied your identity."
                ),
                ToastKind::Error,
            ),
            NetEvent::FileProgress { peer, file_id, outgoing, bytes } => self.on_file_progress(peer, file_id, outgoing, bytes),
            NetEvent::FileFinished { peer, file_id, outgoing, result } => self.on_file_finished(peer, file_id, outgoing, result),
            NetEvent::Disconnected { peer } => {
                self.live.remove(&peer);
                self.relayed.remove(&peer);
                self.on_call_leave(peer, None);
                self.files_peer_gone(peer);
                // Ausstehende Nachrichten an diese Person gelten als nicht zugestellt
                let failed: Vec<(u64, ChatKey)> = self
                    .pending_acks
                    .iter()
                    .filter(|(_, (k, _))| *k == ChatKey::Direct(peer))
                    .map(|(id, (k, _))| (*id, *k))
                    .collect();
                for (id, k) in failed {
                    self.pending_acks.remove(&id);
                    self.set_msg_status(k, id, MsgStatus::Failed);
                }
            }
            NetEvent::Message { peer, msg } => self.on_message(peer, msg),
        }
    }

    fn on_connected(&mut self, peer: PeerId, hello: crate::net::HelloInfo, observed: Option<String>) {
        let rev = self.next_rev();
        let mut addrs = hello.addrs.clone();
        if let Some(o) = observed {
            merge_addrs(&mut addrs, std::iter::once(o));
        }
        self.live.insert(
            peer,
            LivePeer { name: hello.name.clone(), avatar: hello.avatar.clone(), avatar_rev: rev, addrs: addrs.clone() },
        );
        let mut changed = false;
        let mut outgoing = false;
        if let Some(f) = self.store.config.friend_mut(&peer) {
            if !hello.name.is_empty() {
                f.their_name = hello.name.clone();
            }
            merge_addrs(&mut f.addrs, addrs.iter().rev().cloned());
            outgoing = f.state == FriendState::Outgoing;
            changed = true;
        }
        let me = self.me;
        let mut groups_to_sync = Vec::new();
        for g in &mut self.store.config.groups {
            if let Some(m) = g.members.iter_mut().find(|m| m.id == peer) {
                if !hello.name.is_empty() {
                    m.name = hello.name.clone();
                }
                merge_addrs(&mut m.addrs, addrs.iter().rev().cloned());
                changed = true;
                if g.has_member(&me) {
                    groups_to_sync.push(g.clone());
                }
            }
        }
        if let Some(r) = self.requests.iter_mut().find(|r| r.id == peer) {
            if !hello.name.is_empty() {
                r.name = hello.name.clone();
            }
        }
        if changed {
            self.store.save();
            self.sync_contacts();
        }
        if outgoing {
            let name = self.store.config.name.clone();
            self.send(peer, Wire::FriendRequest { name });
        }
        for g in groups_to_sync {
            self.send(peer, Wire::GroupSync { group: g });
        }
    }

    fn on_message(&mut self, peer: PeerId, msg: Wire) {
        match msg {
            Wire::Profile { name, avatar } => {
                let name = clean_name(&name);
                let rev = self.next_rev();
                if let Some(l) = self.live.get_mut(&peer) {
                    l.name = name.clone();
                    l.avatar = avatar.filter(|a| a.len() <= 200_000);
                    l.avatar_rev = rev;
                }
                if !name.is_empty() {
                    if let Some(f) = self.store.config.friend_mut(&peer) {
                        f.their_name = name.clone();
                    }
                    for g in &mut self.store.config.groups {
                        if let Some(m) = g.members.iter_mut().find(|m| m.id == peer) {
                            m.name = name.clone();
                        }
                    }
                    self.store.save();
                }
            }
            Wire::FriendRequest { name } => {
                let name = clean_name(&name);
                match self.store.config.friend(&peer).map(|f| f.state) {
                    Some(FriendState::Accepted) => self.send(peer, Wire::FriendAccept),
                    Some(FriendState::Outgoing) => {
                        if let Some(f) = self.store.config.friend_mut(&peer) {
                            f.state = FriendState::Accepted;
                        }
                        self.store.save();
                        self.send(peer, Wire::FriendAccept);
                        let n = self.display_name(&peer);
                        self.toast(trf!("Du bist jetzt mit {n} befreundet", "You are now friends with {n}"), ToastKind::Success);
                    }
                    None => {
                        if !self.requests.iter().any(|r| r.id == peer) && self.requests.len() < MAX_REQUESTS {
                            let name = if name.is_empty() { self.their_name(&peer) } else { name };
                            let shown = if name.is_empty() { tr!("Unbekannt", "Unknown") } else { name.as_str() };
                            self.toast(trf!("Neue Freundschaftsanfrage von {shown}", "New friend request from {shown}"), ToastKind::Info);
                            self.requests.push(FriendRequestIn { id: peer, name });
                            if self.store.config.settings.sounds {
                                self.tone(Some(Tone::Message));
                            }
                            self.sync_contacts();
                        }
                    }
                }
            }
            Wire::FriendAccept => {
                if let Some(f) = self.store.config.friend_mut(&peer) {
                    if f.state == FriendState::Outgoing {
                        f.state = FriendState::Accepted;
                        let n = f.display_name().to_string();
                        self.store.save();
                        self.toast(trf!("{n} hat deine Freundschaftsanfrage angenommen", "{n} accepted your friend request"), ToastKind::Success);
                    }
                }
            }
            Wire::FriendRemove => {
                let was_friend = self.store.config.friend(&peer).is_some();
                self.store.config.friends.retain(|f| f.id != peer);
                self.requests.retain(|r| r.id != peer);
                if was_friend {
                    self.store.save();
                    if matches!(&self.call, Some(c) if c.peer == Some(peer) && c.group.is_none()) {
                        self.hangup();
                    }
                }
                self.sync_contacts();
                if !self.shares_group(&peer) {
                    let _ = self.net.send(NetCmd::Disconnect(peer));
                }
            }
            Wire::Chat { msg_id, text } => {
                if !self.is_friend(&peer) {
                    return;
                }
                let text = clean_text(&text);
                if text.is_empty() {
                    return;
                }
                self.send(peer, Wire::ChatAck { msg_id });
                self.push_message(
                    ChatKey::Direct(peer),
                    ChatMessage { from: Some(peer), text, time: clock_time(), status: MsgStatus::Received, msg_id, attachment: None },
                );
            }
            Wire::ChatAck { msg_id } => {
                if let Some((key, _)) = self.pending_acks.remove(&msg_id) {
                    self.set_msg_status(key, msg_id, MsgStatus::Delivered);
                }
            }
            Wire::GroupSync { group } => self.on_group_sync(peer, group),
            Wire::GroupChat { group_id, msg_id, text } => {
                let ok = self.store.config.group(&group_id).map(|g| g.has_member(&peer) && g.has_member(&self.me)).unwrap_or(false);
                let text = clean_text(&text);
                if ok && !text.is_empty() {
                    self.push_message(
                        ChatKey::Group(group_id),
                        ChatMessage { from: Some(peer), text, time: clock_time(), status: MsgStatus::Received, msg_id, attachment: None },
                    );
                }
            }
            Wire::CallInvite { call_id, group_id, participants } => self.on_call_invite(peer, call_id, group_id, participants),
            Wire::CallJoin { call_id, group_id } => {
                if let Some(g) = group_id {
                    let valid = self.store.config.group(&g).map(|x| x.has_member(&peer)).unwrap_or(false);
                    if !valid {
                        return;
                    }
                    let entry = self.group_calls.entry(g).or_insert_with(|| GroupCallInfo { call_id, participants: BTreeSet::new() });
                    if entry.call_id == call_id {
                        entry.participants.insert(peer);
                    }
                }
                let mut joined_group = None;
                let mut joined = false;
                if let Some(call) = &mut self.call {
                    if call.call_id == call_id {
                        let allowed = match call.group {
                            None => call.peer == Some(peer),
                            Some(g) => group_id == Some(g),
                        };
                        if allowed && call.participants.insert(peer) {
                            joined = true;
                            if call.phase == CallPhase::Ringing {
                                call.phase = CallPhase::Active;
                                call.connected_at = Some(Instant::now());
                            }
                            joined_group = call.group;
                        }
                    }
                }
                if self.call.as_ref().map(|c| c.call_id == call_id).unwrap_or(false) {
                    self.tone(None);
                    self.update_net_call();
                }
                if let Some(g) = joined_group {
                    let n = self.display_name(&peer);
                    self.push_system(ChatKey::Group(g), trf!("{n} ist dem Anruf beigetreten", "{n} joined the call"));
                }
                if joined {
                    self.screen_member_joined(peer);
                }
            }
            Wire::CallDecline { call_id } => {
                if matches!(&self.call, Some(c) if c.call_id == call_id && c.group.is_none() && c.peer == Some(peer)) {
                    self.call = None;
                    self.screen_call_ended();
                    self.tone(None);
                    let _ = self.audio_tx.send(AudioCmd::StopCall);
                    self.update_net_call();
                    let n = self.display_name(&peer);
                    self.push_system(ChatKey::Direct(peer), trf!("{n} hat den Anruf abgelehnt", "{n} declined the call"));
                    self.toast(trf!("{n} hat den Anruf abgelehnt", "{n} declined the call"), ToastKind::Info);
                }
            }
            Wire::CallLeave { call_id } => self.on_call_leave(peer, Some(call_id)),
            Wire::FileOffer { file_id, group_id, name, size, image } => self.on_file_offer(peer, file_id, group_id, name, size, image),
            Wire::FileAccept { file_id } => self.on_file_accept(peer, file_id),
            Wire::FileCancel { file_id } => self.on_file_cancel(peer, file_id),
            m @ (Wire::ScreenStart { .. } | Wire::ScreenStop { .. } | Wire::ScreenWatch { .. }) => self.on_screen_msg(peer, m),
            // Netzwerk-interne Nachrichten
            _ => {}
        }
    }

    fn on_call_invite(&mut self, peer: PeerId, call_id: u64, group_id: Option<GroupId>, participants: Vec<PeerId>) {
        if self.call.as_ref().map(|c| c.call_id == call_id).unwrap_or(false) {
            return;
        }
        let participants: Vec<PeerId> = participants.into_iter().take(MAX_GROUP_MEMBERS).collect();
        match group_id {
            Some(g) => {
                let Some(group) = self.store.config.group(&g) else { return };
                if !group.has_member(&peer) {
                    return;
                }
                let mut set: BTreeSet<PeerId> = participants.iter().copied().filter(|p| group.has_member(p)).collect();
                set.insert(peer);
                self.group_calls.insert(g, GroupCallInfo { call_id, participants: set });
                let n = self.display_name(&peer);
                self.push_system(ChatKey::Group(g), trf!("{n} hat einen Gruppenanruf gestartet", "{n} started a group call"));
            }
            None => {
                if !self.is_friend(&peer) {
                    return;
                }
            }
        }
        self.incoming = Some(IncomingCall { call_id, from: peer, group: group_id, participants, since: Instant::now() });
        self.tone(Some(Tone::Incoming));
    }

    /// Regelmäßige Aufgaben (Timeouts). Gibt `true` zurück, wenn sich etwas geändert hat.
    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        let expired: Vec<(u64, ChatKey)> = self
            .pending_acks
            .iter()
            .filter(|(_, (_, t))| t.elapsed() > ACK_TIMEOUT)
            .map(|(id, (k, _))| (*id, *k))
            .collect();
        for (id, k) in expired {
            self.pending_acks.remove(&id);
            self.set_msg_status(k, id, MsgStatus::Failed);
            changed = true;
        }
        if matches!(&self.call, Some(c) if c.phase == CallPhase::Ringing && c.started.elapsed() > RING_TIMEOUT) {
            let peer = self.call.as_ref().and_then(|c| c.peer);
            self.hangup();
            if let Some(p) = peer {
                let n = self.display_name(&p);
                self.toast(trf!("{n} hat nicht abgenommen", "{n} did not answer"), ToastKind::Info);
            }
            changed = true;
        }
        if matches!(&self.incoming, Some(i) if i.since.elapsed() > RING_TIMEOUT) {
            let inc = self.incoming.take().unwrap();
            self.tone(None);
            let key = inc.group.map(ChatKey::Group).unwrap_or(ChatKey::Direct(inc.from));
            let n = self.display_name(&inc.from);
            self.push_system(key, trf!("Verpasster Anruf von {n}", "Missed call from {n}"));
            changed = true;
        }
        // Bildschirmaufnahme ist gescheitert (z. B. Wayland, Sperrbildschirm)?
        let share_broken = matches!(&self.call, Some(c) if c.my_share.is_some()) && !self.screen.is_capturing();
        if share_broken {
            let err = self.screen.error.lock().clone();
            self.stop_screen_share();
            self.toast(err.unwrap_or_else(|| tr!("Bildschirmübertragung beendet", "Screen sharing stopped").into()), ToastKind::Error);
            changed = true;
        }
        if self.call.is_none() && self.screen.is_capturing() {
            self.screen_call_ended();
        }
        if let Some(FindState::Searching { code, since, .. }) = &self.find {
            if since.elapsed() > FIND_TIMEOUT {
                self.find = Some(FindState::NotFound { code: *code });
                changed = true;
            }
        }
        let before = self.toasts.len();
        self.toasts.retain(|t| t.at.elapsed() < TOAST_TIME);
        changed |= before != self.toasts.len();
        changed
    }

    pub fn shutdown(&mut self) {
        self.hangup();
        if let Some(inc) = self.incoming.take() {
            if inc.group.is_none() {
                self.send(inc.from, Wire::CallDecline { call_id: inc.call_id });
            }
        }
        self.store.save();
        let _ = self.net.send(NetCmd::Shutdown);
        let _ = self.audio_tx.send(AudioCmd::Quit);
    }

    pub fn list_audio_devices(&self) -> (Vec<String>, Vec<String>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = self.audio_tx.send(AudioCmd::ListDevices(tx));
        rx.recv_timeout(Duration::from_secs(3)).unwrap_or_default()
    }
}

pub fn fmt_duration(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}
