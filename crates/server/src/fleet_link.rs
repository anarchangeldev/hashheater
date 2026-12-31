//! Encrypted links to the other fleet machines, over WebSocket on the API
//! port (`/api/fleet/link`), opened with the fleet password.
//!
//! The machine with the lower id dials; the other answers. A link counts
//! only once the other side's first encrypted message (its hello) opened,
//! so a replayed handshake can't push a real link out. Each link has one
//! sending task, so the pieces of two messages never interleave.

use crate::link::{self, Inbox, Password, Session};
use futures_util::{stream::BoxStream, Sink, SinkExt, Stream, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::future::ready;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::error::Elapsed;
use tokio_tungstenite::tungstenite::{self, Message};

/// Both sides must agree on this, or the handshake fails.
pub const PROLOGUE: &[u8] = b"hashheater-fleet-link-1";
const STEP_TIMEOUT: Duration = Duration::from_secs(10);
const DIAL_EVERY: Duration = Duration::from_secs(10);
/// A keepalive when nothing else went out; a link with nothing received
/// for [`SILENT_AFTER`] is dropped, so a sleeping machine gets redialled.
const KEEPALIVE: Duration = Duration::from_secs(5);
const SILENT_AFTER: Duration = Duration::from_secs(20);
/// Frames waiting for the socket writer.
const QUEUE: usize = 64;
/// Bytes waiting to go out per link. Messages are never dropped while a
/// link is up (the sync relies on that): past this, the link is closed and
/// the redial starts over with a fresh greeting.
pub const MAX_PENDING: usize = 32 << 20;
/// Largest WebSocket frame and message accepted, both directions: one Noise
/// message and a little.
pub const MAX_WS: usize = link::MAX_MSG + 1024;

/// The first encrypted message each side sends.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hello {
    pub proto: u32,
    /// The machine's stable random id.
    pub id: String,
    /// Changes on every start (to notice a cloned profile).
    pub boot: String,
    pub name: String,
    pub version: String,
}

/// A link that is up.
#[derive(Debug, Clone, Serialize)]
pub struct LinkInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    /// Unix seconds it came up.
    pub since: f64,
    /// This machine dialled.
    pub outbound: bool,
}

struct Live {
    info: LinkInfo,
    boot: String,
    tx: mpsc::UnboundedSender<Vec<u8>>,
    /// Bytes queued and not yet sealed.
    pending: Arc<std::sync::atomic::AtomicUsize>,
    /// Bumped per link, so an old link's end doesn't remove its successor.
    serial: u64,
}

/// What a received message is handed to (the fleet sync).
pub type OnMessage = Arc<dyn Fn(&str, &[u8]) + Send + Sync>;
/// Told when a link to a machine came up, went or was replaced.
pub type OnLink = Arc<dyn Fn(&str) + Send + Sync>;

pub struct Hub {
    me: Hello,
    password_path: PathBuf,
    /// Held while the password changes: joining and starting a fleet can meet.
    changing: Mutex<()>,
    psk: RwLock<Option<[u8; 32]>>,
    links: Mutex<HashMap<String, Live>>,
    serial: std::sync::atomic::AtomicU64,
    /// Bumped (under the links lock) when the password changes, so a
    /// handshake made with the old one can't register afterwards.
    generation: std::sync::atomic::AtomicU64,
    on_message: RwLock<Option<OnMessage>>,
    on_link: RwLock<Option<OnLink>>,
}

impl Hub {
    pub fn new(id: String, name: String, password_path: PathBuf) -> Arc<Self> {
        let me = Hello {
            proto: 1,
            id,
            boot: format!("{:016x}", rand::random::<u64>()),
            name,
            version: hashheater_core::VERSION.into(),
        };
        let hub = Arc::new(Self {
            me,
            password_path,
            changing: Mutex::default(),
            psk: RwLock::new(None),
            links: Mutex::default(),
            serial: 0.into(),
            generation: 0.into(),
            on_message: RwLock::new(None),
            on_link: RwLock::new(None),
        });
        if let Ok(Some(p)) = Password::load(&hub.password_path) {
            hub.set_key(&p);
        }
        hub
    }

    pub fn id(&self) -> &str {
        &self.me.id
    }

