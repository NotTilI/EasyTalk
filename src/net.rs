//! Peer-to-peer networking without any server.
//!
//! * Every connection is secured with the Noise protocol (`Noise_XX_25519_ChaChaPoly_BLAKE2s`):
//!   mutual authentication via the public keys and
//!   end-to-end encryption of all messages and audio.
//! * Friends are dialed periodically; once the connection stands, the person is
//!   "available".
//!
//! Ways to reach each other – none of them needs a central server:
//! 1. **Direct**: LAN (UDP broadcast), UPnP port mapping on the router, IPv6, fixed address.
//! 2. **Through a mutual friend**: if two friends can't reach each other directly,
//!    a third person connected to both relays the connection. Inside runs a
//!    separate Noise session – the relay only sees encrypted bytes.
//! 3. **Hole punching**: over the relayed connection both sides agree on a
//!    simultaneous direct connection attempt (TCP simultaneous open) from their
//!    fixed port. If it works, they switch to the direct connection.
//!    Everyone learns their own public address from their friends (`seen` in Hello).

use crate::audio::AudioShared;
use crate::identity::{Identity, PeerId};
use crate::proto::{Wire, FILE_CHUNK, IMAGE_AUTO_MAX, MAX_FILE_SIZE, MAX_SCREEN_FRAME, PROTOCOL_VERSION};
use crate::screen::ScreenShared;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use tokio::sync::mpsc::error::TrySendError;
use snow::StatelessTransportState;
use std::collections::{HashMap, HashSet};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream, UdpSocket};
use tokio::sync::{mpsc, Notify};

pub const NOISE_PARAMS: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
const PROLOGUE: &[u8] = b"EasyTalk/2";
pub const DEFAULT_PORT: u16 = 47800;
const LAN_PORT: u16 = 47799;
const LAN_MAGIC: &[u8; 5] = b"ETLK2";
const CHUNK: usize = 60_000;
/// Largest application message (a screen sharing frame fits in).
const MAX_MESSAGE: usize = 4 << 20;
/// Queues per connection. Control messages: if the queue fills up, the other side
/// no longer reads – the connection is dropped (no unbounded memory).
const CTRL_QUEUE: usize = 2048;
const AUDIO_QUEUE: usize = 16;
/// Video: at most two frames buffered, otherwise frames are skipped.
const VIDEO_QUEUE: usize = 2;
/// Files and relaying: senders wait until there is room again (throttling).
const BULK_QUEUE: usize = 32;
const CIRCUIT_QUEUE: usize = 64;
/// How long a receiver may stall before a transfer is aborted.
const STALL_TIMEOUT: Duration = Duration::from_secs(30);
const PROGRESS_EVERY: Duration = Duration::from_millis(200);
const NOISE_MAX: usize = 65_535;
const PING_EVERY: Duration = Duration::from_secs(15);
const READ_TIMEOUT: Duration = Duration::from_secs(40);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const STRANGER_GRACE: Duration = Duration::from_secs(90);
/// If two simultaneous connection attempts collide within this window, a fixed
/// rule decides; afterwards the newer connection wins.
const COLLISION_WINDOW: Duration = Duration::from_secs(10);
/// Maximum number of relayed connections at the same time (abuse protection).
const MAX_RELAYS: usize = 64;
/// Across how many friends a code search is passed on.
const FIND_TTL: u8 = 3;
/// Maximum number of remembered searches (flood protection).
const MAX_FINDS: usize = 256;
/// How often a relayed connection tries to switch to direct.
const PUNCH_EVERY: Duration = Duration::from_secs(90);

macro_rules! dlog {
    ($inner:expr, $($a:tt)*) => {
        if std::env::var_os("EASYTALK_DEBUG").is_some() {
            eprintln!("[{}] {}", $inner.me.short(), format!($($a)*));
        }
    };
}

type BoxErr = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone, Debug)]
pub struct HelloInfo {
    pub name: String,
    pub avatar: Option<Vec<u8>>,
    pub port: u16,
    pub addrs: Vec<String>,
}

pub enum NetCmd {
    SetProfile { name: String, avatar: Option<Vec<u8>> },
    /// Whom we actively dial (with addresses) and whom we additionally keep connected.
    SetContacts { dial: Vec<(PeerId, Vec<String>)>, keep: Vec<PeerId> },
    DialNow(PeerId, Vec<String>),
    Send(PeerId, Wire),
    Disconnect(PeerId),
    /// Active call: our audio packets go to these participants.
    SetCall(Option<(u64, Vec<PeerId>)>),
    AudioFrame(Vec<u8>),
    /// Search for a short code (on the LAN and through friends).
    Find { query: u64, code: u64 },
    /// Send a file to `peer` (after they accepted the offer).
    SendFile { peer: PeerId, file_id: u64, source: FileSource },
    /// We accept an offered file and store it here.
    ReceiveFile { peer: PeerId, file_id: u64, size: u64, dest: FileDest },
    /// Abort a running transfer (in either direction) without a notification.
    CancelFile { peer: PeerId, file_id: u64 },
    /// Own screen sharing: frames go to these viewers.
    SetScreenViewers(Option<(u64, Vec<PeerId>)>),
    ScreenFrame(Vec<u8>),
    Shutdown,
}

#[derive(Clone)]
pub enum FileSource {
    Path(PathBuf),
    Memory(Arc<Vec<u8>>),
}

pub enum FileDest {
    /// Target file; data is written to "<target>.part" and renamed only after the verified end.
    Path(PathBuf),
    /// In memory (images shown in the chat).
    Memory,
}

pub enum NetEvent {
    Listening { port: u16 },
    OwnAddrs(Vec<String>),
    /// `via`: the connection runs through this mutual friend (otherwise direct).
    Connected { peer: PeerId, hello: HelloInfo, observed: Option<String>, via: Option<PeerId> },
    Disconnected { peer: PeerId },
    Message { peer: PeerId, msg: Wire },
    Status(String),
    /// Answer to a code search.
    Found { query: u64, id: PeerId, name: String, addrs: Vec<String> },
    /// Someone logged in with OUR key – the identity has been copied.
    IdentityConflict,
    FileProgress { peer: PeerId, file_id: u64, outgoing: bool, bytes: u64 },
    /// Transfer finished. Incoming into memory: `Ok(Some(data))`.
    FileFinished { peer: PeerId, file_id: u64, outgoing: bool, result: Result<Option<Vec<u8>>, String> },
}

#[derive(Clone)]
pub struct NetConfig {
    pub port: u16,
    pub upnp: bool,
    pub lan: bool,
    pub extra_addr: String,
    /// Relay connections between our own friends.
    pub relay: bool,
    /// Can be found by the short code.
    pub findable: bool,
}

pub type Wake = Arc<dyn Fn() + Send + Sync>;

struct Conn {
    id: u64,
    initiator: PeerId,
    via: Option<PeerId>,
    q: Queues,
    kill: Arc<Notify>,
    since: Instant,
}

/// Sending side of a connection's queues (ordered by priority).
#[derive(Clone)]
struct Queues {
    ctrl: mpsc::Sender<Vec<u8>>,
    audio: mpsc::Sender<Vec<u8>>,
    video: mpsc::Sender<Vec<u8>>,
    bulk: mpsc::Sender<Vec<u8>>,
}

struct QueueRx {
    ctrl: mpsc::Receiver<Vec<u8>>,
    audio: mpsc::Receiver<Vec<u8>>,
    video: mpsc::Receiver<Vec<u8>>,
    bulk: mpsc::Receiver<Vec<u8>>,
}

fn queues() -> (Queues, QueueRx) {
    let (ctrl, ctrl_rx) = mpsc::channel(CTRL_QUEUE);
    let (audio, audio_rx) = mpsc::channel(AUDIO_QUEUE);
    let (video, video_rx) = mpsc::channel(VIDEO_QUEUE);
    let (bulk, bulk_rx) = mpsc::channel(BULK_QUEUE);
    (Queues { ctrl, audio, video, bulk }, QueueRx { ctrl: ctrl_rx, audio: audio_rx, video: video_rx, bulk: bulk_rx })
}

/// Incoming file that we accepted.
struct IncomingFile {
    size: u64,
    received: u64,
    hasher: Sha256,
    sink: Sink,
    last_progress: Instant,
}

enum Sink {
    File { writer: std::io::BufWriter<std::fs::File>, part: PathBuf, dest: PathBuf },
    Memory(Vec<u8>),
}

struct HelloState {
    name: String,
    avatar: Option<Vec<u8>>,
    port: u16,
    addrs: Vec<String>,
}

enum Internal {
    /// LAN beacon: ID, address, findable by code?
    LanSeen(PeerId, SocketAddr, bool),
    External(IpAddr),
    DialDone(PeerId),
    /// A friend sees us under this (public) address.
    Reflexive(SocketAddr),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role {
    Initiator,
    Responder,
    /// Simultaneous connect (hole punching): both sides called
    /// `connect`; the Noise roles are decided by the IDs.
    Simultaneous,
}

struct Inner {
    me: PeerId,
    private: [u8; 32],
    events: std::sync::mpsc::Sender<NetEvent>,
    wake: Wake,
    peers: Mutex<HashMap<PeerId, Conn>>,
    hello: Mutex<HelloState>,
    audio: Arc<AudioShared>,
    call: Mutex<Option<(u64, HashSet<PeerId>)>>,
    audio_seq: AtomicU32,
    conn_counter: AtomicU64,
    internal: mpsc::UnboundedSender<Internal>,
    listen_port: AtomicU16,
    relay_enabled: bool,
    /// Friends, group members and open requests.
    allowed: Mutex<HashSet<PeerId>>,
    /// We relay: circuit ID -> (side A, side B).
    relays: Mutex<HashMap<u64, (PeerId, PeerId)>>,
    /// We are an endpoint: (relay, circuit ID) -> incoming bytes.
    circuits: Mutex<HashMap<(PeerId, u64), mpsc::Sender<Vec<u8>>>>,
    punching: Mutex<HashSet<PeerId>>,
    conflict_reported: Mutex<Option<Instant>>,
    findable: bool,
    /// Running code searches: query -> (from whom, searched code, time).
    /// `None` = our own search.
    finds: Mutex<HashMap<u64, (Option<PeerId>, u64, Instant)>>,
    screen: Arc<ScreenShared>,
    /// Own screen sharing: (call, viewers).
    screen_out: Mutex<Option<(u64, HashSet<PeerId>)>>,
    screen_seq: AtomicU32,
    incoming_files: Mutex<HashMap<(PeerId, u64), IncomingFile>>,
    /// Running outgoing transfers -> cancel switch.
    outgoing_files: Mutex<HashMap<(PeerId, u64), Arc<AtomicBool>>>,
}

impl Inner {
    fn emit(&self, ev: NetEvent) {
        let _ = self.events.send(ev);
        (self.wake)();
    }

    fn send_to(&self, peer: &PeerId, msg: &Wire) -> bool {
        match self.peers.lock().unwrap().get(peer) {
            Some(c) => match c.q.ctrl.try_send(encode(msg)) {
                Ok(()) => true,
                Err(TrySendError::Full(_)) => {
                    // the other side no longer reads – disconnect instead of buffering without limit
                    c.kill.notify_one();
                    false
                }
                Err(TrySendError::Closed(_)) => false,
            },
            None => false,
        }
    }

    /// Queue for bulk data (files, relaying) of a connection.
    fn bulk_of(&self, peer: &PeerId) -> Option<(u64, mpsc::Sender<Vec<u8>>)> {
        self.peers.lock().unwrap().get(peer).map(|c| (c.id, c.q.bulk.clone()))
    }

    fn is_direct(&self, peer: &PeerId) -> bool {
        self.peers.lock().unwrap().get(peer).map(|c| c.via.is_none()).unwrap_or(false)
    }

