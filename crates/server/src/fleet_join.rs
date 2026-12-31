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

use crate::fleet_link::{connect, Frames, Hub};
use crate::join::{Agreed, Joiner, Key, Member};
use crate::link::{self, Password};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;

const PROLOGUE: &[u8] = b"hashheater-fleet-join-1";
/// How long a request stays open for the person to look at it.
pub const OPEN_FOR: Duration = Duration::from_secs(120);
/// After this long a request nobody has approved gives way to another one:
/// time to walk over to this machine, and not longer.
const GIVES_WAY_AFTER: Duration = Duration::from_secs(60);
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
    /// Approved here; the joiner hasn't confirmed yet.
    pub approved: bool,
    pub expires_in_s: u64,
}

struct Open {
    req: Request,
    started: Instant,
    tx: watch::Sender<Option<Decision>>,
    /// Which attempt this is: only it may change or end it.
    serial: u64,
    from: IpAddr,
}

#[derive(Default)]
struct DeskState {
    open: Option<Open>,
    last_start: Option<Instant>,
    /// By address: the id is what the asker says it is.
    blocked: HashSet<IpAddr>,
    /// Attempts that stopped before the digits (possible guessing).
    abandoned: u32,
    next: u64,
    /// How far tests are ahead of the clock.
    #[cfg(test)]
    ahead: Duration,
}