    fn set_key(&self, p: &Password) {
        match p.key() {
            Ok(k) => {
                if let Ok(mut s) = self.psk.write() {
                    *s = Some(k);
                }
            }
            Err(e) => tracing::warn!("fleet password: {e}"),
        }
    }

    fn key(&self) -> Option<[u8; 32]> {
        self.psk.read().ok().and_then(|k| *k)
    }

    /// The key with its generation, read together (under the links lock).
    fn key_now(&self) -> Option<([u8; 32], u64)> {
        let _l = self.links.lock().ok()?;
        let g = self.generation.load(std::sync::atomic::Ordering::SeqCst);
        Some((self.key()?, g))
    }

    pub fn has_password(&self) -> bool {
        self.key().is_some()
    }

    /// The password, for showing on this machine only.
    pub fn password(&self) -> Option<Password> {
        Password::load(&self.password_path).ok().flatten()
    }

    /// Start a fleet (new password) or join one (given password). A machine
    /// in a fleet has to leave it first: the rooms, people and history of one
    /// fleet must not follow into another.
    pub fn use_password(&self, p: &Password) -> anyhow::Result<()> {
        let _changing = self.changing.lock().map_err(|_| anyhow::anyhow!("lock"))?;
        anyhow::ensure!(!self.has_password(), "this machine is in a fleet already; leave it first");
        let key = p.key()?;
        p.save(&self.password_path)?;
        self.reset(Some(key));

        Ok(())
    }