    fn own_addrs(&self) -> Vec<String> {
        self.hello.lock().unwrap().addrs.clone()
    }
}

fn encode(msg: &Wire) -> Vec<u8> {
    postcard::to_allocvec(msg).expect("serialize")
}

/// Starts the network in its own thread with a Tokio runtime.
#[allow(clippy::too_many_arguments)]
pub fn start(
    identity: &Identity,
    cfg: NetConfig,
    name: String,
    avatar: Option<Vec<u8>>,
    audio: Arc<AudioShared>,
    screen: Arc<ScreenShared>,
    events: std::sync::mpsc::Sender<NetEvent>,
    wake: Wake,
) -> mpsc::UnboundedSender<NetCmd> {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (int_tx, int_rx) = mpsc::unbounded_channel();
    let inner = Arc::new(Inner {
        me: identity.id,
        private: identity.private,
        events,
        wake,
        peers: Mutex::new(HashMap::new()),
        hello: Mutex::new(HelloState { name, avatar, port: cfg.port, addrs: Vec::new() }),
        audio,
        call: Mutex::new(None),
        audio_seq: AtomicU32::new(0),
        conn_counter: AtomicU64::new(1),
        internal: int_tx,
        listen_port: AtomicU16::new(0),
        relay_enabled: cfg.relay,
        allowed: Mutex::new(HashSet::new()),
        relays: Mutex::new(HashMap::new()),
        circuits: Mutex::new(HashMap::new()),
        punching: Mutex::new(HashSet::new()),
        conflict_reported: Mutex::new(None),
        findable: cfg.findable,
        finds: Mutex::new(HashMap::new()),
        screen,
        screen_out: Mutex::new(None),
        screen_seq: AtomicU32::new(0),
        incoming_files: Mutex::new(HashMap::new()),
        outgoing_files: Mutex::new(HashMap::new()),
    });
    std::thread::Builder::new()
        .name("net".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("tokio runtime");
            rt.block_on(run(inner, cfg, cmd_rx, int_rx));
            rt.shutdown_timeout(Duration::from_millis(500));
        })
        .expect("net thread");
    cmd_tx
}

struct Contact {
    addrs: Vec<String>,
    next_try: Instant,
    backoff: Duration,
    relay_next: Instant,
    relay_backoff: Duration,
}

impl Contact {
    fn new(addrs: Vec<String>, now: Instant) -> Self {
        // Without a known address search through friends right away, otherwise try direct first.
        let relay_delay = if addrs.is_empty() { Duration::ZERO } else { Duration::from_secs(6) };
        Self {
            addrs,
            next_try: now,
            backoff: Duration::from_secs(5),
            relay_next: now + relay_delay,
            relay_backoff: Duration::from_secs(8),
        }
    }
}

async fn run(
    inner: Arc<Inner>,
    cfg: NetConfig,
    mut cmd_rx: mpsc::UnboundedReceiver<NetCmd>,
    mut int_rx: mpsc::UnboundedReceiver<Internal>,
) {
    let (listener, port) = match bind_listener(cfg.port) {
        Some(x) => x,
        None => {
            inner.emit(NetEvent::Status(
                tr!(
                    "Port konnte nicht geöffnet werden. Eingehende Verbindungen sind nicht möglich.",
                    "Could not open a port. Incoming connections are not possible."
                )
                .into(),
            ));
            // keep running anyway: outgoing connections work
            let l = TcpListener::bind(("127.0.0.1", 0)).await.expect("loopback bind");
            (l, 0)
        }
    };
    inner.listen_port.store(port, Ordering::Relaxed);
    inner.hello.lock().unwrap().port = port;
    inner.emit(NetEvent::Listening { port });

    // incoming connections
    {
        let inner = inner.clone();
        tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, addr)) => {
                        let _ = stream.set_nodelay(true);
                        tokio::spawn(handle_conn(inner.clone(), stream, Role::Responder, None, Some(addr), None));
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
                }
            }
        });
    }
    if cfg.lan && port != 0 {
        tokio::spawn(lan_task(inner.clone(), port));
    }
    if cfg.upnp && port != 0 {
        tokio::spawn(upnp_task(inner.clone(), port));
    }

    let mut external: Option<IpAddr> = None;
    // public addresses under which friends see us (newest first)
    let mut reflexive: Vec<(SocketAddr, Instant)> = Vec::new();
    let refresh = |external: Option<IpAddr>, reflexive: &[(SocketAddr, Instant)]| {
        let refl: Vec<SocketAddr> = reflexive.iter().map(|(a, _)| *a).collect();
        let addrs = own_addrs(port, external, &cfg.extra_addr, &refl);
        inner.hello.lock().unwrap().addrs = addrs.clone();
        inner.emit(NetEvent::OwnAddrs(addrs));
    };
    refresh(external, &reflexive);

    let mut contacts: HashMap<PeerId, Contact> = HashMap::new();
    let mut keep: HashSet<PeerId> = HashSet::new();
    let mut lan_addrs: HashMap<PeerId, SocketAddr> = HashMap::new();
    let mut lan_findable: HashSet<PeerId> = HashSet::new();
    let mut dialing: HashSet<PeerId> = HashSet::new();
    let mut last_direct: HashSet<PeerId> = HashSet::new();
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    let mut addr_tick = tokio::time::interval(Duration::from_secs(120));

    loop {
        tokio::select! {
            cmd = cmd_rx.recv() => {
                let Some(cmd) = cmd else { break };
                match cmd {
                    NetCmd::Shutdown => break,
                    NetCmd::SetProfile { name, avatar } => {
                        {
                            let mut h = inner.hello.lock().unwrap();
                            h.name = name.clone();
                            h.avatar = avatar.clone();
                        }
                        let bytes = encode(&Wire::Profile { name, avatar });
                        for c in inner.peers.lock().unwrap().values() {
                            let _ = c.q.ctrl.try_send(bytes.clone());
                        }
                    }
                    NetCmd::SetContacts { dial, keep: k } => {
                        let now = Instant::now();
                        let mut next = HashMap::new();
                        for (id, addrs) in dial {
                            let c = match contacts.remove(&id) {
                                Some(c) => Contact { addrs, ..c },
                                None => Contact::new(addrs, now),
                            };
                            next.insert(id, c);
                        }
                        contacts = next;
                        keep = k.into_iter().collect();
                        let mut allowed = inner.allowed.lock().unwrap();
                        *allowed = contacts.keys().chain(keep.iter()).copied().collect();
                    }
                    NetCmd::DialNow(id, addrs) => {
                        let direct = inner.is_direct(&id);
                        if !direct && !dialing.contains(&id) && id != inner.me {
                            let mut all = addrs;
                            if let Some(c) = contacts.get_mut(&id) {
                                crate::util::merge_addrs(&mut all, c.addrs.clone());
                                c.next_try = Instant::now() + c.backoff;
                                c.relay_next = Instant::now();
                            }
                            if let Some(a) = lan_addrs.get(&id) {
                                all.insert(0, a.to_string());
                            }
                            if !all.is_empty() {
                                dialing.insert(id);
                                tokio::spawn(dial(inner.clone(), id, all));
                            }
                        }
                    }
                    NetCmd::Send(id, msg) => {
                        inner.send_to(&id, &msg);
                    }
                    NetCmd::Disconnect(id) => {
                        let removed = inner.peers.lock().unwrap().remove(&id);
                        if let Some(c) = removed {
                            c.kill.notify_one();
                            cleanup_peer(&inner, &id);
                            inner.audio.remove_peer(&id);
                            inner.emit(NetEvent::Disconnected { peer: id });
                        }
                    }
                    NetCmd::Find { query, code } => {
                        inner.finds.lock().unwrap().insert(query, (None, code, Instant::now()));
                        // look on the local network directly
                        for (id, addr) in &lan_addrs {
                            if lan_findable.contains(id) && id.code_bits() == code {
                                inner.emit(NetEvent::Found { query, id: *id, name: String::new(), addrs: vec![addr.to_string()] });
                            }
                        }
                        // and ask all directly connected friends
                        let direct: Vec<PeerId> = inner.peers.lock().unwrap().iter().filter(|(_, c)| c.via.is_none()).map(|(id, _)| *id).collect();
                        for p in direct {
                            inner.send_to(&p, &Wire::Find { query, code, ttl: FIND_TTL });
                        }
                    }
                    NetCmd::SetCall(call) => {
                        *inner.call.lock().unwrap() = call.map(|(id, v)| (id, v.into_iter().collect()));
                    }
                    NetCmd::AudioFrame(data) => {
                        let call = inner.call.lock().unwrap().clone();
                        if let Some((call_id, members)) = call {
                            let seq = inner.audio_seq.fetch_add(1, Ordering::Relaxed);
                            let bytes = encode(&Wire::Audio { call_id, seq, data });
                            let peers = inner.peers.lock().unwrap();
                            for m in &members {
                                if let Some(c) = peers.get(m) {
                                    // when congested, rather drop packets than build up latency
                                    let _ = c.q.audio.try_send(bytes.clone());
                                }
                            }
                        }
                    }
                    NetCmd::SetScreenViewers(v) => {
                        *inner.screen_out.lock().unwrap() = v.map(|(id, list)| (id, list.into_iter().collect()));
                    }
                    NetCmd::ScreenFrame(jpeg) => {
                        let out = inner.screen_out.lock().unwrap().clone();
                        if let Some((call_id, viewers)) = out {
                            if jpeg.len() <= MAX_SCREEN_FRAME && !viewers.is_empty() {
                                let seq = inner.screen_seq.fetch_add(1, Ordering::Relaxed);
                                let bytes = encode(&Wire::ScreenFrame { call_id, seq, jpeg });
                                let peers = inner.peers.lock().unwrap();
                                for v in &viewers {
                                    if let Some(c) = peers.get(v) {
                                        // Link full? Then skip this frame (adapts to the bandwidth).
                                        let _ = c.q.video.try_send(bytes.clone());
                                    }
                                }
                            }
                        }
                    }
                    NetCmd::SendFile { peer, file_id, source } => {
                        let cancel = Arc::new(AtomicBool::new(false));
                        let prev = inner.outgoing_files.lock().unwrap().insert((peer, file_id), cancel.clone());
                        if let Some(p) = prev {
                            p.store(true, Ordering::Relaxed);
                        }
                        tokio::spawn(send_file(inner.clone(), peer, file_id, source, cancel));
                    }
                    NetCmd::ReceiveFile { peer, file_id, size, dest } => {
                        match open_incoming(size, dest) {
                            Ok(f) => {
                                let old = inner.incoming_files.lock().unwrap().insert((peer, file_id), f);
                                if let Some(old) = old {
                                    discard_incoming(old);
                                }
                            }
                            Err(e) => inner.emit(NetEvent::FileFinished { peer, file_id, outgoing: false, result: Err(e) }),
                        }
                    }
                    NetCmd::CancelFile { peer, file_id } => {
                        if let Some(c) = inner.outgoing_files.lock().unwrap().remove(&(peer, file_id)) {
                            c.store(true, Ordering::Relaxed);
                        }
                        let f = inner.incoming_files.lock().unwrap().remove(&(peer, file_id));
                        if let Some(f) = f {
                            discard_incoming(f);
                        }
                    }
                }
            }
            Some(int) = int_rx.recv() => {
                match int {
                    Internal::DialDone(id) => { dialing.remove(&id); }
                    Internal::External(ip) => {
                        if external != Some(ip) {
                            external = Some(ip);
                            refresh(external, &reflexive);
                        }
                    }
                    Internal::Reflexive(addr) => {
                        let known = reflexive.first().map(|(a, _)| *a == addr).unwrap_or(false);
                        reflexive.retain(|(a, t)| *a != addr && t.elapsed() < Duration::from_secs(1800));
                        reflexive.insert(0, (addr, Instant::now()));
                        reflexive.truncate(3);
                        if !known {
                            refresh(external, &reflexive);
                        }
                    }
                    Internal::LanSeen(id, addr, findable) => {
                        let is_new = lan_addrs.insert(id, addr) != Some(addr);
                        if findable {
                            lan_findable.insert(id);
                        } else {
                            lan_findable.remove(&id);
                        }
                        let direct = inner.is_direct(&id);
                        if let Some(c) = contacts.get_mut(&id) {
                            if (is_new || Instant::now() >= c.next_try) && !direct && !dialing.contains(&id) {
                                c.next_try = Instant::now() + c.backoff;
                                let mut all = c.addrs.clone();
                                all.insert(0, addr.to_string());
                                dialing.insert(id);
                                tokio::spawn(dial(inner.clone(), id, all));
                            }
                        }
                    }
                }
            }
            _ = tick.tick() => {
                let now = Instant::now();
                let (direct, any): (HashSet<PeerId>, HashSet<PeerId>) = {
                    let peers = inner.peers.lock().unwrap();
                    (
                        peers.iter().filter(|(_, c)| c.via.is_none()).map(|(id, _)| *id).collect(),
                        peers.keys().copied().collect(),
                    )
                };
                // New direct contact? It could relay – search again right away.
                let new_via = direct.iter().any(|d| !last_direct.contains(d));
                last_direct = direct.clone();
                for (id, c) in contacts.iter_mut() {
                    if new_via && !any.contains(id) {
                        c.relay_next = now;
                        c.relay_backoff = Duration::from_secs(8);
                    }
                    if any.contains(id) {
                        c.relay_backoff = Duration::from_secs(8);
                        c.relay_next = now + Duration::from_secs(6);
                    }
                    if direct.contains(id) {
                        c.backoff = Duration::from_secs(5);
                        c.next_try = now + c.backoff;
                        continue;
                    }
                    // 1) dial directly
                    if !dialing.contains(id) && now >= c.next_try {
                        let mut addrs = c.addrs.clone();
                        if let Some(a) = lan_addrs.get(id) {
                            addrs.insert(0, a.to_string());
                        }
                        let jitter = Duration::from_millis(rand::random::<u64>() % 2000);
                        c.next_try = now + c.backoff + jitter;
                        // a relayed connection is already running: try less often
                        let max = if any.contains(id) { 120 } else { 30 };
                        c.backoff = (c.backoff * 2).min(Duration::from_secs(max));
                        if !addrs.is_empty() {
                            dialing.insert(*id);
                            tokio::spawn(dial(inner.clone(), *id, addrs));
                        }
                    }
                    // 2) search through mutual friends
                    let vias: Vec<PeerId> = direct.iter().filter(|v| *v != id).copied().take(16).collect();
                    if !any.contains(id) && now >= c.relay_next && !vias.is_empty() {
                        c.relay_next = now + c.relay_backoff;
                        c.relay_backoff = (c.relay_backoff * 2).min(Duration::from_secs(120));
                        for v in vias {
                            request_relay(&inner, v, *id);
                        }
                    }
                }
                inner.finds.lock().unwrap().retain(|_, (_, _, t)| t.elapsed() < Duration::from_secs(60));
                // disconnect strangers (no friends, no request) after a short time
                let stale: Vec<PeerId> = {
                    let mut peers = inner.peers.lock().unwrap();
                    let ids: Vec<PeerId> = peers
                        .iter()
                        .filter(|(id, c)| !contacts.contains_key(id) && !keep.contains(id) && c.since.elapsed() > STRANGER_GRACE)
                        .map(|(id, _)| *id)
                        .collect();
                    for id in &ids {
                        if let Some(c) = peers.remove(id) {
                            c.kill.notify_one();
                        }
                    }
                    ids
                };
                for id in stale {
                    cleanup_peer(&inner, &id);
                    inner.emit(NetEvent::Disconnected { peer: id });
                }
            }
            _ = addr_tick.tick() => refresh(external, &reflexive),
        }
    }

    // Shutdown: close all connections cleanly
    let conns: Vec<Conn> = inner.peers.lock().unwrap().drain().map(|(_, c)| c).collect();
    for c in &conns {
        c.kill.notify_one();
    }
    drop(conns);
    tokio::time::sleep(Duration::from_millis(150)).await;
}

