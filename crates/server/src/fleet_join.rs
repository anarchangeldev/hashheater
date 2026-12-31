//! "Ask to join": a new machine joins the fleet through a member, with no
//! password to type. Both screens show the same 6 digits (see `join`); the
//! person confirms on the new machine and approves on the member, which
//! then hands over the fleet password inside a Noise session keyed by what
//! the two agreed.
//!
//! Against guessing: an attempt counts from its first message, one may be
//! open at a time, and a new one may start at most every 10 s, so a machine
//! in the middle gets about a dozen one-in-a-million tries in the 2 minutes
//! a request stays open. Attempts that stop halfway are counted and shown.
//! "Block" keeps a machine from asking again until the app restarts.

use crate::fleet_link::{Hub, MAX_WS};
use crate::join::{Agreed, Joiner, Key, Member};
use crate::link::{self, Password};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;

const PROLOGUE: &[u8] = b"hashheater-fleet-join-1";
/// How long a request stays open for the person to look at it.
pub const OPEN_FOR: Duration = Duration::from_secs(120);
/// At most one new attempt per this long, from anyone.
pub const START_EVERY: Duration = Duration::from_secs(10);
const STEP: Duration = Duration::from_secs(10);

#[derive(Debug, Serialize, Deserialize)]
struct Ask {
    id: String,
    name: String,
    commit: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct KeyMsg {
    key: String,
}

fn hex(k: &Key) -> String {
    k.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> anyhow::Result<Key> {
    // Checked as ASCII first: slicing through a wider character would panic.
    anyhow::ensure!(s.len() == 64 && s.is_ascii(), "bad key");
    let mut k = [0u8; 32];
    for (i, b) in k.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16)?;
    }
    Ok(k)
}

/// What the person decides on the member.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Approve,
    Reject,
    Block,
}

/// A request waiting on this member, as the UI shows it.
#[derive(Debug, Clone, Serialize)]
pub struct Request {
    pub name: String,
    pub id: String,
    /// Known once the keys are in.
    pub digits: Option<String>,
    pub expires_in_s: u64,
}

struct Open {
    req: Request,
    started: Instant,
    tx: watch::Sender<Option<Decision>>,
    /// Which attempt this is: only it may change or end it.
    serial: u64,
}

#[derive(Default)]
struct DeskState {
    open: Option<Open>,
    last_start: Option<Instant>,
    blocked: HashSet<String>,
    /// Attempts that stopped before the digits (possible guessing).
    abandoned: u32,
    next: u64,
}

/// The member's side: at most one request open.
#[derive(Default)]
pub struct Desk {
    s: Mutex<DeskState>,
}

#[derive(Serialize)]
pub struct DeskView {
    pub request: Option<Request>,
    pub abandoned: u32,
}

impl Desk {
    pub fn view(&self) -> DeskView {
        let s = self.s.lock().unwrap_or_else(|e| e.into_inner());
        let request = s
            .open
            .as_ref()
            .filter(|o| o.started.elapsed() <= OPEN_FOR)
            .map(|o| Request { expires_in_s: OPEN_FOR.saturating_sub(o.started.elapsed()).as_secs(), ..o.req.clone() });
        DeskView { request, abandoned: s.abandoned }
    }

    /// The person decided (on this machine) about the request showing
    /// `digits`. Refused unless those are the open request's digits, so an
    /// approval can't land on another request than the one compared.
    pub fn decide(&self, d: Decision, digits: &str) -> bool {
        let mut s = self.s.lock().unwrap_or_else(|e| e.into_inner());
        let Some(o) = s.open.as_ref() else { return false };
        if o.started.elapsed() > OPEN_FOR || o.req.digits.as_deref() != Some(digits) {
            return false;
        }
        let id = o.req.id.clone();
        let _ = o.tx.send(Some(d));
        if d == Decision::Block {
            s.blocked.insert(id);
        }
        true
    }

    /// A new attempt from `ask`: refused while one is open, within
    /// [`START_EVERY`] of the last start, or from a blocked machine.
    fn begin(&self, ask: &Ask) -> anyhow::Result<(u64, watch::Receiver<Option<Decision>>)> {
        let mut s = self.s.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(o) = &s.open {
            anyhow::ensure!(o.started.elapsed() > OPEN_FOR, "another request is open");
        }
        anyhow::ensure!(
            s.last_start.is_none_or(|t| t.elapsed() >= START_EVERY),
            "too soon, try again in a few seconds"
        );
        anyhow::ensure!(!s.blocked.contains(&ask.id), "blocked");
        s.last_start = Some(Instant::now());
        let (tx, rx) = watch::channel(None);
        let req = Request {
            name: ask.name.chars().take(60).collect(),
            id: ask.id.chars().take(64).collect(),
            digits: None,
            expires_in_s: OPEN_FOR.as_secs(),
        };
        s.next += 1;
        let serial = s.next;
        s.open = Some(Open { req, started: Instant::now(), tx, serial });
        Ok((serial, rx))
    }