    /// Leave: no password, no links. `farewell` runs in between, while the
    /// links can still carry it.
    pub fn forget_password(&self, farewell: impl FnOnce()) -> anyhow::Result<()> {
        let _changing = self.changing.lock().map_err(|_| anyhow::anyhow!("lock"))?;
        match std::fs::remove_file(&self.password_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        farewell();
        self.reset(None);

        Ok(())
    }

    /// End every link (the fleet was turned off here). The password stays.
    pub fn close_links(&self) {
        self.reset(self.key());
    }

    /// Use `key` from now on and end every link made before.
    fn reset(&self, key: Option<[u8; 32]>) {
        let Ok(mut links) = self.links.lock() else { return };
        self.generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Ok(mut psk) = self.psk.write() {
            *psk = key;
        }
        let gone: Vec<String> = links.drain().map(|(id, _)| id).collect(); // ends their tasks
        drop(links);
        for id in gone {
            self.link_event(&id);
        }
    }

    pub fn links(&self) -> Vec<LinkInfo> {
        let mut v: Vec<LinkInfo> =
            self.links.lock().map(|l| l.values().map(|x| x.info.clone()).collect()).unwrap_or_default();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    pub fn is_linked(&self, id: &str) -> bool {
        self.links.lock().map(|l| l.contains_key(id)).unwrap_or(false)
    }

    pub fn set_on_link(&self, f: OnLink) {
        if let Ok(mut m) = self.on_link.write() {
            *m = Some(f);
        }
    }

    pub(crate) fn link_event(&self, id: &str) {
        let f = self.on_link.read().ok().and_then(|f| f.clone());
        if let Some(f) = f {
            f(id);
        }
    }

    /// Whether `serial` is still the live link to `id` (an old link's last
    /// messages must not arrive after its successor's).
    fn is_current(&self, id: &str, serial: u64) -> bool {
        self.links.lock().map(|l| l.get(id).is_some_and(|x| x.serial == serial)).unwrap_or(false)
    }

    pub fn set_on_message(&self, f: OnMessage) {
        if let Ok(mut m) = self.on_message.write() {
            *m = Some(f);
        }
    }

    /// Send to one linked machine; false if there is no link. If it has
    /// [`MAX_PENDING`] bytes waiting already, the link is closed instead of
    /// losing a message (it is redialled and starts over).
    pub fn send(&self, id: &str, msg: Vec<u8>) -> bool {
        use std::sync::atomic::Ordering;
        let Ok(mut l) = self.links.lock() else { return false };
        let Some(x) = l.get(id) else { return false };
        if x.pending.load(Ordering::SeqCst) + msg.len() > MAX_PENDING {
            tracing::warn!("fleet link to {}: too much waiting to go out, closing it", x.info.name);
            l.remove(id); // dropping the sender ends its task
            drop(l);
            self.link_event(id);
            return false;
        }
        x.pending.fetch_add(msg.len(), Ordering::SeqCst);
        x.tx.send(msg).is_ok()
    }

    fn check_hello(&self, h: &Hello) -> anyhow::Result<()> {
        anyhow::ensure!(h.proto == 1, "another link protocol ({})", h.proto);
        anyhow::ensure!(h.id != self.me.id, "a link to this very machine");
        anyhow::ensure!(!h.id.is_empty() && h.id.len() <= 64 && h.name.len() <= 100, "bad hello");
        Ok(())
    }

    /// Register a link once the hello opened; replaces an older one to the
    /// same machine. Refused if the password changed since the handshake
    /// began (`generation`), or while another start of the machine is linked:
    /// two copies of one profile would push each other out forever. Returns its serial and the outbound queue.
    #[allow(clippy::type_complexity)]
    fn register(
        &self,
        h: &Hello,
        outbound: bool,
        generation: u64,
    ) -> Option<(u64, mpsc::UnboundedReceiver<Vec<u8>>, Arc<std::sync::atomic::AtomicUsize>)> {
        let (tx, rx) = mpsc::unbounded_channel();
        let pending = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let serial = self.serial.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let info = LinkInfo {
            id: h.id.clone(),
            name: h.name.clone(),
            version: h.version.clone(),
            since: unix_now(),
            outbound,
        };
        if let Ok(mut l) = self.links.lock() {
            if self.generation.load(std::sync::atomic::Ordering::SeqCst) != generation {
                return None;
            }
            match l.get(&h.id) {
                // A silent link ends by itself, so one that is there is in use.
                Some(old) if old.boot != h.boot => {
                    tracing::warn!("fleet link to {} refused: linked already, under the id of {}. Restarted a moment ago, or a copy of its profile?", h.name, old.info.name);
                    return None;
                }
                Some(_) => tracing::info!("fleet link to {} replaced", h.name),
                None => tracing::info!("fleet link to {} is up", h.name),
            }
            l.insert(h.id.clone(), Live { info, boot: h.boot.clone(), tx, serial, pending: pending.clone() });
            drop(l);
            self.link_event(&h.id);
            return Some((serial, rx, pending));
        }
        None
    }

    fn unregister(&self, id: &str, serial: u64) {
        let removed = match self.links.lock() {
            Ok(mut l) if l.get(id).is_some_and(|x| x.serial == serial) => l.remove(id).is_some(),
            _ => false,
        };
        if removed {
            self.link_event(id);
        }
    }

    fn deliver(&self, from: &str, msg: &[u8]) {
        let f = self.on_message.read().ok().and_then(|f| f.clone());
        if let Some(f) = f {
            f(from, msg);
        }
    }
}

/// What a WebSocket library's message is to a link.
enum Got {
    Frame(Vec<u8>),
    /// Ping, pong, text: ignored.
    Other,
    Closed,
}

type Reader = BoxStream<'static, anyhow::Result<Vec<u8>>>;
type Writer = Pin<Box<dyn Sink<Vec<u8>, Error = anyhow::Error> + Send>>;

/// One side of a WebSocket as binary frames: a link's transport, and all of
/// an "ask to join" conversation.
pub(crate) struct Frames {
    reader: Reader,
    writer: Writer,
}

impl Frames {
    pub(crate) fn answering(ws: axum::extract::ws::WebSocket) -> Self {
        use axum::extract::ws::Message;
        let read = |m| match m {
            Message::Binary(b) => Got::Frame(b.to_vec()),
            Message::Close(_) => Got::Closed,
            _ => Got::Other,
        };
        Self::new(ws, |f| Message::Binary(f.into()), read)
    }

    fn dialled(
        ws: impl Stream<Item = tungstenite::Result<Message>> + Sink<Message, Error = tungstenite::Error> + Send + 'static,
    ) -> Self {
        let read = |m| match m {
            Message::Binary(b) => Got::Frame(b.to_vec()),
            Message::Close(_) => Got::Closed,
            _ => Got::Other,
        };
        Self::new(ws, |f| Message::Binary(f.into()), read)
    }

    fn new<M, E>(
        ws: impl Stream<Item = Result<M, E>> + Sink<M, Error = E> + Send + 'static,
        wrap: fn(Vec<u8>) -> M,
        read: fn(M) -> Got,
    ) -> Self
    where
        M: Send + 'static,
        E: Into<anyhow::Error> + Send + 'static,
    {
        let (sink, stream) = ws.split();
        let reader = stream
            .map(move |m| m.map(read))
            .take_while(|m| ready(!matches!(m, Ok(Got::Closed))))
            .filter_map(|m| {
                ready(match m {
                    Ok(Got::Frame(f)) => Some(Ok(f)),
                    Ok(_) => None,
                    Err(e) => Some(Err(e.into())),
                })
            })
            .boxed();
        let writer = sink.with(move |f| ready(Ok::<_, E>(wrap(f)))).sink_map_err(Into::into);
        Self { reader, writer: Box::pin(writer) }
    }

    pub(crate) async fn send(&mut self, frame: Vec<u8>) -> anyhow::Result<()> {
        self.writer.send(frame).await
    }

    /// The next frame, if it comes within `within`; closed counts as an error.
    pub(crate) async fn recv_within(&mut self, within: Duration) -> anyhow::Result<Vec<u8>> {
        match tokio::time::timeout(within, self.reader.next()).await {
            Ok(Some(frame)) => frame,
            Ok(None) => anyhow::bail!("closed"),
            Err(_) => anyhow::bail!("timed out"),
        }
    }
}

/// Open a WebSocket to `path` on the machine at `addr`.
pub(crate) async fn connect(addr: &str, path: &str) -> Result<tungstenite::Result<Frames>, Elapsed> {
    let config =
        tungstenite::protocol::WebSocketConfig::default().max_message_size(Some(MAX_WS)).max_frame_size(Some(MAX_WS));
    let url = format!("ws://{addr}{path}");
    let opened = tokio_tungstenite::connect_async_with_config(url, Some(config), true);
    Ok(tokio::time::timeout(STEP_TIMEOUT, opened).await?.map(|(ws, _)| Frames::dialled(ws)))
}

/// A task that writes frames to the socket, so reading never waits for
/// writing (both sides sending a lot at once would otherwise stall).
fn spawn_writer(mut sink: Writer) -> mpsc::Sender<Vec<u8>> {
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(QUEUE);
    tokio::spawn(async move {
        while let Some(f) = rx.recv().await {
            if sink.send(f).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });
    tx
}

/// Exchange hellos on a fresh session; the other's hello must open in time.
async fn hellos(hub: &Hub, ws: &mut Frames, s: &mut Session) -> anyhow::Result<Hello> {
    for f in s.seal_message(&serde_json::to_vec(&hub.me)?)? {
        ws.send(f).await?;
    }
    let mut inbox = Inbox::default();
    loop {
        let f = ws.recv_within(STEP_TIMEOUT).await?;
        if let Some(m) = inbox.push(s, &f)? {
            let h: Hello = serde_json::from_slice(&m)?;
            hub.check_hello(&h)?;
            return Ok(h);
        }
    }
}

/// After the hellos: messages both ways until either side ends, the
/// password changes or the other side goes silent.
async fn run(hub: Arc<Hub>, ws: Frames, mut s: Session, peer: Hello, outbound: bool, generation: u64) {
    let Some((serial, mut rx, pending)) = hub.register(&peer, outbound, generation) else {
        return;
    };
    let (mut reader, writer) = (ws.reader, spawn_writer(ws.writer));
    let mut inbox = Inbox::default();
    // Frames sealed but not yet handed to the writer: reading goes on meanwhile.
    let mut outq: std::collections::VecDeque<Vec<u8>> = std::collections::VecDeque::new();
    let mut heard = tokio::time::Instant::now();
    let mut beat = tokio::time::interval(KEEPALIVE);
    loop {
        tokio::select! {
            permit = writer.reserve(), if !outq.is_empty() => {
                let Ok(permit) = permit else { break };
                if let Some(f) = outq.pop_front() { permit.send(f) }
            }
            out = rx.recv(), if outq.len() < QUEUE => {
                let Some(msg) = out else { break }; // dropped: password changed or overflow
                pending.fetch_sub(msg.len(), std::sync::atomic::Ordering::SeqCst);
                let Ok(frames) = s.seal_message(&msg) else { break };
                outq.extend(frames);
            }
            got = reader.next() => match got {
                Some(Ok(f)) => {
                    heard = tokio::time::Instant::now();
                    match inbox.push(&mut s, &f) {
                        Ok(Some(m)) if !m.is_empty() => {
                            if !hub.is_current(&peer.id, serial) { break } // replaced
                            hub.deliver(&peer.id, &m)
                        }
                        Ok(_) => {} // a piece, or a keepalive
                        Err(e) => { tracing::warn!("fleet link to {}: {e}", peer.name); break; }
                    }
                }
                _ => break,
            },
            _ = beat.tick() => {
                if heard.elapsed() > SILENT_AFTER {
                    tracing::info!("fleet link to {}: silent, dropping it", peer.name);
                    break;
                }
                if outq.is_empty() {
                    if let Ok(frames) = s.seal_message(&[]) { outq.extend(frames) }
                }
            }
        }
    }
    hub.unregister(&peer.id, serial);
    tracing::info!("fleet link to {} closed", peer.name);
}

/// The answering side, for the `/api/fleet/link` WebSocket.
pub async fn accept(hub: Arc<Hub>, socket: axum::extract::ws::WebSocket) {
    let Some((psk, generation)) = hub.key_now() else { return };
    let mut ws = Frames::answering(socket);
    let result = async {
        let first = ws.recv_within(STEP_TIMEOUT).await?;
        let (mut s, answer) = link::respond(&psk, PROLOGUE, &first)?;
        ws.send(answer).await?;
        let peer = hellos(&hub, &mut ws, &mut s).await?;
        anyhow::Ok((s, peer))
    }
    .await;
    match result {
        Ok((s, peer)) => run(hub, ws, s, peer, false, generation).await,
        Err(e) => tracing::debug!("fleet link refused: {e}"),
    }
}

/// The dialling side.
pub async fn dial(hub: Arc<Hub>, addr: String) -> anyhow::Result<()> {
    let (psk, generation) = hub.key_now().ok_or_else(|| anyhow::anyhow!("no fleet password"))?;
    let mut ws = connect(&addr, "/api/fleet/link").await??;
    let (init, first) = link::Initiator::start(&psk, PROLOGUE)?;
    ws.send(first).await?;
    let answer = ws.recv_within(STEP_TIMEOUT).await?;
    let mut s = init.finish(&answer)?;
    let peer = hellos(&hub, &mut ws, &mut s).await?;
    run(hub, ws, s, peer, true, generation).await;
    Ok(())
}

/// Keep links to the fleet's members: every 10 s, dial each known member
/// with a higher id that isn't linked yet, also one that looks offline: on a
/// weak network the dial may still get through.
pub fn spawn_dialer(
    hub: Arc<Hub>,
    members: impl Fn() -> Vec<crate::fleet::Member> + Send + 'static,
    extra: Vec<String>,
    handle: tokio::runtime::Handle,
) {
    let h2 = handle.clone();
    // Addresses with a dial (and so a link) under way: one at a time each, as
    // on a weak network a dial takes longer than the wait for the next round.
    let busy: Arc<Mutex<std::collections::HashSet<String>>> = Arc::default();
    handle.spawn(async move {
        loop {
            tokio::time::sleep(DIAL_EVERY).await;
            if !hub.has_password() {
                continue;
            }
            let wanted = members().into_iter().filter(|m| {
                let id = m.id.as_deref().unwrap_or_default();
                id > hub.id() && !hub.is_linked(id) && !m.address.is_empty()
            });
            // Of an address given by hand, the id is only learned from the hello.
            for addr in extra.iter().cloned().chain(wanted.map(|m| m.host_port())) {
                if !busy.lock().map(|mut b| b.insert(addr.clone())).unwrap_or(false) {
                    continue;
                }
                let (hub, busy) = (hub.clone(), busy.clone());
                h2.spawn(async move {
                    if let Err(e) = dial(hub, addr.clone()).await {
                        tracing::debug!("fleet link to {addr}: {e}");
                    }
                    if let Ok(mut b) = busy.lock() {
                        b.remove(&addr);
                    }
                });
            }
        }
    });
}

fn unix_now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::future::Future;

    /// A machine without a fleet, and its folder.
    pub(crate) fn new_hub(id: &str) -> (Arc<Hub>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("hh-fleet-{id}-{}", rand::random::<u32>()));
        (Hub::new(id.into(), format!("machine-{id}"), dir.join("fleet-password")), dir)
    }

    pub(crate) fn temp_hub(id: &str, password: &Password) -> Arc<Hub> {
        let hub = new_hub(id).0;
        hub.use_password(password).unwrap();
        hub
    }

    /// A server on a free local port that hands the WebSockets of `path` to `then`.
    pub(crate) async fn serve_ws<F: Future<Output = ()> + Send + 'static>(
        path: &str,
        then: impl Fn(axum::extract::ws::WebSocket) -> F + Clone + Send + Sync + 'static,
    ) -> String {
        let answer = |up: axum::extract::WebSocketUpgrade| async move {
            up.max_message_size(MAX_WS).max_frame_size(MAX_WS).on_upgrade(then)
        };
        let app = axum::Router::new().route(path, axum::routing::get(answer));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap().to_string();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        addr
    }