fn bind_listener(port: u16) -> Option<(TcpListener, u16)> {
    let candidates = (0..20u16).filter_map(|i| port.checked_add(i)).chain(std::iter::once(0));
    for p in candidates {
        let std_listener = bind_dual_stack(p).or_else(|_| std::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, p)));
        if let Ok(l) = std_listener {
            if l.set_nonblocking(true).is_err() {
                continue;
            }
            let actual = l.local_addr().map(|a| a.port()).unwrap_or(p);
            if let Ok(l) = TcpListener::from_std(l) {
                return Some((l, actual));
            }
        }
    }
    None
}

fn bind_dual_stack(port: u16) -> io::Result<std::net::TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
    s.set_only_v6(false)?;
    // On Linux, outgoing connections from the same port (hole punching) need
    // SO_REUSEPORT on both sockets. On Windows SO_REUSEADDR on the outgoing socket is
    // enough – on the listener it would allow "stealing" the port.
    #[cfg(unix)]
    {
        s.set_reuse_address(true)?;
        #[cfg(not(any(target_os = "solaris", target_os = "illumos")))]
        s.set_reuse_port(true)?;
    }
    s.bind(&SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)).into())?;
    s.listen(128)?;
    Ok(s.into())
}

/// Is the address reachable from the internet (not a private/local address)?
fn is_public(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || (o[0] == 100 && (o[1] & 0xc0) == 64)) // carrier-grade NAT
        }
        IpAddr::V6(v6) => (v6.segments()[0] & 0xe000) == 0x2000,
    }
}

/// Kind of an own IPv6 address, as reported by the operating system.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum V6Kind {
    /// Stable address: stays the same as long as the network prefix does.
    Stable,
    /// Temporary privacy address: replaced about once a day.
    Temporary,
    /// Deprecated or not yet usable: about to disappear.
    Unusable,
}

/// Global IPv6 addresses, best first: stable ones before temporary ones
/// (a friend code with only temporary addresses stops working after a day),
/// deprecated ones are left out. Unknown kinds keep their place in between.
fn order_v6(addrs: Vec<Ipv6Addr>, kinds: &HashMap<Ipv6Addr, V6Kind>) -> Vec<Ipv6Addr> {
    let mut ranked: Vec<(u8, Ipv6Addr)> = addrs
        .into_iter()
        .filter_map(|ip| match kinds.get(&ip) {
            Some(V6Kind::Stable) => Some((0, ip)),
            None => Some((1, ip)),
            Some(V6Kind::Temporary) => Some((2, ip)),
            Some(V6Kind::Unusable) => None,
        })
        .collect();
    ranked.sort_by_key(|(r, _)| *r);
    ranked.into_iter().map(|(_, ip)| ip).collect()
}

#[cfg(windows)]
fn v6_kinds() -> HashMap<Ipv6Addr, V6Kind> {
    use windows_sys::Win32::Foundation::ERROR_BUFFER_OVERFLOW;
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_FRIENDLY_NAME, GAA_FLAG_SKIP_MULTICAST,
        IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::Networking::WinSock::{IpDadStatePreferred, IpSuffixOriginRandom, AF_INET6, SOCKADDR_IN6};
    let mut out = HashMap::new();
    let mut size: u32 = 32 * 1024;
    for _ in 0..3 {
        // u64 elements: the structures need 8-byte alignment
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let first = buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER | GAA_FLAG_SKIP_FRIENDLY_NAME;
        // SAFETY: the buffer is `size` bytes large and suitably aligned.
        let r = unsafe { GetAdaptersAddresses(AF_INET6 as u32, flags, std::ptr::null(), first, &mut size) };
        if r == ERROR_BUFFER_OVERFLOW {
            continue;
        }
        if r != 0 {
            break;
        }
        // SAFETY: on success the buffer holds linked lists written by Windows that
        // only point into the buffer itself, which lives until the end of this block.
        unsafe {
            let mut a = first;
            while !a.is_null() {
                let mut u = (*a).FirstUnicastAddress;
                while !u.is_null() {
                    let sa = (*u).Address.lpSockaddr;
                    if !sa.is_null() && (*sa).sa_family == AF_INET6 {
                        let sin6 = &*(sa as *const SOCKADDR_IN6);
                        let ip = Ipv6Addr::from(sin6.sin6_addr.u.Byte);
                        let kind = if (*u).DadState != IpDadStatePreferred {
                            V6Kind::Unusable
                        } else if (*u).SuffixOrigin == IpSuffixOriginRandom {
                            V6Kind::Temporary
                        } else {
                            V6Kind::Stable
                        };
                        out.insert(ip, kind);
                    }
                    u = (*u).Next;
                }
                a = (*a).Next;
            }
        }
        break;
    }
    out
}

#[cfg(target_os = "linux")]
fn v6_kinds() -> HashMap<Ipv6Addr, V6Kind> {
    std::fs::read_to_string("/proc/net/if_inet6").map(|t| parse_if_inet6(&t)).unwrap_or_default()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn v6_kinds() -> HashMap<Ipv6Addr, V6Kind> {
    HashMap::new()
}

/// Parses /proc/net/if_inet6 ("address ifindex prefixlen scope flags name").
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
fn parse_if_inet6(text: &str) -> HashMap<Ipv6Addr, V6Kind> {
    const TEMPORARY: u32 = 0x01;
    const DADFAILED: u32 = 0x08;
    const DEPRECATED: u32 = 0x20;
    const TENTATIVE: u32 = 0x40;
    let mut out = HashMap::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 5 || f[0].len() != 32 {
            continue;
        }
        let (Ok(bits), Ok(flags)) = (u128::from_str_radix(f[0], 16), u32::from_str_radix(f[4], 16)) else { continue };
        let kind = if flags & (DADFAILED | DEPRECATED | TENTATIVE) != 0 {
            V6Kind::Unusable
        } else if flags & TEMPORARY != 0 {
            V6Kind::Temporary
        } else {
            V6Kind::Stable
        };
        out.insert(Ipv6Addr::from(bits), kind);
    }
    out
}

/// Own addresses, most useful first (friend codes only carry the first few):
/// manual address, UPnP IP, global IPv6, public addresses seen by friends, LAN IPs.
fn own_addrs(port: u16, external: Option<IpAddr>, extra: &str, reflexive: &[SocketAddr]) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    let extra = extra.trim();
    if !extra.is_empty() {
        if extra.parse::<SocketAddr>().is_ok() || (!extra.contains('[') && extra.matches(':').count() == 1) {
            v.push(extra.to_string());
        } else if let Ok(ip) = extra.parse::<IpAddr>() {
            v.push(SocketAddr::new(ip, port).to_string());
        } else {
            v.push(format!("{extra}:{port}"));
        }
    }
    if port == 0 {
        return v;
    }
    if let Some(ip) = external {
        v.push(SocketAddr::new(ip, port).to_string());
    }
    let mut v4 = Vec::new();
    let mut v6 = Vec::new();
    if let Ok(ifs) = if_addrs::get_if_addrs() {
        for i in ifs {
            if i.is_loopback() {
                continue;
            }
            match i.ip() {
                IpAddr::V4(ip) if !ip.is_link_local() && !ip.is_unspecified() => v4.push(SocketAddr::new(ip.into(), port).to_string()),
                IpAddr::V6(ip) if (ip.segments()[0] & 0xe000) == 0x2000 => v6.push(ip),
                _ => {}
            }
        }
    }
    if !v6.is_empty() {
        for ip in order_v6(v6, &v6_kinds()).into_iter().take(2) {
            v.push(SocketAddr::new(ip.into(), port).to_string());
        }
    }
    for r in reflexive {
        v.push(r.to_string());
        // with port forwarding/UPnP our own port is usually open as well
        v.push(SocketAddr::new(r.ip(), port).to_string());
    }
    v.extend(v4);
    let mut seen = HashSet::new();
    v.retain(|a| seen.insert(a.clone()));
    v.truncate(10);
    v
}

/// Resolves "host:port" or "ip:port".
async fn resolve(addrs: &[String]) -> Vec<SocketAddr> {
    let mut out = Vec::new();
    for a in addrs.iter().take(12) {
        if let Ok(sa) = a.parse::<SocketAddr>() {
            out.push(sa);
        } else if let Ok(Ok(found)) = tokio::time::timeout(Duration::from_secs(3), tokio::net::lookup_host(a.as_str())).await {
            out.extend(found.take(2));
        }
    }
    let mut seen = HashSet::new();
    out.retain(|a| seen.insert(*a));
    out
}

