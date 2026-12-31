//! Encrypted links to the other fleet machines, over WebSocket on the API
//! port (`/api/fleet/link`), opened with the fleet password.
//!
//! The machine with the lower id dials; the other answers. A link counts
//! only once the other side's first encrypted message (its hello) opened,
//! so a replayed handshake can't push a real link out. Each link has one
//! sending task, so the pieces of two messages never interleave.

use crate::link::{self, Inbox, Password, Session};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::mpsc;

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
    /// began (`generation`). Returns its serial and the outbound queue.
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
            if let Some(old) = l.get(&h.id) {
                if old.boot == h.boot {
                    tracing::info!("fleet link to {} replaced", h.name);
                } else {
                    tracing::info!("fleet link to {} (restarted)", h.name);
                }
            } else {
                tracing::info!("fleet link to {} is up", h.name);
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

/// One side of a WebSocket as binary frames: a link's transport during the
/// handshake, and all of an "ask to join" conversation.
pub(crate) trait Frames {
    async fn send(&mut self, frame: Vec<u8>) -> anyhow::Result<()>;
    /// `None` when the other side closed.
    async fn recv(&mut self) -> anyhow::Result<Option<Vec<u8>>>;
    /// The next frame, if it comes within `within`; closed counts as an error.
    async fn recv_within(&mut self, within: Duration) -> anyhow::Result<Vec<u8>> {
        match tokio::time::timeout(within, self.recv()).await {
            Ok(Ok(Some(frame))) => Ok(frame),
            Ok(Ok(None)) => anyhow::bail!("closed"),
            Ok(Err(e)) => Err(e),
            Err(_) => anyhow::bail!("timed out"),
        }
    }
    /// After the handshake: a reader of frames and a writer task's queue.
    fn split(self) -> (Reader, mpsc::Sender<Vec<u8>>);
}

type Reader = futures_util::stream::BoxStream<'static, anyhow::Result<Vec<u8>>>;

/// A task that writes frames to the socket, so reading never waits for
/// writing (both sides sending a lot at once would otherwise stall).
fn spawn_writer<S, M>(mut sink: S, wrap: fn(Vec<u8>) -> M) -> mpsc::Sender<Vec<u8>>
where
    S: futures_util::Sink<M> + Unpin + Send + 'static,
    M: Send + 'static,
{
    use futures_util::SinkExt;
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(QUEUE);
    tokio::spawn(async move {
        while let Some(f) = rx.recv().await {
            if sink.send(wrap(f)).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });
    tx
}

pub(crate) struct ServerWs(pub(crate) axum::extract::ws::WebSocket);

impl Frames for ServerWs {
    async fn send(&mut self, frame: Vec<u8>) -> anyhow::Result<()> {
        self.0.send(axum::extract::ws::Message::Binary(frame.into())).await?;
        Ok(())
    }
    async fn recv(&mut self) -> anyhow::Result<Option<Vec<u8>>> {
        use axum::extract::ws::Message;
        loop {
            match self.0.recv().await {
                None | Some(Ok(Message::Close(_))) => return Ok(None),
                Some(Ok(Message::Binary(b))) => return Ok(Some(b.to_vec())),
                Some(Ok(_)) => continue, // ping, pong, text: ignore
                Some(Err(e)) => return Err(e.into()),
            }
        }
    }
    fn split(self) -> (Reader, mpsc::Sender<Vec<u8>>) {
        use axum::extract::ws::Message;
        use futures_util::StreamExt;
        let (sink, stream) = self.0.split();
        let reader = stream
            .take_while(|m| std::future::ready(!matches!(m, Ok(Message::Close(_)))))
            .filter_map(|m| async move {
                match m {
                    Ok(Message::Binary(b)) => Some(Ok(b.to_vec())),
                    Ok(_) => None,
                    Err(e) => Some(Err(anyhow::Error::from(e))),
                }
            })
            .boxed();
        (reader, spawn_writer(sink, |f| Message::Binary(f.into())))
    }
}

pub(crate) type ClientStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
pub(crate) struct ClientWs(pub(crate) ClientStream);

impl Frames for ClientWs {
    async fn send(&mut self, frame: Vec<u8>) -> anyhow::Result<()> {
        use futures_util::SinkExt;
        self.0.send(tokio_tungstenite::tungstenite::Message::Binary(frame.into())).await?;
        Ok(())
    }
    async fn recv(&mut self) -> anyhow::Result<Option<Vec<u8>>> {
        use futures_util::StreamExt;
        use tokio_tungstenite::tungstenite::Message;
        loop {
            match self.0.next().await {
                None | Some(Ok(Message::Close(_))) => return Ok(None),
                Some(Ok(Message::Binary(b))) => return Ok(Some(b.to_vec())),
                Some(Ok(_)) => continue,
                Some(Err(e)) => return Err(e.into()),
            }
        }
    }
    fn split(self) -> (Reader, mpsc::Sender<Vec<u8>>) {
        use futures_util::StreamExt;
        use tokio_tungstenite::tungstenite::Message;
        let (sink, stream) = self.0.split();
        let reader = stream
            .take_while(|m| std::future::ready(!matches!(m, Ok(Message::Close(_)))))
            .filter_map(|m| async move {
                match m {
                    Ok(Message::Binary(b)) => Some(Ok(b.to_vec())),
                    Ok(_) => None,
                    Err(e) => Some(Err(anyhow::Error::from(e))),
                }
            })
            .boxed();
        (reader, spawn_writer(sink, |f| Message::Binary(f.into())))
    }
}

/// Exchange hellos on a fresh session; the other's hello must open in time.
async fn hellos<F: Frames>(hub: &Hub, ws: &mut F, s: &mut Session) -> anyhow::Result<Hello> {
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
async fn run<F: Frames>(hub: Arc<Hub>, ws: F, mut s: Session, peer: Hello, outbound: bool, generation: u64) {
    use futures_util::StreamExt;
    let Some((serial, mut rx, pending)) = hub.register(&peer, outbound, generation) else {
        tracing::debug!("fleet link to {}: the password changed meanwhile", peer.name);
        return;
    };
    let (mut reader, writer) = ws.split();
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
    let mut ws = ServerWs(socket);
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
    let url = format!("ws://{addr}/api/fleet/link");
    let config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(MAX_WS))
        .max_frame_size(Some(MAX_WS));
    let (stream, _) =
        tokio::time::timeout(STEP_TIMEOUT, tokio_tungstenite::connect_async_with_config(url, Some(config), true))
            .await??;
    let mut ws = ClientWs(stream);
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
mod tests {
    use super::*;

    fn temp_hub(id: &str, password: &Password) -> Arc<Hub> {
        let dir = std::env::temp_dir().join(format!("hh-fleet-link-{id}-{}", rand::random::<u32>()));
        let hub = Hub::new(id.into(), format!("machine-{id}"), dir.join("fleet-password"));
        hub.use_password(password).unwrap();
        hub
    }

    /// A server for `hub` on a free local port, link route only.
    async fn serve(hub: Arc<Hub>) -> String {
        use axum::extract::{State, WebSocketUpgrade};
        let app = axum::Router::new()
            .route(
                "/api/fleet/link",
                axum::routing::get(|State(h): State<Arc<Hub>>, up: WebSocketUpgrade| async move {
                    up.max_message_size(MAX_WS).max_frame_size(MAX_WS).on_upgrade(move |s| accept(h, s))
                }),
            )
            .with_state(hub);
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap().to_string();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        addr
    }

    async fn until(mut f: impl FnMut() -> bool) -> bool {
        for _ in 0..100 {
            if f() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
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