impl DeskState {
    fn now(&self) -> Instant {
        #[cfg(test)]
        return Instant::now() + self.ahead;
        #[cfg(not(test))]
        Instant::now()
    }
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
        let now = s.now();
        let request = s
            .open
            .as_ref()
            .filter(|o| now - o.started <= OPEN_FOR)
            .map(|o| Request { expires_in_s: OPEN_FOR.saturating_sub(now - o.started).as_secs(), ..o.req.clone() });
        DeskView { request, abandoned: s.abandoned }
    }

    /// The person decided (on this machine) about the request showing
    /// `digits`. Refused unless those are the open request's digits, so an
    /// approval can't land on another request than the one compared.
    pub fn decide(&self, d: Decision, digits: &str) -> bool {
        let mut s = self.s.lock().unwrap_or_else(|e| e.into_inner());
        let now = s.now();
        let Some(o) = s.open.as_mut() else { return false };
        if now - o.started > OPEN_FOR || o.req.digits.as_deref() != Some(digits) {
            return false;
        }
        let from = o.from;
        o.req.approved = d == Decision::Approve;
        let _ = o.tx.send(Some(d));
        if d == Decision::Block {
            s.blocked.insert(from);
        }
        true
    }

    /// A new attempt from `ask`: refused while another has its time, within
    /// [`START_EVERY`] of the last start, or from a blocked machine.
    fn begin(&self, ask: &Ask, from: IpAddr) -> anyhow::Result<(u64, watch::Receiver<Option<Decision>>)> {
        let mut s = self.s.lock().unwrap_or_else(|e| e.into_inner());
        let now = s.now();
        if let Some(o) = &s.open {
            let its_time = if o.req.approved { OPEN_FOR } else { GIVES_WAY_AFTER };
            anyhow::ensure!(now - o.started > its_time, "another request is open");
        }
        anyhow::ensure!(s.last_start.is_none_or(|t| now - t >= START_EVERY), "too soon, try again in a few seconds");
        anyhow::ensure!(!s.blocked.contains(&from), "blocked");
        s.last_start = Some(now);
        let (tx, rx) = watch::channel(None);
        let req = Request {
            name: ask.name.chars().take(60).collect(),
            id: ask.id.chars().take(64).collect(),
            digits: None,
            approved: false,
            expires_in_s: OPEN_FOR.as_secs(),
        };
        s.next += 1;
        let serial = s.next;
        s.open = Some(Open { req, started: now, tx, serial, from });
        Ok((serial, rx))
    }

    fn set_digits(&self, serial: u64, d: &str) {
        let mut s = self.s.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(o) = s.open.as_mut().filter(|o| o.serial == serial) {
            o.req.digits = Some(d.to_string());
        }
    }

    /// The password goes out now: from here on the approval can't be taken
    /// back. False when it isn't (or no longer) approved.
    fn close_approved(&self, serial: u64) -> bool {
        let mut s = self.s.lock().unwrap_or_else(|e| e.into_inner());
        s.open.take_if(|o| o.serial == serial && o.req.approved).is_some()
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

/// The member's side of `/api/fleet/join`.
pub async fn serve(hub: Arc<Hub>, desk: Arc<Desk>, from: IpAddr, ws: axum::extract::ws::WebSocket) {
    let mut ws = Frames::answering(ws);
    let Ok(raw) = ws.recv_within(STEP).await else { return };
    let Ok(ask) = serde_json::from_slice::<Ask>(&raw) else { return };
    let Some((_, fleet)) = hub.key_now() else { return };
    // A refused attempt leaves the open one alone.
    let (serial, mut decided) = match desk.begin(&ask, from) {
        Ok(x) => x,
        Err(e) => {
            tracing::info!("fleet join request refused: {e}");
            return;
        }
    };
    let mut reached = false;
    let result = async {
        let (member, pk) = Member::answer(unhex(&ask.commit)?);
        ws.send(serde_json::to_vec(&KeyMsg { key: hex(&pk) })?).await?;
        let reveal: KeyMsg = serde_json::from_slice(&ws.recv_within(STEP).await?)?;
        let agreed = member.finish(&unhex(&reveal.key)?)?;
        reached = true;
        desk.set_digits(serial, &agreed.digits);
        // The person decides here, and may take an approval back until the
        // joiner has confirmed too: only then does it send its first session
        // message. It can also go away (it said no).
        let mut hello: Option<Vec<u8>> = None;
        let deadline = tokio::time::Instant::now() + OPEN_FOR;
        let first = loop {
            if matches!(*decided.borrow_and_update(), Some(Decision::Reject | Decision::Block)) {
                anyhow::bail!("not approved");
            }
            if let Some(first) = hello.take_if(|_| desk.close_approved(serial)) {
                break first;
            }
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => {
                    // Say which side didn't finish: it's what one needs to know.
                    if matches!(*decided.borrow(), Some(Decision::Approve)) {
                        anyhow::bail!("approved here, but {} didn't confirm the digits in time", ask.name)
                    }
                    anyhow::bail!("nobody approved it here in time")
                }
                changed = decided.changed() => changed?,
                got = ws.recv_within(OPEN_FOR), if hello.is_none() => hello = Some(got?),
            }
        };
        // This machine may have left its fleet since the request came, and
        // the approval was not for another one.
        let password = hub.password().filter(|_| hub.key_now().is_some_and(|(_, now)| now == fleet));
        let password = password.ok_or_else(|| anyhow::anyhow!("not in that fleet any more"))?;
        let (mut s, answer) = link::respond(&agreed.key, PROLOGUE, &first)?;
        ws.send(answer).await?;
        ws.send(s.seal(password.display().as_bytes())?).await?;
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
        let mut ws = match connect(&addr, "/api/fleet/join").await {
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
        ws.send(serde_json::to_vec(&me)?).await?;
        // Closed without an answer: another request is open there, the last one
        // was seconds ago, or this machine is blocked.
        let answer = ws
            .recv_within(STEP)
            .await
            .map_err(|_| anyhow::anyhow!("{member} isn't taking requests right now; try again in a few seconds"))?;
        let theirs: KeyMsg = serde_json::from_slice(&answer)?;
        let (pk, agreed): (Key, Agreed) = joiner.reveal(&unhex(&theirs.key)?)?;
        ws.send(serde_json::to_vec(&KeyMsg { key: hex(&pk) })?).await?;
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
        .map_err(|_| anyhow::anyhow!("nobody answered here within {} minutes; ask again", OPEN_FOR.as_secs() / 60))?;
        anyhow::ensure!(same, "the digits weren't confirmed here");
        desk.set(JoinState::Waiting { member: member.clone(), digits: agreed.digits.clone() });
        let (init, first) = link::Initiator::start(&agreed.key, PROLOGUE)?;
        ws.send(first).await?;
        let answer = ws.recv_within(OPEN_FOR).await.map_err(|_| anyhow::anyhow!("not approved on {member}"))?;
        let mut s = init.finish(&answer)?;
        let sealed = ws.recv_within(STEP).await?;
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
    use crate::fleet_link::tests::{new_hub, serve_ws, temp_hub, until};

    const HERE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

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

    async fn serve_member(hub: Arc<Hub>, desk: Arc<Desk>) -> String {
        serve_ws("/api/fleet/join", move |s| serve(hub.clone(), desk.clone(), HERE, s)).await
    }

    #[tokio::test]
    async fn approved_on_both_screens_the_password_arrives() {
        let p = Password::generate();
        let (member, newbie) = (temp_hub("m", &p), new_hub("n").0);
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
        let (member, newbie) = (temp_hub("m", &p), new_hub("n").0);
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
        let member = temp_hub("m", &p);
        let desk = Arc::new(Desk::default());
        let addr = serve_member(member, desk.clone()).await;
        // Start and drop attempts as fast as possible: only the first gets
        // a key back; the rest are refused for 10 s.
        let mut answered = 0;
        for _ in 0..20 {
            let mut ws = connect(&addr, "/api/fleet/join").await.unwrap().unwrap();
            let (_, commit) = Joiner::start();
            ws.send(serde_json::to_vec(&Ask { id: "x".into(), name: "x".into(), commit: hex(&commit) }).unwrap())
                .await
                .unwrap();
            if ws.recv_within(Duration::from_millis(500)).await.is_ok() {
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
        let (member, newbie) = (temp_hub("m", &Password::generate()), new_hub("n").0);
        let (desk, jdesk) = (Arc::new(Desk::default()), Arc::new(JoinDesk::default()));
        let addr = serve_member(member, desk.clone()).await;
        tokio::spawn(ask(newbie.clone(), jdesk.clone(), "m".into(), addr.clone()));
        assert!(until(|| desk.view().request.and_then(|r| r.digits).is_some()).await);
        assert!(until(|| matches!(jdesk.state(), JoinState::Compare { .. })).await);
        (desk, jdesk, newbie, addr)
    }

    #[tokio::test]
    async fn a_fleet_started_while_asking_is_kept() {
        let (desk, jdesk, newbie, _) = comparing().await;
        let own = Password::generate();
        newbie.use_password(&own).unwrap();
        let JoinState::Compare { digits, .. } = jdesk.state() else { panic!() };
        assert!(jdesk.confirm(true));
        assert!(desk.decide(Decision::Approve, &digits));

        assert!(until(|| !jdesk.busy()).await);
        assert_eq!(newbie.password(), Some(own));
        assert!(matches!(jdesk.state(), JoinState::Failed { .. }), "{:?}", jdesk.state());
    }

    #[tokio::test]
    async fn a_refused_attempt_leaves_the_open_one_alone() {
        let (desk, jdesk, newbie, addr) = comparing().await;
        let mut ws = connect(&addr, "/api/fleet/join").await.unwrap().unwrap();
        let (_, commit) = Joiner::start();
        let other = Ask { id: "other".into(), name: "other".into(), commit: hex(&commit) };
        ws.send(serde_json::to_vec(&other).unwrap()).await.unwrap();
        assert!(ws.recv_within(Duration::from_secs(2)).await.is_err(), "refused");
        assert!(desk.view().request.is_some(), "the first request disappeared");
        let digits = desk.view().request.unwrap().digits.unwrap();
        assert!(jdesk.confirm(true) && desk.decide(Decision::Approve, &digits));
        assert!(until(|| newbie.has_password()).await);
    }

    #[tokio::test]
    async fn an_approval_can_be_taken_back() {
        for back in [Decision::Reject, Decision::Block] {
            let (desk, jdesk, newbie, _) = comparing().await;
            let digits = desk.view().request.unwrap().digits.unwrap();
            assert!(desk.decide(Decision::Approve, &digits));
            tokio::time::sleep(Duration::from_millis(100)).await;

            let taken = desk.decide(back, &digits);
            jdesk.confirm(true);

            assert!(until(|| matches!(jdesk.state(), JoinState::Failed { .. } | JoinState::Joined { .. })).await);
            assert!(taken && !newbie.has_password(), "{back:?} came too late: {:?}", jdesk.state());
        }
    }

    #[test]
    fn a_blocked_machine_stays_blocked_whatever_its_id() {
        let desk = Desk::default();
        let ask = Ask { id: "x".repeat(100), name: "x".into(), commit: String::new() };
        let (serial, _rx) = desk.begin(&ask, HERE).unwrap();
        desk.set_digits(serial, "123456");
        assert!(desk.decide(Decision::Block, "123456"));
        desk.end(serial, true);
        desk.s.lock().unwrap().last_start = None;

        let renamed = Ask { id: "y".into(), ..ask };
        assert_eq!(desk.begin(&renamed, HERE).unwrap_err().to_string(), "blocked");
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
    fn an_approval_that_went_out_cannot_be_taken_back() {
        let desk = Desk::default();
        let ask = Ask { id: "n".into(), name: "n".into(), commit: String::new() };
        let (serial, _rx) = desk.begin(&ask, HERE).unwrap();
        desk.set_digits(serial, "123456");
        assert!(!desk.close_approved(serial), "nobody approved");
        assert!(desk.decide(Decision::Approve, "123456") && desk.decide(Decision::Reject, "123456"));
        assert!(!desk.close_approved(serial), "taken back in time");
        assert!(desk.decide(Decision::Approve, "123456") && desk.close_approved(serial));
        assert!(!desk.decide(Decision::Reject, "123456"), "says so when it's too late");
    }

    #[test]
    fn a_request_nobody_approves_gives_way_after_a_minute() {
        let desk = Desk::default();
        let ask = Ask { id: "n".into(), name: "n".into(), commit: String::new() };
        let mut serial = desk.begin(&ask, HERE).unwrap().0;
        desk.set_digits(serial, "123456");
        let wait = |seconds| desk.s.lock().unwrap().ahead += Duration::from_secs(seconds);

        wait(50);
        assert!(desk.begin(&ask, HERE).is_err(), "time to walk over and approve it");
        wait(20);
        assert!(desk.view().request.is_some(), "it stays while nobody else asks");
        serial = desk.begin(&ask, HERE).unwrap().0;
        desk.set_digits(serial, "654321");
        assert!(!desk.decide(Decision::Approve, "123456"), "of the one before");

        assert!(desk.decide(Decision::Approve, "654321"));
        wait(70);
        assert!(desk.begin(&ask, HERE).is_err(), "approved: it waits for the other side");
        wait(60);
        assert!(desk.begin(&ask, HERE).is_ok());
    }

    #[tokio::test]
    async fn a_member_that_left_meanwhile_hands_out_nothing() {
        let (member, newbie) = (temp_hub("m", &Password::generate()), new_hub("n").0);
        let (desk, jdesk) = (Arc::new(Desk::default()), Arc::new(JoinDesk::default()));
        let addr = serve_member(member.clone(), desk.clone()).await;
        tokio::spawn(ask(newbie.clone(), jdesk.clone(), "m".into(), addr));
        assert!(until(|| matches!(jdesk.state(), JoinState::Compare { .. })).await);
        assert!(until(|| desk.view().request.and_then(|r| r.digits).is_some()).await);
        let digits = desk.view().request.unwrap().digits.unwrap();

        member.forget_password(|| {}).unwrap();
        assert!(jdesk.confirm(true) && desk.decide(Decision::Approve, &digits));

        assert!(until(|| !jdesk.busy()).await);
        assert!(matches!(jdesk.state(), JoinState::Failed { .. }) && !newbie.has_password());
    }

    #[tokio::test]
    async fn an_approval_is_for_the_fleet_it_was_given_in() {
        let (member, newbie) = (temp_hub("m", &Password::generate()), new_hub("n").0);
        let (desk, jdesk) = (Arc::new(Desk::default()), Arc::new(JoinDesk::default()));
        let addr = serve_member(member.clone(), desk.clone()).await;
        tokio::spawn(ask(newbie.clone(), jdesk.clone(), "m".into(), addr));
        assert!(until(|| matches!(jdesk.state(), JoinState::Compare { .. })).await);
        assert!(until(|| desk.view().request.and_then(|r| r.digits).is_some()).await);
        let digits = desk.view().request.unwrap().digits.unwrap();

        assert!(desk.decide(Decision::Approve, &digits));
        member.forget_password(|| {}).unwrap();
        member.use_password(&Password::generate()).unwrap();
        assert!(jdesk.confirm(true));

        assert!(until(|| !jdesk.busy()).await);
        assert!(matches!(jdesk.state(), JoinState::Failed { .. }) && !newbie.has_password());
    }

    #[test]
    fn nothing_to_approve_before_the_digits() {
        let desk = Desk::default();
        let _rx = desk.begin(&Ask { id: "x".into(), name: "x".into(), commit: String::new() }, HERE).unwrap();
        assert!(!desk.decide(Decision::Approve, ""));
    }
}