/// TCP socket that connects from our own listening port. This keeps the mapping
/// on the router (NAT) the same for all connections – a prerequisite for hole punching.
fn bound_socket(target: &SocketAddr, port: u16) -> io::Result<TcpSocket> {
    let s = if target.is_ipv4() { TcpSocket::new_v4()? } else { TcpSocket::new_v6()? };
    s.set_reuseaddr(true)?;
    #[cfg(all(unix, not(any(target_os = "solaris", target_os = "illumos"))))]
    s.set_reuseport(true)?;
    let local: SocketAddr = if target.is_ipv4() {
        (Ipv4Addr::UNSPECIFIED, port).into()
    } else {
        (Ipv6Addr::UNSPECIFIED, port).into()
    };
    s.bind(local)?;
    Ok(s)
}

async fn connect_from_port(target: SocketAddr, port: u16, wait: Duration) -> Option<TcpStream> {
    let s = bound_socket(&target, port).ok()?;
    tokio::time::timeout(wait, s.connect(target)).await.ok()?.ok()
}

/// How long an outgoing attempt waits for an answer. Attempts to public addresses
/// wait longer: our SYN opens our own router's firewall for the other side, and
/// if the other side dials us meanwhile (e.g. both added each other's invitation),
/// the two attempts meet (TCP simultaneous open) even when both routers block
/// incoming connections – as with most IPv6 home routers.
fn dial_wait(target: &SocketAddr) -> Duration {
    if is_public(&target.ip()) {
        Duration::from_secs(12)
    } else {
        Duration::from_secs(4)
    }
}

/// Prefers connecting from our own port, otherwise from any port.
async fn connect_any(target: SocketAddr, port: u16) -> Option<TcpStream> {
    let wait = dial_wait(&target);
    if port != 0 {
        let s = bound_socket(&target, port).ok();
        if let Some(s) = s {
            match tokio::time::timeout(wait, s.connect(target)).await {
                Ok(Ok(stream)) => return Some(stream),
                Err(_) => return None, // no answer – a second attempt won't help
                Ok(Err(_)) => {}      // e.g. address in use (TIME_WAIT) – retry without a fixed port
            }
        }
    }
    tokio::time::timeout(wait, TcpStream::connect(target)).await.ok()?.ok()
}

async fn dial(inner: Arc<Inner>, peer: PeerId, addrs: Vec<String>) {
    let targets = resolve(&addrs).await;
    let port = inner.listen_port.load(Ordering::Relaxed);
    let mut set = tokio::task::JoinSet::new();
    for t in targets.into_iter().take(10) {
        set.spawn(connect_any(t, port));
    }
    let mut stream = None;
    while let Some(r) = set.join_next().await {
        if let Ok(Some(s)) = r {
            stream = Some(s);
            break;
        }
    }
    set.abort_all();
    let _ = inner.internal.send(Internal::DialDone(peer));
    if let Some(s) = stream {
        let _ = s.set_nodelay(true);
        let remote = s.peer_addr().ok();
        // The other side may have dialed us at the same moment (simultaneous open):
        // then both send the first handshake message, and the roles are sorted out.
        handle_conn(inner, s, Role::Simultaneous, Some(peer), remote, None).await;
    }
}

// ------------------------------------------------------------ relaying through friends

/// Asks `via` to connect us with `target`.
fn request_relay(inner: &Arc<Inner>, via: PeerId, target: PeerId) {
    let circuit: u64 = rand::random();
    let (tx, rx) = mpsc::channel(CIRCUIT_QUEUE);
    // Register first, then ask: answers must not get lost.
    inner.circuits.lock().unwrap().insert((via, circuit), tx);
    if !inner.send_to(&via, &Wire::RelayConnect { circuit, target }) {
        inner.circuits.lock().unwrap().remove(&(via, circuit));
        return;
    }
    open_circuit(inner, via, circuit, rx, Role::Initiator, target);
}

/// Starts a Noise session over a relay circuit.
fn open_circuit(
    inner: &Arc<Inner>,
    via: PeerId,
    circuit: u64,
    rx: mpsc::Receiver<Vec<u8>>,
    role: Role,
    expected: PeerId,
) {
    let (app, net) = tokio::io::duplex(64 * 1024);
    tokio::spawn(circuit_pump(inner.clone(), via, circuit, net, rx));
    tokio::spawn(handle_conn(inner.clone(), app, role, Some(expected), None, Some(via)));
}

/// Moves the bytes of a circuit between the virtual stream and the relay.
async fn circuit_pump(
    inner: Arc<Inner>,
    via: PeerId,
    circuit: u64,
    net: tokio::io::DuplexStream,
    mut rx: mpsc::Receiver<Vec<u8>>,
) {
    let (mut rd, mut wr) = tokio::io::split(net);
    let mut buf = vec![0u8; 32 * 1024];
    loop {
        tokio::select! {
            r = rd.read(&mut buf) => match r {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    // through the relay's bulk queue – waits while it is full
                    let Some((_, bulk)) = inner.bulk_of(&via) else { break };
                    let msg = encode(&Wire::RelayData { circuit, data: buf[..n].to_vec() });
                    if !matches!(tokio::time::timeout(STALL_TIMEOUT, bulk.send(msg)).await, Ok(Ok(()))) {
                        break;
                    }
                }
            },
            m = rx.recv() => match m {
                Some(d) => {
                    if wr.write_all(&d).await.is_err() {
                        break;
                    }
                }
                None => break,
            },
        }
    }
    let ours = inner.circuits.lock().unwrap().remove(&(via, circuit)).is_some();
    if ours {
        inner.send_to(&via, &Wire::RelayClose { circuit });
    }
}

/// Handles relay messages. `peer` is the direct sender, `conn_via`
/// tells whether this connection itself is relayed.
fn on_relay_msg(inner: &Arc<Inner>, peer: PeerId, conn_via: Option<PeerId>, msg: Wire) {
    match msg {
        Wire::RelayConnect { circuit, target } => {
            dlog!(inner, "RelayConnect from {} to {}", peer.short(), target.short());
            let ok = inner.relay_enabled
                && conn_via.is_none()
                && target != peer
                && target != inner.me
                && {
                    let allowed = inner.allowed.lock().unwrap();
                    allowed.contains(&peer) && allowed.contains(&target)
                }
                && inner.is_direct(&target)
                && {
                    let mut relays = inner.relays.lock().unwrap();
                    if relays.len() < MAX_RELAYS && !relays.contains_key(&circuit) {
                        relays.insert(circuit, (peer, target));
                        true
                    } else {
                        false
                    }
                };
            if ok {
                if !inner.send_to(&target, &Wire::RelayIncoming { circuit, from: peer }) {
                    inner.relays.lock().unwrap().remove(&circuit);
                    inner.send_to(&peer, &Wire::RelayClose { circuit });
                }
            } else {
                inner.send_to(&peer, &Wire::RelayClose { circuit });
            }
        }
        Wire::RelayIncoming { circuit, from } => {
            dlog!(inner, "RelayIncoming from {} via {}", from.short(), peer.short());
            let ok = conn_via.is_none() && from != inner.me && inner.allowed.lock().unwrap().contains(&from) && !inner.is_direct(&from);
            if ok {
                let (tx, rx) = mpsc::channel(CIRCUIT_QUEUE);
                inner.circuits.lock().unwrap().insert((peer, circuit), tx);
                open_circuit(inner, peer, circuit, rx, Role::Responder, from);
            } else {
                inner.send_to(&peer, &Wire::RelayClose { circuit });
            }
        }
        // RelayData is handled asynchronously in `relay_data` (with throttling).
        Wire::RelayClose { circuit } => {
            // as an endpoint: drop the sender -> the virtual stream ends
            inner.circuits.lock().unwrap().remove(&(peer, circuit));
            let ends = {
                let mut relays = inner.relays.lock().unwrap();
                match relays.get(&circuit) {
                    Some((a, b)) if *a == peer || *b == peer => relays.remove(&circuit),
                    _ => None,
                }
            };
            if let Some((a, b)) = ends {
                let other = if a == peer { b } else { a };
                inner.send_to(&other, &Wire::RelayClose { circuit });
            }
        }
        _ => {}
    }
}

/// Delivers relayed bytes. If the other side is too slow, reading from this
/// connection waits (TCP then throttles the sender) – nothing is buffered without limit.
async fn relay_data(inner: &Arc<Inner>, peer: PeerId, circuit: u64, data: Vec<u8>) {
    let endpoint = inner.circuits.lock().unwrap().get(&(peer, circuit)).cloned();
    if let Some(tx) = endpoint {
        if !matches!(tokio::time::timeout(STALL_TIMEOUT, tx.send(data)).await, Ok(Ok(()))) {
            inner.circuits.lock().unwrap().remove(&(peer, circuit));
            inner.send_to(&peer, &Wire::RelayClose { circuit });
        }
        return;
    }
    let other = inner.relays.lock().unwrap().get(&circuit).and_then(|(a, b)| {
        if *a == peer {
            Some(*b)
        } else if *b == peer {
            Some(*a)
        } else {
            None
        }
    });
    let Some(o) = other else { return };
    let sent = match inner.bulk_of(&o) {
        Some((_, bulk)) => {
            let msg = encode(&Wire::RelayData { circuit, data });
            matches!(tokio::time::timeout(STALL_TIMEOUT, bulk.send(msg)).await, Ok(Ok(())))
        }
        None => false,
    };
    if !sent {
        inner.relays.lock().unwrap().remove(&circuit);
        inner.send_to(&peer, &Wire::RelayClose { circuit });
        inner.send_to(&o, &Wire::RelayClose { circuit });
    }
}

/// Cleans up circuits and file transfers when the connection to `peer` ends.
fn cleanup_peer(inner: &Inner, peer: &PeerId) {
    let stopped: Vec<u64> = {
        let mut out = inner.outgoing_files.lock().unwrap();
        let ids: Vec<(PeerId, u64)> = out.keys().filter(|(p, _)| p == peer).copied().collect();
        ids.into_iter()
            .filter_map(|k| {
                out.remove(&k).map(|c| {
                    c.store(true, Ordering::Relaxed);
                    k.1
                })
            })
            .collect()
    };
    let aborted: Vec<(u64, IncomingFile)> = {
        let mut inc = inner.incoming_files.lock().unwrap();
        let ids: Vec<(PeerId, u64)> = inc.keys().filter(|(p, _)| p == peer).copied().collect();
        ids.into_iter().filter_map(|k| inc.remove(&k).map(|f| (k.1, f))).collect()
    };
    let lost = tr!("Verbindung getrennt", "Connection lost");
    for file_id in stopped {
        inner.emit(NetEvent::FileFinished { peer: *peer, file_id, outgoing: true, result: Err(lost.into()) });
    }
    for (file_id, f) in aborted {
        discard_incoming(f);
        inner.emit(NetEvent::FileFinished { peer: *peer, file_id, outgoing: false, result: Err(lost.into()) });
    }
    inner.circuits.lock().unwrap().retain(|(via, _), _| via != peer);
    let closed: Vec<(u64, PeerId)> = {
        let mut relays = inner.relays.lock().unwrap();
        let ids: Vec<u64> = relays.iter().filter(|(_, (a, b))| a == peer || b == peer).map(|(c, _)| *c).collect();
        ids.into_iter()
            .filter_map(|c| relays.remove(&c).map(|(a, b)| (c, if a == *peer { b } else { a })))
            .collect()
    };
    for (circuit, other) in closed {
        inner.send_to(&other, &Wire::RelayClose { circuit });
    }
}

// ------------------------------------------------------------ files