    fn set_digits(&self, serial: u64, d: &str) {
        let mut s = self.s.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(o) = s.open.as_mut().filter(|o| o.serial == serial) {
            o.req.digits = Some(d.to_string());
        }
    }

    fn end(&self, serial: u64, reached_digits: bool) {
        let mut s = self.s.lock().unwrap_or_else(|e| e.into_inner());
        if s.open.as_ref().is_some_and(|o| o.serial == serial) {
            s.open = None;
        }
        if !reached_digits {
            s.abandoned += 1;
        }
    }
}

/// Frames over either WebSocket kind.
trait Wire {
    async fn put(&mut self, b: Vec<u8>) -> anyhow::Result<()>;
    async fn get(&mut self, within: Duration) -> anyhow::Result<Vec<u8>>;
}

impl Wire for axum::extract::ws::WebSocket {
    async fn put(&mut self, b: Vec<u8>) -> anyhow::Result<()> {
        self.send(axum::extract::ws::Message::Binary(b.into())).await?;
        Ok(())
    }
    async fn get(&mut self, within: Duration) -> anyhow::Result<Vec<u8>> {
        use axum::extract::ws::Message;
        let f = async {
            loop {
                match self.recv().await {
                    Some(Ok(Message::Binary(b))) => return Ok(b.to_vec()),
                    Some(Ok(Message::Close(_))) | None => anyhow::bail!("closed"),
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => return Err(e.into()),
                }
            }
        };
        tokio::time::timeout(within, f).await.map_err(|_| anyhow::anyhow!("timed out"))?
    }
}

type Client = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

impl Wire for Client {
    async fn put(&mut self, b: Vec<u8>) -> anyhow::Result<()> {
        use futures_util::SinkExt;
        self.send(tokio_tungstenite::tungstenite::Message::Binary(b.into())).await?;
        Ok(())
    }
    async fn get(&mut self, within: Duration) -> anyhow::Result<Vec<u8>> {
        use futures_util::StreamExt;
        use tokio_tungstenite::tungstenite::Message;
        let f = async {
            loop {
                match self.next().await {
                    Some(Ok(Message::Binary(b))) => return Ok(b.to_vec()),
                    Some(Ok(Message::Close(_))) | None => anyhow::bail!("closed"),
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => return Err(e.into()),
                }
            }
        };
        tokio::time::timeout(within, f).await.map_err(|_| anyhow::anyhow!("timed out"))?
    }
}

/// The member's side of `/api/fleet/join`.
pub async fn serve(hub: Arc<Hub>, desk: Arc<Desk>, ws: axum::extract::ws::WebSocket) {
    serve_on(hub, desk, ws).await
}

async fn serve_on<W: Wire>(hub: Arc<Hub>, desk: Arc<Desk>, mut ws: W) {
    let Some(password) = hub.password() else { return };
    let Ok(raw) = ws.get(STEP).await else { return };
    let Ok(ask) = serde_json::from_slice::<Ask>(&raw) else { return };
    // A refused attempt leaves the open one alone.
    let (serial, mut decided) = match desk.begin(&ask) {
        Ok(x) => x,
        Err(e) => {
            tracing::info!("fleet join request refused: {e}");
            return;
        }
    };
    let mut reached = false;
    let result = async {
        let (member, pk) = Member::answer(unhex(&ask.commit)?);
        ws.put(serde_json::to_vec(&KeyMsg { key: hex(&pk) })?).await?;
        let reveal: KeyMsg = serde_json::from_slice(&ws.get(STEP).await?)?;
        let agreed = member.finish(&unhex(&reveal.key)?)?;
        reached = true;
        desk.set_digits(serial, &agreed.digits);
        // The person decides here. Meanwhile the joiner may already send its
        // first session message (it confirmed), or go away (it said no).
        let mut first: Option<Vec<u8>> = None;
        let deadline = tokio::time::Instant::now() + OPEN_FOR;
        let decision = loop {
            if let Some(d) = *decided.borrow() {
                break d;
            }
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => break Decision::Reject,
                changed = decided.changed() => if changed.is_err() { break Decision::Reject },
                got = ws.get(OPEN_FOR), if first.is_none() => match got {
                    Ok(f) => first = Some(f),
                    Err(_) => break Decision::Reject, // the joiner left
                },
            }
        };
        anyhow::ensure!(decision == Decision::Approve, "not approved");
        let first = match first {
            Some(f) => f,
            None => ws.get(OPEN_FOR).await?,
        };
        let (mut s, answer) = link::respond(&agreed.key, PROLOGUE, &first)?;
        ws.put(answer).await?;
        ws.put(s.seal(password.display().as_bytes())?).await?;
        anyhow::Ok(())
    }
    .await;
    if let Err(e) = result {
        tracing::info!("fleet join request: {e}");
    }
    desk.end(serial, reached);
}