    /// A server for `hub`, link route only.
    pub(crate) async fn serve(hub: Arc<Hub>) -> String {
        serve_ws("/api/fleet/link", move |s| accept(hub.clone(), s)).await
    }

    pub(crate) async fn until(mut f: impl FnMut() -> bool) -> bool {
        for _ in 0..400 {
            if f() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        false
    }

    #[tokio::test]
    async fn two_machines_link_and_talk() {
        let p = Password::generate();
        let (a, b) = (temp_hub("a", &p), temp_hub("b", &p));
        let got = Arc::new(Mutex::new(Vec::<(String, Vec<u8>)>::new()));
        let g = got.clone();
        b.set_on_message(Arc::new(move |from, m| g.lock().unwrap().push((from.to_string(), m.to_vec()))));
        let addr = serve(b.clone()).await;
        tokio::spawn(dial(a.clone(), addr.clone()));
        assert!(until(|| a.is_linked("b") && b.is_linked("a")).await, "linked");
        assert_eq!(b.links()[0].name, "machine-a");
        let big = vec![7u8; 200_000];
        assert!(a.send("b", big.clone()));
        assert!(until(|| !got.lock().unwrap().is_empty()).await);
        assert_eq!(got.lock().unwrap()[0], ("a".to_string(), big));

        // A machine with another password gets nowhere.
        let c = temp_hub("c", &Password::generate());
        assert!(dial(c.clone(), addr.clone()).await.is_err());
        assert!(!b.is_linked("c"));

        // A replayed handshake without a hello doesn't push the real link out.
        let (_init, first) = link::Initiator::start(&p.key().unwrap(), PROLOGUE).unwrap();
        let (mut raw, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/fleet/link")).await.unwrap();
        use futures_util::SinkExt;
        raw.send(tokio_tungstenite::tungstenite::Message::Binary(first.into())).await.unwrap();
        tokio::time::sleep(STEP_TIMEOUT + Duration::from_millis(500)).await;
        assert!(b.is_linked("a"), "the real link survived");
        assert_eq!(b.links().len(), 1);
    }

    #[tokio::test]
    async fn a_replaced_link_is_told_once() {
        let p = Password::generate();
        let (a, b) = (temp_hub("a", &p), temp_hub("b", &p));
        let told = Arc::new(Mutex::new(0));
        let t = told.clone();
        b.set_on_link(Arc::new(move |_| *t.lock().unwrap() += 1));
        let addr = serve(b.clone()).await;
        tokio::spawn(dial(a.clone(), addr.clone()));
        assert!(until(|| b.is_linked("a")).await);
        assert_eq!(*told.lock().unwrap(), 1);
        let first = b.links()[0].since;

        tokio::spawn(dial(a.clone(), addr));
        assert!(until(|| b.links().first().is_some_and(|l| l.since > first)).await);
        tokio::time::sleep(Duration::from_millis(200)).await;

        assert_eq!(*told.lock().unwrap(), 2, "each time is a whole greeting");
    }

    #[tokio::test]
    async fn a_copied_profile_does_not_push_out_the_machine_it_was_copied_from() {
        let p = Password::generate();
        let (a, copy, b) = (temp_hub("a", &p), temp_hub("a", &p), temp_hub("b", &p));
        let addr = serve(b.clone()).await;
        let first = tokio::spawn(dial(a.clone(), addr.clone()));
        assert!(until(|| b.is_linked("a") && a.is_linked("b")).await);

        let second = tokio::time::timeout(Duration::from_secs(2), dial(copy.clone(), addr.clone())).await;
        assert!(second.is_ok(), "hung up on");
        assert!(a.is_linked("b") && b.is_linked("a") && !first.is_finished());

        // A restarted machine looks the same, and its old link is gone.
        a.close_links();
        assert!(until(|| !b.is_linked("a")).await);
        tokio::spawn(dial(copy.clone(), addr));
        assert!(until(|| b.is_linked("a") && copy.is_linked("b")).await);
    }

    #[tokio::test]
    async fn no_link_to_itself() {
        let p = Password::generate();
        let (a, also_a) = (temp_hub("same", &p), temp_hub("same", &p));
        let addr = serve(also_a.clone()).await;
        assert!(dial(a.clone(), addr).await.is_err());
        assert!(a.links().is_empty() && also_a.links().is_empty());
    }

    #[tokio::test]
    async fn both_can_send_much_at_once() {
        let p = Password::generate();
        let (a, b) = (temp_hub("a", &p), temp_hub("b", &p));
        let got = Arc::new(Mutex::new((0, 0)));
        let (ga, gb) = (got.clone(), got.clone());
        a.set_on_message(Arc::new(move |_, _| ga.lock().unwrap().0 += 1));
        b.set_on_message(Arc::new(move |_, _| gb.lock().unwrap().1 += 1));
        let addr = serve(b.clone()).await;
        tokio::spawn(dial(a.clone(), addr));
        assert!(until(|| a.is_linked("b") && b.is_linked("a")).await);
        a.send("b", vec![1; 4_000_000]);
        b.send("a", vec![2; 4_000_000]);
        assert!(until(|| *got.lock().unwrap() == (1, 1)).await, "stuck: {:?}", got.lock().unwrap());
    }

    #[tokio::test]
    async fn a_password_change_stops_a_handshake_under_way() {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        let p = Password::generate();
        let b = temp_hub("b", &p);
        let addr = serve(b.clone()).await;
        let (mut raw, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/fleet/link")).await.unwrap();
        let (init, first) = link::Initiator::start(&p.key().unwrap(), PROLOGUE).unwrap();
        raw.send(Message::Binary(first.into())).await.unwrap();
        let mut s = init.finish(&raw.next().await.unwrap().unwrap().into_data()).unwrap();
        b.forget_password(|| {}).unwrap();
        b.use_password(&Password::generate()).unwrap();
        let hello = Hello { proto: 1, id: "a".into(), boot: "x".into(), name: "a".into(), version: "x".into() };
        for f in s.seal_message(&serde_json::to_vec(&hello).unwrap()).unwrap() {
            // May fail: the other side is free to hang up.
            let _ = raw.send(Message::Binary(f.into())).await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!b.is_linked("a"), "linked with the old password");
    }

    #[tokio::test]
    async fn a_stranger_cannot_push_a_huge_frame() {
        use futures_util::{SinkExt, StreamExt};
        let p = Password::generate();
        let b = temp_hub("b", &p);
        let addr = serve(b.clone()).await;
        let (mut raw, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/fleet/link")).await.unwrap();
        let _ = raw.send(tokio_tungstenite::tungstenite::Message::Binary(vec![0u8; 15 << 20].into())).await;
        // The server closes instead of reading it in.
        let end = tokio::time::timeout(Duration::from_secs(5), raw.next()).await.unwrap();
        assert!(!matches!(end, Some(Ok(tokio_tungstenite::tungstenite::Message::Binary(_)))), "{end:?}");
        assert!(b.links().is_empty());
    }

    #[tokio::test]
    async fn many_small_messages_all_arrive() {
        let p = Password::generate();
        let (a, b) = (temp_hub("a", &p), temp_hub("b", &p));
        let n = Arc::new(Mutex::new(0usize));
        let g = n.clone();
        b.set_on_message(Arc::new(move |_, _| *g.lock().unwrap() += 1));
        let addr = serve(b.clone()).await;
        tokio::spawn(dial(a.clone(), addr));
        assert!(until(|| a.is_linked("b") && b.is_linked("a")).await);
        for i in 0..2000u32 {
            assert!(a.send("b", i.to_be_bytes().to_vec()));
        }
        assert!(until(|| *n.lock().unwrap() == 2000).await, "{}", n.lock().unwrap());
        // Past the byte limit the link closes instead of losing anything.
        assert!(!a.send("b", vec![0; MAX_PENDING + 1]));
        assert!(!a.is_linked("b"));
    }
}