/// Sends a file to `peer`. Only reported if the transfer was not cancelled
/// or replaced by a new one before.
async fn send_file(inner: Arc<Inner>, peer: PeerId, file_id: u64, source: FileSource, cancel: Arc<AtomicBool>) {
    let result = send_file_data(&inner, peer, file_id, source, &cancel).await;
    let mine = {
        let mut out = inner.outgoing_files.lock().unwrap();
        match out.get(&(peer, file_id)) {
            Some(c) if Arc::ptr_eq(c, &cancel) => {
                out.remove(&(peer, file_id));
                true
            }
            _ => false,
        }
    };
    if mine && !cancel.load(Ordering::Relaxed) {
        inner.emit(NetEvent::FileFinished { peer, file_id, outgoing: true, result: result.map(|_| None) });
    }
}

async fn send_file_data(inner: &Arc<Inner>, peer: PeerId, file_id: u64, source: FileSource, cancel: &AtomicBool) -> Result<(), String> {
    let interrupted = || tr!("Übertragung unterbrochen", "Transfer interrupted").to_string();
    let (_, bulk) = inner.bulk_of(&peer).ok_or_else(interrupted)?;
    let mut hasher = Sha256::new();
    let mut offset = 0u64;
    let mut last = Instant::now();
    let mut reader: Option<tokio::fs::File> = None;
    let mut buf = vec![0u8; FILE_CHUNK];
    if let FileSource::Path(p) = &source {
        reader = Some(
            tokio::fs::File::open(p).await.map_err(|e| trf!("Datei konnte nicht gelesen werden: {e}", "Could not read the file: {e}"))?,
        );
    }
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(tr!("Abgebrochen", "Cancelled").into());
        }
        let chunk: Vec<u8> = match (&source, reader.as_mut()) {
            (FileSource::Memory(bytes), _) => {
                let start = (offset as usize).min(bytes.len());
                bytes[start..(start + FILE_CHUNK).min(bytes.len())].to_vec()
            }
            (FileSource::Path(_), Some(f)) => {
                // fill the buffer as far as possible (read may return less)
                let mut n = 0;
                while n < FILE_CHUNK {
                    let r = f.read(&mut buf[n..]).await.map_err(|e| trf!("Datei konnte nicht gelesen werden: {e}", "Could not read the file: {e}"))?;
                    if r == 0 {
                        break;
                    }
                    n += r;
                }
                buf[..n].to_vec()
            }
            (FileSource::Path(_), None) => Vec::new(),
        };
        if chunk.is_empty() {
            break;
        }
        if offset + chunk.len() as u64 > MAX_FILE_SIZE {
            return Err(tr!("Datei ist zu groß", "File is too large").into());
        }
        hasher.update(&chunk);
        let len = chunk.len() as u64;
        let msg = encode(&Wire::FileChunk { file_id, offset, data: chunk });
        if !matches!(tokio::time::timeout(STALL_TIMEOUT, bulk.send(msg)).await, Ok(Ok(()))) {
            return Err(interrupted());
        }
        offset += len;
        if last.elapsed() >= PROGRESS_EVERY {
            last = Instant::now();
            inner.emit(NetEvent::FileProgress { peer, file_id, outgoing: true, bytes: offset });
        }
    }
    let sha256: [u8; 32] = hasher.finalize().into();
    let msg = encode(&Wire::FileDone { file_id, sha256 });
    if !matches!(tokio::time::timeout(STALL_TIMEOUT, bulk.send(msg)).await, Ok(Ok(()))) {
        return Err(interrupted());
    }
    inner.emit(NetEvent::FileProgress { peer, file_id, outgoing: true, bytes: offset });
    Ok(())
}