/// The joining machine's state, as the UI shows it.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum JoinState {
    Idle,
    Asking {
        member: String,
    },
    /// Compare these with the member's screen.
    Compare {
        member: String,
        digits: String,
    },
    /// Confirmed here; waiting for the member's approval.
    Waiting {
        member: String,
        digits: String,
    },
    Joined {
        member: String,
    },
    Failed {
        member: String,
        error: String,
    },
}

/// The joining side: one attempt at a time.
pub struct JoinDesk {
    state: Mutex<JoinState>,
    confirm: Mutex<Option<watch::Sender<Option<bool>>>>,
}

impl Default for JoinDesk {
    fn default() -> Self {
        Self { state: Mutex::new(JoinState::Idle), confirm: Mutex::default() }
    }
}

impl JoinDesk {
    pub fn state(&self) -> JoinState {
        self.state.lock().map(|s| s.clone()).unwrap_or(JoinState::Idle)
    }
    fn set(&self, s: JoinState) {
        if let Ok(mut x) = self.state.lock() {
            *x = s;
        }
    }
    /// The person says whether both screens show the same digits.
    pub fn confirm(&self, same: bool) -> bool {
        self.confirm.lock().ok().and_then(|c| c.as_ref().map(|tx| tx.send(Some(same)).is_ok())).unwrap_or(false)
    }
}

impl JoinDesk {
    /// Claim the desk for a new attempt; false while one is under way.
    fn claim(&self, member: &str) -> bool {
        let Ok(mut st) = self.state.lock() else { return false };
        if matches!(*st, JoinState::Asking { .. } | JoinState::Compare { .. } | JoinState::Waiting { .. }) {
            return false;
        }
        *st = JoinState::Asking { member: member.to_string() };
        true
    }

    /// An attempt is under way.
    pub fn busy(&self) -> bool {
        matches!(self.state(), JoinState::Asking { .. } | JoinState::Compare { .. } | JoinState::Waiting { .. })
    }
}