fn part_path(dest: &std::path::Path) -> PathBuf {
    let mut s = dest.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

fn open_incoming(size: u64, dest: FileDest) -> Result<IncomingFile, String> {
    if size > MAX_FILE_SIZE {
        return Err(tr!("Datei ist zu groß", "File is too large").into());
    }
    let sink = match dest {
        FileDest::Memory => {
            if size > IMAGE_AUTO_MAX {
                return Err(tr!("Bild ist zu groß", "Image is too large").into());
            }
            Sink::Memory(Vec::with_capacity(size as usize))
        }
        FileDest::Path(dest) => {
            let part = part_path(&dest);
            let f = std::fs::File::create(&part).map_err(|e| trf!("Datei konnte nicht angelegt werden: {e}", "Could not create the file: {e}"))?;
            Sink::File { writer: std::io::BufWriter::with_capacity(256 * 1024, f), part, dest }
        }
    };
    Ok(IncomingFile { size, received: 0, hasher: Sha256::new(), sink, last_progress: Instant::now() })
}

/// Discard an incomplete file (delete the partial file).
fn discard_incoming(f: IncomingFile) {
    if let Sink::File { writer, part, .. } = f.sink {
        drop(writer);
        let _ = std::fs::remove_file(part);
    }
}

fn on_file_chunk(inner: &Arc<Inner>, peer: PeerId, file_id: u64, offset: u64, data: Vec<u8>) {
    use std::io::Write;
    let mut map = inner.incoming_files.lock().unwrap();
    // only accepted files from this sender; everything else is ignored
    let Some(f) = map.get_mut(&(peer, file_id)) else { return };
    let in_order = offset == f.received && f.received + data.len() as u64 <= f.size;
    let written = in_order
        && match &mut f.sink {
            Sink::File { writer, .. } => writer.write_all(&data).is_ok(),
            Sink::Memory(v) => {
                v.extend_from_slice(&data);
                true
            }
        };
    if !written {
        let f = map.remove(&(peer, file_id)).expect("present");
        drop(map);
        discard_incoming(f);
        inner.send_to(&peer, &Wire::FileCancel { file_id });
        let reason = if in_order {
            tr!("Datei konnte nicht gespeichert werden (Speicherplatz?)", "Could not save the file (disk space?)")
        } else {
            tr!("Übertragung fehlerhaft", "Transfer was corrupted")
        };
        inner.emit(NetEvent::FileFinished { peer, file_id, outgoing: false, result: Err(reason.into()) });
        return;
    }
    f.hasher.update(&data);
    f.received += data.len() as u64;
    if f.last_progress.elapsed() >= PROGRESS_EVERY {
        f.last_progress = Instant::now();
        let bytes = f.received;
        drop(map);
        inner.emit(NetEvent::FileProgress { peer, file_id, outgoing: false, bytes });
    }
}

fn on_file_done(inner: &Arc<Inner>, peer: PeerId, file_id: u64, sha256: [u8; 32]) {
    let Some(f) = inner.incoming_files.lock().unwrap().remove(&(peer, file_id)) else { return };
    let digest: [u8; 32] = f.hasher.clone().finalize().into();
    if f.received != f.size || digest != sha256 {
        discard_incoming(f);
        let reason = tr!("Datei unvollständig oder beschädigt", "File incomplete or corrupted");
        inner.emit(NetEvent::FileFinished { peer, file_id, outgoing: false, result: Err(reason.into()) });
        return;
    }
    let result = match f.sink {
        Sink::Memory(v) => Ok(Some(v)),
        Sink::File { writer, part, dest } => {
            let saved = writer
                .into_inner()
                .map_err(|e| e.into_error())
                .and_then(|file| file.sync_all())
                .and_then(|_| std::fs::rename(&part, &dest));
            match saved {
                Ok(()) => Ok(None),
                Err(e) => {
                    let _ = std::fs::remove_file(&part);
                    Err(trf!("Datei konnte nicht gespeichert werden: {e}", "Could not save the file: {e}"))
                }
            }
        }
    };
    inner.emit(NetEvent::FileFinished { peer, file_id, outgoing: false, result });
}

// ------------------------------------------------------------ short code search

fn on_find(inner: &Arc<Inner>, from: PeerId, query: u64, code: u64, ttl: u8) {
    {
        let mut finds = inner.finds.lock().unwrap();
        if finds.contains_key(&query) || finds.len() >= MAX_FINDS {
            return; // already seen (loop in the friend network) or too many
        }
        finds.insert(query, (Some(from), code, Instant::now()));
    }
    if code == inner.me.code_bits() {
        // It's us: only answer if we want to be findable.
        if inner.findable {
            let (name, addrs) = {
                let h = inner.hello.lock().unwrap();
                (h.name.clone(), h.addrs.clone())
            };
            inner.send_to(&from, &Wire::Found { query, id: inner.me, name, addrs });
        }
        return;
    }
    if ttl == 0 {
        return;
    }
    // pass it on – to directly connected contacts except the sender
    let next: Vec<PeerId> = inner
        .peers
        .lock()
        .unwrap()
        .iter()
        .filter(|(id, c)| c.via.is_none() && **id != from)
        .map(|(id, _)| *id)
        .collect();
    for p in next {
        inner.send_to(&p, &Wire::Find { query, code, ttl: ttl - 1 });
    }
}

fn on_found(inner: &Arc<Inner>, query: u64, id: PeerId, name: String, addrs: Vec<String>) {
    let Some((back, code, _)) = inner.finds.lock().unwrap().get(&query).copied() else { return };
    // The answer must really match the searched code.
    if id.code_bits() != code {
        return;
    }
    let addrs: Vec<String> = addrs.into_iter().take(12).collect();
    match back {
        Some(prev) => {
            inner.send_to(&prev, &Wire::Found { query, id, name, addrs });
        }
        None => inner.emit(NetEvent::Found { query, id, name: crate::util::clean_name(&name), addrs }),
    }
}

// ------------------------------------------------------------ hole punching

/// Separate (non-async) function so that `handle_conn` doesn't contain itself as a type.
fn spawn_punch(inner: &Arc<Inner>, peer: PeerId, addrs: Vec<String>) {
    tokio::spawn(punch(inner.clone(), peer, addrs));
}

/// Tries for several seconds to build a direct connection simultaneously
/// with the other side.
async fn punch(inner: Arc<Inner>, peer: PeerId, addrs: Vec<String>) {
    let port = inner.listen_port.load(Ordering::Relaxed);
    if port == 0 || !inner.punching.lock().unwrap().insert(peer) {
        return;
    }
    let targets = resolve(&addrs).await;
    for _round in 0..8 {
        if inner.is_direct(&peer) || targets.is_empty() {
            break;
        }
        let mut set = tokio::task::JoinSet::new();
        for t in targets.iter().take(8) {
            // from our own port (opens the NAT hole) …
            set.spawn(connect_from_port(*t, port, Duration::from_millis(2500)));
            // … and normally, in case the other side is reachable anyway
            let t = *t;
            set.spawn(async move { tokio::time::timeout(Duration::from_millis(2500), TcpStream::connect(t)).await.ok()?.ok() });
        }
        let mut stream = None;
        while let Some(r) = set.join_next().await {
            if let Ok(Some(s)) = r {
                stream = Some(s);
                break;
            }
        }
        set.abort_all();
        if let Some(s) = stream {
            let _ = s.set_nodelay(true);
            let remote = s.peer_addr().ok();
            let inner2 = inner.clone();
            dlog!(inner, "punch connected {:?}", remote);
            tokio::spawn(handle_conn(inner2, s, Role::Simultaneous, Some(peer), remote, None));
            tokio::time::sleep(Duration::from_secs(2)).await;
        } else {
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
    }
    inner.punching.lock().unwrap().remove(&peer);
}

// ------------------------------------------------------------ connection

async fn handle_conn<S>(inner: Arc<Inner>, mut stream: S, role: Role, expected: Option<PeerId>, remote: Option<SocketAddr>, via: Option<PeerId>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (peer, transport, we_initiated) = match tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake(&inner, &mut stream, role, expected)).await {
        Ok(Ok(x)) => x,
        _ => return,
    };
    if peer == inner.me {
        // Someone owns our private key.
        let mut last = inner.conflict_reported.lock().unwrap();
        if last.map(|t| t.elapsed() > Duration::from_secs(600)).unwrap_or(true) {
            *last = Some(Instant::now());
            inner.emit(NetEvent::IdentityConflict);
        }
        return;
    }
    if expected.map(|e| e != peer).unwrap_or(false) {
        return;
    }
    let transport = Arc::new(transport);
    let mut wn = 0u64;
    let mut rn = 0u64;
    let mut writer_codec = Codec::new();
    let mut reader_codec = Codec::new();
    let remote = remote.map(|a| SocketAddr::new(a.ip().to_canonical(), a.port()));

    // exchange Hello
    let hello_msg = {
        let h = inner.hello.lock().unwrap();
        Wire::Hello {
            version: PROTOCOL_VERSION,
            name: h.name.clone(),
            avatar: h.avatar.clone(),
            port: h.port,
            addrs: h.addrs.clone(),
            seen: remote.map(|a| a.to_string()),
        }
    };
    if writer_codec.send(&mut stream, &transport, &mut wn, &encode(&hello_msg)).await.is_err() {
        return;
    }
    let (hello, seen) = match tokio::time::timeout(HANDSHAKE_TIMEOUT, reader_codec.recv(&mut stream, &transport, &mut rn)).await {
        Ok(Ok(bytes)) => match postcard::from_bytes::<Wire>(&bytes) {
            Ok(Wire::Hello { name, avatar, port, addrs, seen, .. }) => (
                HelloInfo {
                    name: crate::util::clean_name(&name),
                    avatar: avatar.filter(|a| a.len() <= 200_000),
                    port,
                    addrs: addrs.into_iter().take(16).collect(),
                },
                seen,
            ),
            _ => return,
        },
        _ => return,
    };
    if via.is_none() {
        if let Some(addr) = seen.and_then(|s| s.parse::<SocketAddr>().ok()) {
            let addr = SocketAddr::new(addr.ip().to_canonical(), addr.port());
            if is_public(&addr.ip()) {
                let _ = inner.internal.send(Internal::Reflexive(addr));
            }
        }
    }

    // Register (with rules for duplicate connections)
    let conn_id = inner.conn_counter.fetch_add(1, Ordering::Relaxed);
    let initiator_id = if we_initiated { inner.me } else { peer };
    // The local copy of the senders keeps the writer open – even for a connection
    // rejected as a duplicate, during its short drain period.
    let (q, q_rx) = queues();
    let kill = Arc::new(Notify::new());
    let registered = {
        let mut peers = inner.peers.lock().unwrap();
        let mut keep_old = false;
        if let Some(old) = peers.get(&peer) {
            let (old_direct, new_direct) = (old.via.is_none(), via.is_none());
            keep_old = if old_direct != new_direct {
                // direct beats relayed
                old_direct
            } else {
                let preferred = inner.me.min(peer);
                old.since.elapsed() < COLLISION_WINDOW && old.initiator == preferred && initiator_id != preferred
            };
            dlog!(inner, "duplicate {} via={:?} keep_old={}", peer.short(), via.map(|v| v.short()), keep_old);
            if !keep_old {
                old.kill.notify_one();
            }
        }
        if !keep_old {
            peers.insert(
                peer,
                Conn {
                    id: conn_id,
                    initiator: initiator_id,
                    via,
                    q: q.clone(),
                    kill: kill.clone(),
                    since: Instant::now(),
                },
            );
        }
        !keep_old
    };
    if registered {
        let observed = remote.map(|a| SocketAddr::new(a.ip(), hello.port).to_string());
        dlog!(inner, "connected {} via={:?} init={} conn={}", peer.short(), via.map(|v| v.short()), we_initiated, conn_id);
        inner.emit(NetEvent::Connected { peer, hello, observed, via });
    }

    // Connected through a friend: regularly try to become direct.
    if registered && via.is_some() && inner.me < peer {
        let inner = inner.clone();
        tokio::spawn(async move {
            loop {
                let still = inner.peers.lock().unwrap().get(&peer).map(|c| c.id == conn_id).unwrap_or(false);
                if !still {
                    break;
                }
                inner.send_to(&peer, &Wire::Punch { addrs: inner.own_addrs(), reply: false });
                tokio::time::sleep(PUNCH_EVERY).await;
            }
        });
    }

    let (mut rd, wr) = tokio::io::split(stream);
    let writer = tokio::spawn(writer_loop(wr, transport.clone(), wn, writer_codec, q_rx));

    // Reading. If the connection is replaced or dropped (`kill`), we keep reading
    // for a short while: messages that are in flight don't get lost
    // (e.g. when switching from "via a friend" to "direct").
    // A rejected duplicate connection is only read briefly: the other side may
    // have used it before it also decided on the other one.
    let mut retire_at: Option<Instant> = if registered { None } else { Some(Instant::now() + Duration::from_secs(5)) };
    loop {
        let res = match retire_at {
            Some(t) => {
                let left = t.saturating_duration_since(Instant::now());
                match tokio::time::timeout(left, reader_codec.recv(&mut rd, &transport, &mut rn)).await {
                    Ok(r) => Ok(r),
                    Err(_) => break,
                }
            }
            None => {
                let mut killed = false;
                let r = tokio::select! {
                    _ = kill.notified() => { killed = true; Ok(Err(io::Error::other("replaced"))) }
                    r = tokio::time::timeout(READ_TIMEOUT, reader_codec.recv(&mut rd, &transport, &mut rn)) => r,
                };
                if killed {
                    retire_at = Some(Instant::now() + Duration::from_secs(5));
                    continue;
                }
                r
            }
        };
        let bytes = match res {
            Ok(Ok(b)) => b,
            _ => break,
        };
        let msg: Wire = match postcard::from_bytes(&bytes) {
            Ok(m) => m,
            Err(_) => continue, // ignore unknown (newer) messages
        };
        match msg {
            Wire::Ping => {
                let _ = q.ctrl.try_send(encode(&Wire::Pong));
            }
            Wire::RelayData { circuit, data } => relay_data(&inner, peer, circuit, data).await,
            Wire::FileChunk { file_id, offset, data } => on_file_chunk(&inner, peer, file_id, offset, data),
            Wire::FileDone { file_id, sha256 } => on_file_done(&inner, peer, file_id, sha256),
            Wire::ScreenFrame { call_id, jpeg, .. } => {
                let ok = matches!(&*inner.call.lock().unwrap(), Some((id, m)) if *id == call_id && m.contains(&peer));
                if ok {
                    inner.screen.push_remote(peer, jpeg);
                }
            }
            Wire::Pong | Wire::Hello { .. } => {}
            Wire::Audio { call_id, data, .. } => {
                let ok = matches!(&*inner.call.lock().unwrap(), Some((id, m)) if *id == call_id && m.contains(&peer));
                if ok {
                    inner.audio.push_remote(peer, &data);
                }
            }
            m @ (Wire::RelayConnect { .. } | Wire::RelayIncoming { .. } | Wire::RelayClose { .. }) => {
                on_relay_msg(&inner, peer, via, m);
            }
            Wire::Find { query, code, ttl } => on_find(&inner, peer, query, code, ttl),
            Wire::Found { query, id, name, addrs } => on_found(&inner, query, id, name, addrs),
            Wire::Punch { addrs, reply } => {
                dlog!(inner, "Punch from {} reply={} addrs={:?}", peer.short(), reply, addrs);
                if via.is_some() {
                    if !reply {
                        let _ = q.ctrl.try_send(encode(&Wire::Punch { addrs: inner.own_addrs(), reply: true }));
                    }
                    let addrs: Vec<String> = addrs.into_iter().take(12).collect();
                    spawn_punch(&inner, peer, addrs);
                }
            }
            other => inner.emit(NetEvent::Message { peer, msg: other }),
        }
    }

    let removed = {
        let mut peers = inner.peers.lock().unwrap();
        if peers.get(&peer).map(|c| c.id) == Some(conn_id) {
            peers.remove(&peer);
            true
        } else {
            false
        }
    };
    // let the writer send pending messages for a moment
    drop(q);
    let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;
    dlog!(inner, "end {} conn={} removed={}", peer.short(), conn_id, removed);
    if removed {
        cleanup_peer(&inner, &peer);
        inner.audio.remove_peer(&peer);
        inner.emit(NetEvent::Disconnected { peer });
    }
}

async fn writer_loop<W: AsyncWrite + Unpin>(
    mut wr: W,
    t: Arc<StatelessTransportState>,
    mut nonce: u64,
    mut codec: Codec,
    mut rx: QueueRx,
) {
    let ping = encode(&Wire::Ping);
    let mut iv = tokio::time::interval(PING_EVERY);
    iv.tick().await;
    loop {
        // priority: control > voice > video > files/relaying
        let msg = tokio::select! {
            biased;
            m = rx.ctrl.recv() => match m { Some(m) => m, None => break },
            Some(m) = rx.audio.recv() => m,
            Some(m) = rx.video.recv() => m,
            Some(m) = rx.bulk.recv() => m,
            _ = iv.tick() => ping.clone(),
        };
        if codec.send(&mut wr, &t, &mut nonce, &msg).await.is_err() {
            break;
        }
    }
    let _ = wr.shutdown().await;
}

async fn read_raw<R: AsyncRead + Unpin>(r: &mut R) -> io::Result<Vec<u8>> {
    let len = r.read_u16().await? as usize;
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).await?;
    Ok(buf)
}

async fn write_raw<W: AsyncWrite + Unpin>(w: &mut W, data: &[u8]) -> io::Result<()> {
    let mut frame = Vec::with_capacity(data.len() + 2);
    frame.extend_from_slice(&(data.len() as u16).to_be_bytes());
    frame.extend_from_slice(data);
    w.write_all(&frame).await?;
    w.flush().await
}

/// Noise XX handshake. Afterwards both sides know each other's static key (= ID).
/// Also returns whether we had the Noise initiator role.
async fn handshake<S: AsyncRead + AsyncWrite + Unpin>(
    inner: &Inner,
    stream: &mut S,
    role: Role,
    expected: Option<PeerId>,
) -> Result<(PeerId, StatelessTransportState, bool), BoxErr> {
    let builder = || -> Result<snow::Builder<'_>, BoxErr> {
        Ok(snow::Builder::new(NOISE_PARAMS.parse()?).local_private_key(&inner.private).prologue(PROLOGUE))
    };
    let mut buf = vec![0u8; NOISE_MAX];
    let (hs, initiated) = match role {
        Role::Responder => {
            let mut hs = builder()?.build_responder()?;
            let m = read_raw(stream).await?; // <- e
            hs.read_message(&m, &mut buf)?;
            let n = hs.write_message(&[], &mut buf)?; // -> e, ee, s, es
            write_raw(stream, &buf[..n]).await?;
            let m = read_raw(stream).await?; // <- s, se
            hs.read_message(&m, &mut buf)?;
            (hs, false)
        }
        Role::Initiator | Role::Simultaneous => {
            let mut hs = builder()?.build_initiator()?;
            let n = hs.write_message(&[], &mut buf)?; // -> e
            write_raw(stream, &buf[..n]).await?;
            let mut m = read_raw(stream).await?;
            if role == Role::Simultaneous && m.len() == n {
                // Both connected at the same time and sent their "e".
                // Fixed rule: the smaller ID stays initiator.
                let other = expected.ok_or("other side unknown")?;
                if inner.me > other {
                    let mut rs = builder()?.build_responder()?;
                    rs.read_message(&m, &mut buf)?;
                    let n = rs.write_message(&[], &mut buf)?;
                    write_raw(stream, &buf[..n]).await?;
                    let m = read_raw(stream).await?;
                    rs.read_message(&m, &mut buf)?;
                    let peer = PeerId(rs.get_remote_static().ok_or("no key")?.try_into()?);
                    return Ok((peer, rs.into_stateless_transport_mode()?, false));
                }
                // we stay initiator: discard their "e", wait for the real answer
                m = read_raw(stream).await?;
            }
            hs.read_message(&m, &mut buf)?; // <- e, ee, s, es
            let n = hs.write_message(&[], &mut buf)?; // -> s, se
            write_raw(stream, &buf[..n]).await?;
            (hs, true)
        }
    };
    let rs = hs.get_remote_static().ok_or("no key")?;
    let peer = PeerId(rs.try_into()?);
    Ok((peer, hs.into_stateless_transport_mode()?, initiated))
}

/// Encrypts/decrypts application messages, split into Noise frames.
struct Codec {
    cipher: Vec<u8>,
    plain: Vec<u8>,
}

impl Codec {
    fn new() -> Self {
        Self { cipher: vec![0u8; NOISE_MAX], plain: vec![0u8; NOISE_MAX] }
    }

    async fn send<W: AsyncWrite + Unpin>(&mut self, w: &mut W, t: &StatelessTransportState, nonce: &mut u64, data: &[u8]) -> io::Result<()> {
        let mut frames = Vec::with_capacity(data.len() + 64);
        let mut chunks: Vec<&[u8]> = data.chunks(CHUNK).collect();
        if chunks.is_empty() {
            chunks.push(&[]);
        }
        let last = chunks.len() - 1;
        for (i, chunk) in chunks.into_iter().enumerate() {
            self.plain[0] = (i != last) as u8;
            self.plain[1..1 + chunk.len()].copy_from_slice(chunk);
            let n = t
                .write_message(*nonce, &self.plain[..1 + chunk.len()], &mut self.cipher)
                .map_err(|e| io::Error::other(e.to_string()))?;
            *nonce += 1;
            frames.extend_from_slice(&(n as u16).to_be_bytes());
            frames.extend_from_slice(&self.cipher[..n]);
        }
        w.write_all(&frames).await?;
        w.flush().await
    }

    async fn recv<R: AsyncRead + Unpin>(&mut self, r: &mut R, t: &StatelessTransportState, nonce: &mut u64) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            let len = r.read_u16().await? as usize;
            r.read_exact(&mut self.cipher[..len]).await?;
            let n = t
                .read_message(*nonce, &self.cipher[..len], &mut self.plain)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "decryption failed"))?;
            *nonce += 1;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "empty frame"));
            }
            out.extend_from_slice(&self.plain[1..n]);
            if out.len() > MAX_MESSAGE {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "message too large"));
            }
            if self.plain[0] == 0 {
                return Ok(out);
            }
        }
    }
}

// ------------------------------------------------------------ LAN & UPnP

fn make_lan_socket() -> io::Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    #[cfg(all(unix, not(target_os = "solaris"), not(target_os = "illumos")))]
    s.set_reuse_port(true)?;
    s.set_broadcast(true)?;
    s.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, LAN_PORT)).into())?;
    s.set_nonblocking(true)?;
    UdpSocket::from_std(s.into())
}