/// Ask `member` (at `addr`) to let this machine in. Does nothing while an
/// attempt is under way.
pub async fn ask(hub: Arc<Hub>, desk: Arc<JoinDesk>, member: String, addr: String) {
    if !desk.claim(&member) {
        return;
    }
    let (tx, mut rx) = watch::channel(None);
    if let Ok(mut c) = desk.confirm.lock() {
        *c = Some(tx);
    }
    let result = async {
        let config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
            .max_message_size(Some(MAX_WS))
            .max_frame_size(Some(MAX_WS));
        let url = format!("ws://{addr}/api/fleet/join");
        let (mut ws, _) =
            match tokio::time::timeout(STEP, tokio_tungstenite::connect_async_with_config(url, Some(config), true))
                .await
            {
                Ok(Ok(opened)) => opened,
                // What a member without a fleet password (or an older version) answers.
                Ok(Err(tokio_tungstenite::tungstenite::Error::Http(r))) if r.status().as_u16() == 404 => {
                    anyhow::bail!("{member} isn't in a fleet yet; start one there first (Fleet page), then ask again")
                }
                Ok(Err(e)) => {
                    tracing::info!("asking {member} to join: {e}");
                    anyhow::bail!("{member} can't be reached")
                }
                Err(_) => anyhow::bail!("{member} didn't answer; is it awake?"),
            };
        let (joiner, commit) = Joiner::start();
        let me = Ask { id: hub.id().to_string(), name: crate::fleet::host_name(), commit: hex(&commit) };
        ws.put(serde_json::to_vec(&me)?).await?;
        // Closed without an answer: another request is open there, the last one
        // was seconds ago, or this machine is blocked.
        let answer = ws
            .get(STEP)
            .await
            .map_err(|_| anyhow::anyhow!("{member} isn't taking requests right now; try again in a few seconds"))?;
        let theirs: KeyMsg = serde_json::from_slice(&answer)?;
        let (pk, agreed): (Key, Agreed) = joiner.reveal(&unhex(&theirs.key)?)?;
        ws.put(serde_json::to_vec(&KeyMsg { key: hex(&pk) })?).await?;
        desk.set(JoinState::Compare { member: member.clone(), digits: agreed.digits.clone() });
        // Only a person who saw the same digits on both screens lets a
        // password in (or a fake member could hand over its own).
        let same = tokio::time::timeout(OPEN_FOR, async {
            loop {
                if let Some(v) = *rx.borrow() {
                    return v;
                }
                if rx.changed().await.is_err() {
                    return false;
                }
            }
        })
        .await
        .unwrap_or(false);
        anyhow::ensure!(same, "the digits weren't confirmed here");
        desk.set(JoinState::Waiting { member: member.clone(), digits: agreed.digits.clone() });
        let (init, first) = link::Initiator::start(&agreed.key, PROLOGUE)?;
        ws.put(first).await?;
        let answer = ws.get(OPEN_FOR).await.map_err(|_| anyhow::anyhow!("not approved on {member}"))?;
        let mut s = init.finish(&answer)?;
        let sealed = ws.get(STEP).await?;
        let p = Password::parse(std::str::from_utf8(&s.open(&sealed)?)?)?;
        let h = hub.clone();
        tokio::task::spawn_blocking(move || h.use_password(&p)).await??;
        anyhow::Ok(())
    }
    .await;
    if let Ok(mut c) = desk.confirm.lock() {
        *c = None;
    }
    desk.set(match result {
        Ok(()) => JoinState::Joined { member },
        Err(e) => JoinState::Failed { member, error: e.to_string() },
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_that_is_not_hex_is_refused_not_a_crash() {
        let key = hex(&[7; 32]);
        assert_eq!(unhex(&key).unwrap(), [7; 32]);
        // 64 bytes, with a two-byte character across a slicing point.
        let wide = format!("a\u{e9}{}", "a".repeat(61));
        assert_eq!(wide.len(), 64);
        assert!(unhex(&wide).is_err());
        assert!(unhex(&"z".repeat(64)).is_err());
        assert!(unhex("abcd").is_err());
    }

    fn temp_hub(id: &str, p: Option<&Password>) -> Arc<Hub> {
        let dir = std::env::temp_dir().join(format!("hh-join-{id}-{}", rand::random::<u32>()));
        let hub = Hub::new(id.into(), format!("machine-{id}"), dir.join("fleet-password"));
        if let Some(p) = p {
            hub.use_password(p).unwrap();
        }
        hub
    }

    async fn serve_member(hub: Arc<Hub>, desk: Arc<Desk>) -> String {
        use axum::extract::{State, WebSocketUpgrade};
        let app = axum::Router::new()
            .route(
                "/api/fleet/join",
                axum::routing::get(|State((h, d)): State<(Arc<Hub>, Arc<Desk>)>, up: WebSocketUpgrade| async move {
                    up.on_upgrade(move |s| serve(h, d, s))
                }),
            )
            .with_state((hub, desk));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap().to_string();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        addr
    }

    async fn until(mut f: impl FnMut() -> bool) -> bool {
        for _ in 0..200 {
            if f() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    #[tokio::test]
    async fn approved_on_both_screens_the_password_arrives() {
        let p = Password::generate();
        let (member, newbie) = (temp_hub("m", Some(&p)), temp_hub("n", None));
        let (desk, jdesk) = (Arc::new(Desk::default()), Arc::new(JoinDesk::default()));
        let addr = serve_member(member, desk.clone()).await;
        tokio::spawn(ask(newbie.clone(), jdesk.clone(), "m".into(), addr));
        assert!(until(|| matches!(jdesk.state(), JoinState::Compare { .. })).await);
        assert!(until(|| desk.view().request.and_then(|r| r.digits).is_some()).await);
        let JoinState::Compare { digits, .. } = jdesk.state() else { panic!() };
        assert_eq!(desk.view().request.unwrap().digits.unwrap(), digits, "same digits on both screens");
        assert!(jdesk.confirm(true));
        assert!(!desk.decide(Decision::Approve, "000000x"), "other digits");
        assert!(desk.decide(Decision::Approve, &digits));
        assert!(until(|| matches!(jdesk.state(), JoinState::Joined { .. })).await, "{:?}", jdesk.state());
        assert_eq!(newbie.password(), Some(p));
    }

    #[tokio::test]
    async fn rejected_or_unconfirmed_gets_nothing() {
        let p = Password::generate();
        let (member, newbie) = (temp_hub("m", Some(&p)), temp_hub("n", None));
        let (desk, jdesk) = (Arc::new(Desk::default()), Arc::new(JoinDesk::default()));
        let addr = serve_member(member, desk.clone()).await;
        tokio::spawn(ask(newbie.clone(), jdesk.clone(), "m".into(), addr));
        assert!(until(|| matches!(jdesk.state(), JoinState::Compare { .. })).await);
        // The person here says the digits differ: no password is taken.
        assert!(jdesk.confirm(false));
        assert!(until(|| matches!(jdesk.state(), JoinState::Failed { .. })).await);
        assert!(newbie.password().is_none());
    }

    #[tokio::test]
    async fn guessing_is_slowed_down_and_counted() {
        let p = Password::generate();
        let member = temp_hub("m", Some(&p));
        let desk = Arc::new(Desk::default());
        let addr = serve_member(member, desk.clone()).await;
        // Start and drop attempts as fast as possible: only the first gets
        // a key back; the rest are refused for 10 s.
        let mut answered = 0;
        for _ in 0..20 {
            let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/fleet/join")).await.unwrap();
            let (_, commit) = Joiner::start();
            ws.put(serde_json::to_vec(&Ask { id: "x".into(), name: "x".into(), commit: hex(&commit) }).unwrap())
                .await
                .unwrap();
            if ws.get(Duration::from_millis(500)).await.is_ok() {
                answered += 1;
            }
            drop(ws); // walk away without revealing
        }
        assert_eq!(answered, 1);
        assert!(until(|| desk.view().request.is_none()).await);
        assert!(desk.view().abandoned >= 1, "halfway attempts are counted");
    }

    /// A member with one request open, its digits on both screens.
    async fn comparing() -> (Arc<Desk>, Arc<JoinDesk>, Arc<Hub>, String) {
        let (member, newbie) = (temp_hub("m", Some(&Password::generate())), temp_hub("n", None));
        let (desk, jdesk) = (Arc::new(Desk::default()), Arc::new(JoinDesk::default()));
        let addr = serve_member(member, desk.clone()).await;
        tokio::spawn(ask(newbie.clone(), jdesk.clone(), "m".into(), addr.clone()));
        assert!(until(|| desk.view().request.and_then(|r| r.digits).is_some()).await);
        assert!(until(|| matches!(jdesk.state(), JoinState::Compare { .. })).await);
        (desk, jdesk, newbie, addr)
    }

    #[tokio::test]
    async fn a_refused_attempt_leaves_the_open_one_alone() {
        let (desk, jdesk, newbie, addr) = comparing().await;
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/fleet/join")).await.unwrap();
        let (_, commit) = Joiner::start();
        let other = Ask { id: "other".into(), name: "other".into(), commit: hex(&commit) };
        ws.put(serde_json::to_vec(&other).unwrap()).await.unwrap();
        assert!(ws.get(Duration::from_secs(2)).await.is_err(), "refused");
        assert!(desk.view().request.is_some(), "the first request disappeared");
        let digits = desk.view().request.unwrap().digits.unwrap();
        assert!(jdesk.confirm(true) && desk.decide(Decision::Approve, &digits));
        assert!(until(|| newbie.has_password()).await);
    }

    #[tokio::test]
    async fn a_request_ends_when_the_joiner_says_no() {
        let (desk, jdesk, ..) = comparing().await;
        assert!(jdesk.confirm(false));
        assert!(until(|| desk.view().request.is_none()).await, "still open, so trying again is refused");
    }

    #[tokio::test]
    async fn asking_twice_keeps_the_first_attempt() {
        let (_desk, jdesk, newbie, addr) = comparing().await;
        ask(newbie, jdesk.clone(), "m".into(), addr).await;
        assert!(matches!(jdesk.state(), JoinState::Compare { .. }), "{:?}", jdesk.state());
        assert!(jdesk.confirm(true));
    }

    #[test]
    fn nothing_to_approve_before_the_digits() {
        let desk = Desk::default();
        let _rx = desk.begin(&Ask { id: "x".into(), name: "x".into(), commit: String::new() }).unwrap();
        assert!(!desk.decide(Decision::Approve, ""));
    }
}