async fn lan_task(inner: Arc<Inner>, port: u16) {
    let sock = match make_lan_socket() {
        Ok(s) => s,
        Err(e) => {
            inner.emit(NetEvent::Status(trf!("LAN-Suche nicht verfügbar: {e}", "LAN discovery unavailable: {e}")));
            return;
        }
    };
    // beacon: magic, ID, port, flag "findable by code" – no name
    let mut beacon = LAN_MAGIC.to_vec();
    beacon.extend_from_slice(&inner.me.0);
    beacon.extend_from_slice(&port.to_be_bytes());
    beacon.push(inner.findable as u8);
    let mut iv = tokio::time::interval(Duration::from_secs(5));
    let mut buf = [0u8; 128];
    loop {
        tokio::select! {
            _ = iv.tick() => {
                let _ = sock.send_to(&beacon, (Ipv4Addr::BROADCAST, LAN_PORT)).await;
            }
            r = sock.recv_from(&mut buf) => {
                if let Ok((n, src)) = r {
                    if n >= 39 && &buf[..5] == LAN_MAGIC {
                        let mut id = [0u8; 32];
                        id.copy_from_slice(&buf[5..37]);
                        let p = u16::from_be_bytes([buf[37], buf[38]]);
                        let findable = n >= 40 && buf[39] & 1 == 1;
                        let id = PeerId(id);
                        if id != inner.me {
                            let _ = inner.internal.send(Internal::LanSeen(id, SocketAddr::new(src.ip(), p), findable));
                        }
                    }
                } else {
                    // e.g. WSAECONNRESET on Windows – ignore
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    }
}

async fn upnp_task(inner: Arc<Inner>, port: u16) {
    let mut reported = false;
    loop {
        let res = tokio::task::spawn_blocking(move || upnp_map(port)).await;
        match res {
            Ok(Ok(ip)) => {
                let _ = inner.internal.send(Internal::External(ip));
                if !reported {
                    inner.emit(NetEvent::Status(trf!(
                        "UPnP aktiv: Port {port} geöffnet (öffentliche IP {ip})",
                        "UPnP active: port {port} open (public IP {ip})"
                    )));
                    reported = true;
                }
            }
            Ok(Err(e)) => {
                if !reported {
                    inner.emit(NetEvent::Status(trf!(
                        "UPnP nicht verfügbar ({e})",
                        "UPnP unavailable ({e})"
                    )));
                    reported = true;
                }
            }
            Err(_) => {}
        }
        tokio::time::sleep(Duration::from_secs(20 * 60)).await;
    }
}

fn upnp_map(port: u16) -> Result<IpAddr, String> {
    use igd_next::{search_gateway, PortMappingProtocol, SearchOptions};
    let gw = search_gateway(SearchOptions { timeout: Some(Duration::from_secs(3)), ..Default::default() }).map_err(|e| e.to_string())?;
    let local_ip = {
        let s = std::net::UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
        s.connect(gw.addr).map_err(|e| e.to_string())?;
        s.local_addr().map_err(|e| e.to_string())?.ip()
    };
    gw.add_port(PortMappingProtocol::TCP, port, SocketAddr::new(local_ip, port), 3600, "EasyTalk")
        .map_err(|e| e.to_string())?;
    gw.get_external_ip().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::Receiver;

    fn node(port: u16) -> (Identity, mpsc::UnboundedSender<NetCmd>, Receiver<NetEvent>) {
        let id = Identity::generate();
        let (tx, rx) = std::sync::mpsc::channel();
        let cfg = NetConfig { port, upnp: false, lan: false, extra_addr: String::new(), relay: true, findable: true };
        let screen = crate::screen::ScreenShared::new(Arc::new(|| {}));
        let cmd = start(&id, cfg, format!("node{port}"), None, Arc::new(AudioShared::default()), screen, tx, Arc::new(|| {}));
        (id, cmd, rx)
    }

    #[track_caller]
    fn wait_for<T>(rx: &Receiver<NetEvent>, mut f: impl FnMut(&NetEvent) -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(25);
        while Instant::now() < deadline {
            if let Ok(ev) = rx.recv_timeout(Duration::from_millis(200)) {
                if let Some(v) = f(&ev) {
                    return v;
                }
            }
        }
        panic!("timeout");
    }

    #[track_caller]
    fn listening(rx: &Receiver<NetEvent>) -> u16 {
        wait_for(rx, |e| if let NetEvent::Listening { port } = e { Some(*port) } else { None })
    }

    #[test]
    fn two_nodes_connect_and_exchange_encrypted_messages() {
        let (a_id, a_cmd, a_rx) = node(48100);
        let (b_id, b_cmd, b_rx) = node(48200);
        let b_port = listening(&b_rx);

        // A knows B (e.g. from the friend code) and dials
        a_cmd.send(NetCmd::SetContacts { dial: vec![(b_id.id, vec![format!("127.0.0.1:{b_port}")])], keep: vec![] }).unwrap();
        a_cmd.send(NetCmd::DialNow(b_id.id, vec![format!("127.0.0.1:{b_port}")])).unwrap();

        let name = wait_for(&a_rx, |e| match e {
            NetEvent::Connected { peer, hello, .. } if *peer == b_id.id => Some(hello.name.clone()),
            _ => None,
        });
        assert_eq!(name, "node48200");
        let peer = wait_for(&b_rx, |e| match e {
            NetEvent::Connected { peer, .. } => Some(*peer),
            _ => None,
        });
        assert_eq!(peer, a_id.id, "B must authenticate A via the Noise key");

        a_cmd.send(NetCmd::Send(b_id.id, Wire::Chat { msg_id: 42, text: "Hello B".into() })).unwrap();
        let text = wait_for(&b_rx, |e| match e {
            NetEvent::Message { peer, msg: Wire::Chat { text, msg_id: 42 } } if *peer == a_id.id => Some(text.clone()),
            _ => None,
        });
        assert_eq!(text, "Hello B");

        // large message (several Noise frames)
        let big = vec![0xABu8; 150_000];
        a_cmd.send(NetCmd::SetProfile { name: "New".into(), avatar: Some(big.clone()) }).unwrap();
        let got = wait_for(&b_rx, |e| match e {
            NetEvent::Message { msg: Wire::Profile { avatar, name }, .. } if name == "New" => avatar.clone(),
            _ => None,
        });
        assert_eq!(got, big);

        // disconnect -> B sees "offline"
        a_cmd.send(NetCmd::Disconnect(b_id.id)).unwrap();
        a_cmd.send(NetCmd::SetContacts { dial: vec![], keep: vec![] }).unwrap();
        wait_for(&b_rx, |e| matches!(e, NetEvent::Disconnected { .. }).then_some(()));
        a_cmd.send(NetCmd::Shutdown).unwrap();
        b_cmd.send(NetCmd::Shutdown).unwrap();
    }

    #[test]
    fn wrong_expected_key_is_rejected() {
        let (_a_id, a_cmd, a_rx) = node(48300);
        let (_b_id, b_cmd, b_rx) = node(48400);
        let b_port = listening(&b_rx);
        // A expects a different identity at B's address (e.g. an attacker) -> no connection
        let fake = Identity::generate().id;
        a_cmd.send(NetCmd::SetContacts { dial: vec![(fake, vec![format!("127.0.0.1:{b_port}")])], keep: vec![] }).unwrap();
        a_cmd.send(NetCmd::DialNow(fake, vec![format!("127.0.0.1:{b_port}")])).unwrap();
        std::thread::sleep(Duration::from_secs(2));
        while let Ok(ev) = a_rx.try_recv() {
            assert!(!matches!(ev, NetEvent::Connected { .. }), "a connection to the wrong identity must not be established");
        }
        a_cmd.send(NetCmd::Shutdown).unwrap();
        b_cmd.send(NetCmd::Shutdown).unwrap();
    }

    /// A and B know no address of each other, but both are friends with C.
    /// C relays; afterwards A and B switch to direct via hole punching.
    #[test]
    fn friends_connect_through_mutual_friend_then_go_direct() {
        let (a_id, a_cmd, a_rx) = node(48500);
        let (b_id, b_cmd, b_rx) = node(48600);
        let (c_id, c_cmd, c_rx) = node(48700);
        let a_port = listening(&a_rx);
        let b_port = listening(&b_rx);
        listening(&c_rx);

        // C knows the addresses of A and B
        c_cmd
            .send(NetCmd::SetContacts {
                dial: vec![(a_id.id, vec![format!("127.0.0.1:{a_port}")]), (b_id.id, vec![format!("127.0.0.1:{b_port}")])],
                keep: vec![],
            })
            .unwrap();
        // A and B know each other, but without an address
        a_cmd.send(NetCmd::SetContacts { dial: vec![(c_id.id, vec![]), (b_id.id, vec![])], keep: vec![] }).unwrap();
        b_cmd.send(NetCmd::SetContacts { dial: vec![(c_id.id, vec![]), (a_id.id, vec![])], keep: vec![] }).unwrap();

        let via = wait_for(&a_rx, |e| match e {
            NetEvent::Connected { peer, via, .. } if *peer == b_id.id => Some(*via),
            _ => None,
        });
        assert_eq!(via, Some(c_id.id), "the first connection runs through the mutual friend");

        // message over the relayed (end-to-end encrypted) connection
        a_cmd.send(NetCmd::Send(b_id.id, Wire::Chat { msg_id: 7, text: "via C".into() })).unwrap();
        let text = wait_for(&b_rx, |e| match e {
            NetEvent::Message { peer, msg: Wire::Chat { text, msg_id: 7 } } if *peer == a_id.id => Some(text.clone()),
            _ => None,
        });
        assert_eq!(text, "via C");

        // hole punching: direct connection via the (local) addresses from the Hello
        wait_for(&a_rx, |e| match e {
            NetEvent::Connected { peer, via: None, .. } if *peer == b_id.id => Some(()),
            _ => None,
        });
        a_cmd.send(NetCmd::Send(b_id.id, Wire::Chat { msg_id: 8, text: "direct".into() })).unwrap();
        wait_for(&b_rx, |e| match e {
            NetEvent::Message { msg: Wire::Chat { msg_id: 8, .. }, .. } => Some(()),
            _ => None,
        });
        for c in [a_cmd, b_cmd, c_cmd] {
            c.send(NetCmd::Shutdown).unwrap();
        }
    }

    /// A only knows B's short code. A mutual friend C passes the search on,
    /// B answers itself with its ID and addresses.
    #[test]
    fn short_code_is_found_through_a_friend() {
        let (a_id, a_cmd, a_rx) = node(48800);
        let (b_id, b_cmd, b_rx) = node(48900);
        let (_c_id, c_cmd, c_rx) = node(49000);
        let a_port = listening(&a_rx);
        let b_port = listening(&b_rx);
        listening(&c_rx);
        c_cmd
            .send(NetCmd::SetContacts {
                dial: vec![(a_id.id, vec![format!("127.0.0.1:{a_port}")]), (b_id.id, vec![format!("127.0.0.1:{b_port}")])],
                keep: vec![],
            })
            .unwrap();
        // wait until C is connected to both
        wait_for(&a_rx, |e| matches!(e, NetEvent::Connected { .. }).then_some(()));
        wait_for(&b_rx, |e| matches!(e, NetEvent::Connected { .. }).then_some(()));

        let code = crate::identity::parse_short_code(&b_id.id.short_code()).unwrap();
        a_cmd.send(NetCmd::Find { query: 99, code }).unwrap();
        let (id, name) = wait_for(&a_rx, |e| match e {
            NetEvent::Found { query: 99, id, name, .. } => Some((*id, name.clone())),
            _ => None,
        });
        assert_eq!(id, b_id.id);
        assert_eq!(name, "node48900");
        for c in [a_cmd, b_cmd, c_cmd] {
            c.send(NetCmd::Shutdown).unwrap();
        }
    }

    /// Files: only accepted transfers are stored, the content is verified with
    /// SHA-256, a file on disk only appears after the end.
    #[test]
    fn files_are_transferred_verified_and_only_when_accepted() {
        let (a_id, a_cmd, a_rx) = node(49100);
        let (b_id, b_cmd, b_rx) = node(49200);
        let b_port = listening(&b_rx);
        a_cmd.send(NetCmd::SetContacts { dial: vec![(b_id.id, vec![format!("127.0.0.1:{b_port}")])], keep: vec![] }).unwrap();
        b_cmd.send(NetCmd::SetContacts { dial: vec![(a_id.id, vec![])], keep: vec![] }).unwrap();
        wait_for(&a_rx, |e| matches!(e, NetEvent::Connected { .. }).then_some(()));
        wait_for(&b_rx, |e| matches!(e, NetEvent::Connected { .. }).then_some(()));

        // 1) not accepted: B ignores the data, A still reports "sent"
        let data: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
        a_cmd.send(NetCmd::SendFile { peer: b_id.id, file_id: 1, source: FileSource::Memory(Arc::new(data.clone())) }).unwrap();
        wait_for(&a_rx, |e| match e {
            NetEvent::FileFinished { file_id: 1, outgoing: true, result, .. } => {
                let _: () = assert!(result.is_ok());
                Some(())
            },
            _ => None,
        });

        // 2) image into memory
        b_cmd.send(NetCmd::ReceiveFile { peer: a_id.id, file_id: 2, size: data.len() as u64, dest: FileDest::Memory }).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        a_cmd.send(NetCmd::SendFile { peer: b_id.id, file_id: 2, source: FileSource::Memory(Arc::new(data.clone())) }).unwrap();
        let got = wait_for(&b_rx, |e| match e {
            NetEvent::FileFinished { peer, file_id: 2, outgoing: false, result } if *peer == a_id.id => Some(result.clone()),
            _ => None,
        });
        assert_eq!(got.expect("received").expect("in memory"), data);

        // 3) file from disk to disk
        let dir = std::env::temp_dir().join(format!("easytalk-test-{}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("quelle.bin");
        let dst = dir.join("ziel.bin");
        let big: Vec<u8> = (0..2_500_000u32).map(|i| (i % 253) as u8).collect();
        std::fs::write(&src, &big).unwrap();
        b_cmd.send(NetCmd::ReceiveFile { peer: a_id.id, file_id: 3, size: big.len() as u64, dest: FileDest::Path(dst.clone()) }).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        a_cmd.send(NetCmd::SendFile { peer: b_id.id, file_id: 3, source: FileSource::Path(src.clone()) }).unwrap();
        let res = wait_for(&b_rx, |e| match e {
            NetEvent::FileFinished { file_id: 3, outgoing: false, result, .. } => Some(result.clone()),
            _ => None,
        });
        assert_eq!(res, Ok(None));
        assert_eq!(std::fs::read(&dst).unwrap(), big);
        assert!(!part_path(&dst).exists(), "partial file is gone");

        // 4) size doesn't match the announcement -> rejected, no file
        let dst2 = dir.join("falsch.bin");
        b_cmd.send(NetCmd::ReceiveFile { peer: a_id.id, file_id: 4, size: 10, dest: FileDest::Path(dst2.clone()) }).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        a_cmd.send(NetCmd::SendFile { peer: b_id.id, file_id: 4, source: FileSource::Memory(Arc::new(vec![1u8; 5000])) }).unwrap();
        let res = wait_for(&b_rx, |e| match e {
            NetEvent::FileFinished { file_id: 4, outgoing: false, result, .. } => Some(result.clone()),
            _ => None,
        });
        assert!(res.is_err());
        assert!(!dst2.exists() && !part_path(&dst2).exists());
        // B informed A about it
        wait_for(&a_rx, |e| matches!(e, NetEvent::Message { msg: Wire::FileCancel { file_id: 4 }, .. }).then_some(()));

        let _ = std::fs::remove_dir_all(&dir);
        a_cmd.send(NetCmd::Shutdown).unwrap();
        b_cmd.send(NetCmd::Shutdown).unwrap();
    }

    /// A control backlog (the other side doesn't read) must not fill the memory.
    #[test]
    fn ctrl_queue_is_bounded() {
        let (q, _rx) = queues();
        for _ in 0..CTRL_QUEUE {
            q.ctrl.try_send(vec![0u8; 8]).unwrap();
        }
        assert!(matches!(q.ctrl.try_send(vec![0u8; 8]), Err(TrySendError::Full(_))));
    }

    #[test]
    fn friend_code_prefers_stable_ipv6() {
        let stable: Ipv6Addr = "2a02:8109:8315:bf00:fb74:43b3:76b1:1d8e".parse().unwrap();
        let temp: Ipv6Addr = "2a02:8109:8315:bf00:edc3:74b:a3a3:eb7e".parse().unwrap();
        let old: Ipv6Addr = "2a02:8109:8315:bf00:1111:2222:3333:4444".parse().unwrap();
        let unknown: Ipv6Addr = "2a02:8109:8315:bf00::5".parse().unwrap();
        let kinds = HashMap::from([(stable, V6Kind::Stable), (temp, V6Kind::Temporary), (old, V6Kind::Unusable)]);
        // OS order: temporary first – the stable address must still come first
        assert_eq!(order_v6(vec![temp, old, unknown, stable], &kinds), vec![stable, unknown, temp]);
        // without any information the order stays as it is
        assert_eq!(order_v6(vec![temp, stable], &HashMap::new()), vec![temp, stable]);
    }

    /// Shows what this machine would put into its friend code:
    /// `cargo test print_own_addrs -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn print_own_addrs() {
        println!("kinds: {:?}", v6_kinds());
        println!("addrs: {:?}", own_addrs(47800, None, "", &[]));
    }

    #[test]
    fn if_inet6_flags_are_read() {
        let text = "\
2a0281098315bf00fb7443b376b11d8e 02 40 00 00     eth0
2a0281098315bf00edc3074ba3a3eb7e 02 40 00 01     eth0
2a0281098315bf001111222233334444 02 40 00 21     eth0
fe80000000000000fb7443b376b11d8e 02 40 20 80     eth0
garbage";
        let k = parse_if_inet6(text);
        assert_eq!(k.get(&"2a02:8109:8315:bf00:fb74:43b3:76b1:1d8e".parse().unwrap()), Some(&V6Kind::Stable));
        assert_eq!(k.get(&"2a02:8109:8315:bf00:edc3:74b:a3a3:eb7e".parse().unwrap()), Some(&V6Kind::Temporary));
        assert_eq!(k.get(&"2a02:8109:8315:bf00:1111:2222:3333:4444".parse().unwrap()), Some(&V6Kind::Unusable));
        assert_eq!(k.len(), 4);
    }

    #[test]
    fn public_addresses_come_before_lan_addresses() {
        let ext: IpAddr = "203.0.113.7".parse().unwrap();
        let refl: Vec<SocketAddr> = vec!["198.51.100.1:5000".parse().unwrap(), "198.51.100.2:6000".parse().unwrap()];
        let v = own_addrs(47800, Some(ext), "", &refl);
        assert_eq!(v[0], "203.0.113.7:47800");
        let first_private = v.iter().position(|a| !is_public(&a.parse::<SocketAddr>().unwrap().ip()));
        let last_public = v.iter().rposition(|a| is_public(&a.parse::<SocketAddr>().unwrap().ip()));
        if let (Some(p), Some(l)) = (first_private, last_public) {
            assert!(l < p, "public addresses must come first: {v:?}");
        }
    }

    /// Both sides connect simultaneously from their own port to the other's port
    /// (as in hole punching): exactly one valid session must result.
    #[test]
    fn simultaneous_open_handshake_resolves_roles() {
        let a = Identity::generate();
        let b = Identity::generate();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (tx, _rx) = std::sync::mpsc::channel();
            let mk = |id: &Identity| {
                let (itx, _irx) = mpsc::unbounded_channel();
                Arc::new(Inner {
                    me: id.id,
                    private: id.private,
                    events: tx.clone(),
                    wake: Arc::new(|| {}),
                    peers: Mutex::new(HashMap::new()),
                    hello: Mutex::new(HelloState { name: String::new(), avatar: None, port: 0, addrs: vec![] }),
                    audio: Arc::new(AudioShared::default()),
                    call: Mutex::new(None),
                    audio_seq: AtomicU32::new(0),
                    conn_counter: AtomicU64::new(1),
                    internal: itx,
                    listen_port: AtomicU16::new(0),
                    relay_enabled: false,
                    allowed: Mutex::new(HashSet::new()),
                    relays: Mutex::new(HashMap::new()),
                    circuits: Mutex::new(HashMap::new()),
                    punching: Mutex::new(HashSet::new()),
                    conflict_reported: Mutex::new(None),
                    findable: true,
                    finds: Mutex::new(HashMap::new()),
                    screen: crate::screen::ScreenShared::new(Arc::new(|| {})),
                    screen_out: Mutex::new(None),
                    screen_seq: AtomicU32::new(0),
                    incoming_files: Mutex::new(HashMap::new()),
                    outgoing_files: Mutex::new(HashMap::new()),
                })
            };
            let (ia, ib) = (mk(&a), mk(&b));
            // both sides send their "e" first – as in TCP simultaneous open
            let (mut sa, mut sb) = tokio::io::duplex(4096);
            let (ra, rb) = tokio::join!(
                handshake(&ia, &mut sa, Role::Simultaneous, Some(b.id)),
                handshake(&ib, &mut sb, Role::Simultaneous, Some(a.id)),
            );
            let (pa, _, init_a) = ra.expect("A");
            let (pb, _, init_b) = rb.expect("B");
            assert_eq!(pa, b.id);
            assert_eq!(pb, a.id);
            assert_ne!(init_a, init_b, "exactly one side is the initiator");
            assert_eq!(init_a, a.id < b.id);
        });
    }
}
