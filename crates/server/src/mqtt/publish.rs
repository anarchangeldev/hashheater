//! The thread that talks to the broker (like the weather's): it follows
//! the setup, connects when a broker is wanted, says what `payload` makes
//! and tries again after a wait when the connection fails. It reads the
//! latest snapshot and never holds anything the engine needs.
//!
//! What it left on the broker it takes away again when MQTT is turned off,
//! forgotten or pointed at another broker; when it can't, it says so.

use super::payload::{self, Devices, Names, State, HA_STATUS};
use super::{Link, Mqtt, Setup, Why};
use crate::engine::LatestSnapshot;
use hashheater_core::workload::Mode;
use rumqttc::{AsyncClient, ConnectionError, Event, EventLoop, LastWill, MqttOptions, Outgoing, Packet, QoS};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// The state is said again at least this often.
const STATE_EVERY: Duration = Duration::from_secs(10);
/// The wait after the first failed try; doubled with each further one.
pub const FIRST_WAIT: Duration = Duration::from_secs(5);
const LONGEST_WAIT: Duration = Duration::from_secs(60);
/// How long the last words to a broker may take, connecting included.
const GOODBYE_WITHIN: Duration = Duration::from_secs(2);
/// Messages waiting to go out: all of discovery fits several times.
const QUEUE: usize = 128;

/// How long to wait before trying again after `failures` in a row.
fn wait_after(failures: u32, first: Duration) -> Duration {
    first.saturating_mul(1 << failures.saturating_sub(1).min(8)).min(LONGEST_WAIT.max(first))
}

fn why(e: &ConnectionError) -> Why {
    match e {
        ConnectionError::ConnectionRefused(_) => Why::Refused,
        ConnectionError::Io(_) | ConnectionError::NetworkTimeout | ConnectionError::FlushTimeout => Why::Unreachable,
        _ => Why::Broke,
    }
}

/// What one wants to see in Home Assistant at once: mode, running, guard fine.
type Glance = (Mode, bool, bool);

/// What a broker was told since this thread began to talk to it. Kept over
/// reconnects, not over a restart of HashHeater.
#[derive(Default)]
struct Told {
    /// The devices seen with a temperature.
    devices: Devices,
    /// Discovery as the broker has it, topic → payload.
    configs: BTreeMap<String, String>,
    state: Option<(Glance, Instant)>,
    /// Everything is to be said again: a new connection, or Home Assistant started.
    again: bool,
}

impl Told {
    /// Is there anything to say: all of it again, nothing said yet, long
    /// ago, or something one wants to see at once has changed.
    fn due(&self, glance: Glance, now: Instant) -> bool {
        self.again || self.state.is_none_or(|(last, at)| last != glance || now.duration_since(at) >= STATE_EVERY)
    }
}

/// The talking to one broker.
struct Session<'a> {
    client: AsyncClient,
    names: &'a Names,
    told: Told,
}

impl Session<'_> {
    fn retained(&self, topic: &str, payload: &str) -> bool {
        self.client.try_publish(topic, QoS::AtLeastOnce, true, payload).is_ok()
    }

    /// When something is due: the discovery messages that changed (all of
    /// them when everything is said again), then the state. What didn't fit
    /// in the queue is said next time.
    fn say(&mut self, latest: &LatestSnapshot, now: Instant) {
        let Some(snapshot) = latest.borrow().clone() else { return };
        let w = &snapshot.workload;
        let glance = (w.mode, w.running, w.guard.is_ok());
        if !self.told.due(glance, now) {
            return;
        }

        let snapshot = payload::for_broker(&snapshot);
        payload::notice(&mut self.told.devices, &snapshot);
        for (topic, payload) in payload::discovery(self.names, &self.told.devices) {
            let payload = payload.to_string();
            if self.told.again || self.told.configs.get(&topic) != Some(&payload) {
                if !self.retained(&topic, &payload) {
                    return;
                }
                self.told.configs.insert(topic, payload);
            }
        }
        if self.told.again && !self.retained(&self.names.availability(), "online") {
            return;
        }
        self.told.again = false;
        let json = serde_json::to_vec(&State::of(&snapshot)).unwrap_or_default();
        if self.client.try_publish(self.names.state(), QoS::AtMostOnce, false, json).is_ok() {
            self.told.state = Some((glance, now));
        }
    }

    /// Every topic this machine may have left a retained message on, each
    /// with the empty message that takes it away.
    fn take_back(&mut self, latest: &LatestSnapshot) -> Vec<(String, &'static str)> {
        if let Some(snapshot) = latest.borrow().as_deref().map(payload::for_broker) {
            payload::notice(&mut self.told.devices, &snapshot);
        }
        let configs = payload::discovery(self.names, &self.told.devices).into_iter().map(|(topic, _)| topic);

        configs.chain([self.names.availability()]).map(|topic| (topic, "")).collect()
    }
}

/// Say the `last` retained words through `client` and close the
/// connection. `true` once all of it went out. Never longer than
/// [`GOODBYE_WITHIN`], whatever the broker does.
async fn leave(client: &AsyncClient, events: &mut EventLoop, last: Vec<(String, &'static str)>) -> bool {
    let queued =
        last.iter().all(|(topic, payload)| client.try_publish(topic, QoS::AtLeastOnce, true, *payload).is_ok())
            && client.try_disconnect().is_ok();
    let mut out = false;
    // Until the broker closes the connection: closing it here first, with
    // its answers unread, can lose what was just sent.
    let closed = async {
        loop {
            match events.poll().await {
                Ok(Event::Outgoing(Outgoing::Disconnect)) => out = true,
                Ok(_) => {}
                Err(_) => break,
            }
        }
    };
    let _ = tokio::time::timeout(GOODBYE_WITHIN, closed).await;

    queued && out
}

/// `will`: the broker says "offline" for this machine when the connection breaks.
fn options(setup: &Setup, names: &Names, will: bool) -> MqttOptions {
    let mut options = MqttOptions::new(format!("hashheater-{}", names.id), setup.host.to_string(), setup.port);
    options.set_keep_alive(Duration::from_secs(30));
    if will {
        options.set_last_will(LastWill::new(names.availability(), "offline", QoS::AtLeastOnce, true));
    }
    if !setup.user.is_empty() {
        options.set_credentials(&setup.user, &setup.password);
    }

    options
}

/// Never done, where a closed channel would be done at once.
async fn changed<T>(rx: &mut watch::Receiver<T>) {
    if rx.changed().await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// What the thread goes by, besides the setup.
struct Following<'a> {
    mqtt: &'a Mqtt,
    names: &'a Names,
    latest: LatestSnapshot,
    first_wait: Duration,
    changes: watch::Receiver<(u64, Option<Setup>)>,
    stop: watch::Receiver<bool>,
}

impl Following<'_> {
    /// Talk to `setup`'s broker until the setup changes (`true`) or it is
    /// time to stop (`false`).
    async fn talk(&mut self, setup: &Setup) -> bool {
        let (mqtt, names) = (self.mqtt, self.names);
        let (client, mut events) = AsyncClient::new(options(setup, names, true), QUEUE);
        let mut session = Session { client, names, told: Told::default() };
        let (mut connected, mut failures, mut again_at) = (None::<Instant>, 0, None::<tokio::time::Instant>);
        // A refused login is not tried again: each try sends the password.
        let mut refused = false;
        mqtt.tell(|s| s.link = Link::Connecting);

        loop {
            tokio::select! {
                event = events.poll(), if again_at.is_none() && !refused => match event {
                    Ok(Event::Incoming(Packet::ConnAck(_))) => {
                        connected = Some(Instant::now());
                        // In Home Assistant again, and meant to be.
                        mqtt.tell(|s| *s = super::Status { link: Link::Connected, left_behind: false });
                        let _ = session.client.try_subscribe(HA_STATUS, QoS::AtMostOnce);
                        session.told.again = true;
                        session.say(&self.latest, Instant::now());
                    }
                    // Home Assistant started: it wants to hear everything again.
                    Ok(Event::Incoming(Packet::Publish(p))) if p.topic == HA_STATUS && &p.payload[..] == b"online" => {
                        session.told.again = true;
                        session.say(&self.latest, Instant::now());
                    }
                    Ok(_) => {}
                    Err(e) => {
                        // Only a connection that held is a new beginning: a broker that
                        // lets in and drops at once must not get the password every few seconds.
                        if connected.take().is_some_and(|at| at.elapsed() > wait_after(u32::MAX, self.first_wait)) {
                            failures = 0;
                        }
                        failures += 1;
                        let why = why(&e);
                        mqtt.tell(|s| s.link = Link::Failed(why));
                        refused = why == Why::Refused;
                        again_at = Some(tokio::time::Instant::now() + wait_after(failures, self.first_wait));
                    }
                },
                _ = async { tokio::time::sleep_until(again_at.unwrap_or_else(tokio::time::Instant::now)).await }, if again_at.is_some() => {
                    again_at = None;
                }
                _ = changed(&mut self.latest), if connected.is_some() => session.say(&self.latest, Instant::now()),
                _ = changed(&mut self.changes) => {
                    let (change, now) = self.changes.borrow_and_update().clone();
                    let now = now.and_then(Setup::wanted);
                    // Saved again as it is: the way to say "try that login once more".
                    if now.as_ref() == Some(setup) && !refused {
                        mqtt.done_with(Some(change));
                        continue;
                    }
                    // The same broker is told anew by the next connection; any other
                    // end is the end of this machine at this broker.
                    if !now.is_some_and(|now| (now.host, now.port) == (setup.host, setup.port)) {
                        let last = session.take_back(&self.latest);
                        let gone = if connected.is_some() {
                            leave(&session.client, &mut events, last).await
                        } else if refused {
                            false
                        } else {
                            let (client, mut events) = AsyncClient::new(options(setup, names, false), QUEUE);

                            leave(&client, &mut events, last).await
                        };
                        mqtt.tell(|s| s.left_behind = !gone);
                    }

                    return true;
                }
                _ = changed(&mut self.stop) => {
                    if connected.is_some() {
                        leave(&session.client, &mut events, vec![(names.availability(), "offline")]).await;
                    }

                    return false;
                }
            }
        }
    }
}

/// Follow the setup until `stop`.
pub async fn run(mqtt: Mqtt, names: Names, latest: LatestSnapshot, first_wait: Duration, stop: watch::Receiver<bool>) {
    let changes = mqtt.changes();
    let mut following = Following { mqtt: &mqtt, names: &names, latest, first_wait, changes, stop };
    loop {
        // The one receiver sees every change: none can land between
        // reading the setup and waiting for the next.
        let (change, setup) = following.changes.borrow_and_update().clone();
        mqtt.done_with(Some(change));
        match setup.and_then(Setup::wanted) {
            Some(setup) => {
                if !following.talk(&setup).await {
                    break;
                }
            }
            None => {
                mqtt.tell(|s| s.link = Link::Off);
                tokio::select! { _ = changed(&mut following.changes) => {}, _ = changed(&mut following.stop) => break }
            }
        }
    }
    mqtt.done_with(None);
    mqtt.tell(|s| s.link = Link::Off);
}

/// The running thread. `stop` it at the end, so the broker hears "offline".
pub struct Thread {
    stop: watch::Sender<bool>,
    thread: std::thread::JoinHandle<()>,
}

pub fn spawn(mqtt: Mqtt, names: Names, latest: LatestSnapshot) -> std::io::Result<Thread> {
    let (stop, asked) = watch::channel(false);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let run = move || runtime.block_on(run(mqtt, names, latest, FIRST_WAIT, asked));
    let thread = std::thread::Builder::new().name("hashheater-mqtt".into()).spawn(run)?;

    Ok(Thread { stop, thread })
}

impl Thread {
    /// Say goodbye to the broker and wait until that is done.
    pub fn stop(self) {
        let _ = self.stop.send(true);
        let patience = Instant::now() + GOODBYE_WITHIN + Duration::from_secs(1);
        while !self.thread.is_finished() && Instant::now() < patience {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::payload::tests::{discovered, names, snapshot};
    use super::super::Status;
    use super::*;
    use bytes::BytesMut;
    use hashheater_core::snapshot::Snapshot;
    use rumqttc::{ConnAck, ConnectReturnCode, PingResp, PubAck, Publish, SubAck, SubscribeReasonCode};
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::broadcast;

    /// What the stand-in does to the clients connected to it.
    #[derive(Debug, Clone)]
    enum Do {
        /// Publish this to them.
        Say(&'static str, &'static str),
        Drop,
    }

    /// How the stand-in behaves.
    #[derive(Clone, Copy)]
    struct Manner {
        answer: ConnectReturnCode,
        /// Lets a client in and closes the connection at once.
        drops: bool,
        /// Never closes a connection, whatever the client says.
        clings: bool,
    }

    const POLITE: Manner = Manner { answer: ConnectReturnCode::Success, drops: false, clings: false };

    /// A stand-in for a broker, on this machine inside the test: it reads
    /// what a client sends with the client library's own reader, answers
    /// what a broker must, and keeps everything it was sent.
    pub(crate) struct Broker {
        pub port: u16,
        got: Arc<Mutex<Vec<Packet>>>,
        act: broadcast::Sender<Do>,
    }

    impl Broker {
        pub(crate) async fn start() -> Self {
            Self::with(POLITE).await
        }

        async fn with(manner: Manner) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let got = Arc::new(Mutex::new(Vec::new()));
            let (act, _) = broadcast::channel(8);
            let (kept, acts) = (got.clone(), act.clone());
            tokio::spawn(async move {
                while let Ok((socket, _)) = listener.accept().await {
                    tokio::spawn(serve(socket, manner, kept.clone(), acts.subscribe()));
                }
            });

            Self { port, got, act }
        }

        pub(crate) fn setup(&self) -> Setup {
            let (user, password) = ("heater".into(), "broker-pw-marker".into());

            Setup { enabled: true, host: [127, 0, 0, 1].into(), port: self.port, user, password }
        }

        pub(crate) fn got(&self) -> Vec<Packet> {
            self.got.lock().unwrap().clone()
        }

        fn connects(&self) -> usize {
            self.got().iter().filter(|p| matches!(p, Packet::Connect(_))).count()
        }

        /// Everything published so far, (topic, payload, retained).
        pub(crate) fn published(&self) -> Vec<(String, String, bool)> {
            let text = |p: &Publish| (p.topic.clone(), String::from_utf8_lossy(&p.payload).into_owned(), p.retain);

            self.got().iter().filter_map(|p| if let Packet::Publish(p) = p { Some(text(p)) } else { None }).collect()
        }

        /// Wait until what was published makes `seen` true.
        pub(crate) async fn until(&self, what: &str, seen: impl Fn(&[(String, String, bool)]) -> bool) {
            let published = || seen(&self.published());
            if !soon(published).await {
                let topics: Vec<_> = self.published().into_iter().map(|(t, p, _)| (t, p.len())).collect();
                panic!("never happened: {what}; published: {topics:?}");
            }
        }

        async fn until_state(&self) {
            self.until("a state", |p| states(p) > 0).await;
        }
    }

    /// Wait, not for ever, until `happened`.
    async fn soon(happened: impl Fn() -> bool) -> bool {
        let waiting = async {
            while !happened() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };

        tokio::time::timeout(Duration::from_secs(10), waiting).await.is_ok()
    }

    async fn serve(
        mut socket: tokio::net::TcpStream,
        manner: Manner,
        got: Arc<Mutex<Vec<Packet>>>,
        mut act: broadcast::Receiver<Do>,
    ) {
        let (mut read, mut out) = (BytesMut::new(), BytesMut::new());
        loop {
            let mut close = false;
            while let Ok(packet) = Packet::read(&mut read, 64 * 1024) {
                got.lock().unwrap().push(packet.clone());
                match packet {
                    Packet::Connect(_) => {
                        _ = ConnAck::new(manner.answer, false).write(&mut out);
                        close = manner.drops;
                    }
                    Packet::Publish(p) if p.qos == QoS::AtLeastOnce => _ = PubAck::new(p.pkid).write(&mut out),
                    Packet::Subscribe(s) => {
                        _ = SubAck::new(s.pkid, vec![SubscribeReasonCode::Success(QoS::AtMostOnce)]).write(&mut out)
                    }
                    Packet::PingReq => _ = PingResp.write(&mut out),
                    Packet::Disconnect => close = !manner.clings,
                    _ => {}
                }
            }
            if socket.write_all(&out.split()).await.is_err() || close {
                return;
            }
            tokio::select! {
                n = socket.read_buf(&mut read) => if n.unwrap_or(0) == 0 { return },
                todo = act.recv() => match todo {
                    Ok(Do::Say(topic, payload)) => _ = Publish::new(topic, QoS::AtMostOnce, payload).write(&mut out),
                    _ => return,
                },
            }
        }
    }

    /// The publisher running against `mqtt`, with a snapshot to change and
    /// the way to stop it.
    struct Running {
        snapshot: watch::Sender<Option<Arc<Snapshot>>>,
        stop: watch::Sender<bool>,
        task: tokio::task::JoinHandle<()>,
    }

    const QUICK: Duration = Duration::from_millis(20);

    fn start(mqtt: &Mqtt, first_wait: Duration) -> Running {
        let (snapshot, latest) = watch::channel(Some(Arc::new(snapshot())));
        let (stop, asked) = watch::channel(false);
        let task = tokio::spawn(run(mqtt.clone(), names(), latest, first_wait, asked));

        Running { snapshot, stop, task }
    }

    async fn connected_to(broker: &Broker, first_wait: Duration) -> (Mqtt, Running) {
        let mqtt = Mqtt::default();
        mqtt.set(Some(broker.setup())).unwrap();
        let running = start(&mqtt, first_wait);
        broker.until_state().await;

        (mqtt, running)
    }

    fn heating() -> Option<Arc<Snapshot>> {
        let mut heating = snapshot();
        heating.workload.mode = Mode::Heat;

        Some(Arc::new(heating))
    }

    const AVAILABILITY: &str = "hashheater/0a1b2c3d/availability";

    fn is<'a>(topic: &'a str, payload: &'a str) -> impl Fn(&(String, String, bool)) -> bool + 'a {
        move |(t, p, _)| t == topic && p == payload
    }

    fn states(published: &[(String, String, bool)]) -> usize {
        published.iter().filter(|(topic, ..)| topic.ends_with("/state")).count()
    }

    /// Every retained message of this machine at the broker was taken away
    /// with an empty retained one, availability included.
    fn all_taken_back(published: &[(String, String, bool)]) -> bool {
        let configs = discovered(&payload::for_broker(&snapshot())).into_iter().map(|d| d.0);

        configs.chain([AVAILABILITY.to_string()]).all(|topic| {
            let last = published.iter().rfind(|(t, ..)| *t == topic);
            last.is_some_and(|(_, payload, retained)| payload.is_empty() && *retained)
        })
    }

    #[test]
    fn the_wait_doubles_up_to_a_minute() {
        let waits: Vec<_> = (1..=6).map(|n| wait_after(n, FIRST_WAIT).as_secs()).collect();

        assert_eq!(waits, [5, 10, 20, 40, 60, 60]);
        assert_eq!(wait_after(u32::MAX, FIRST_WAIT), LONGEST_WAIT);
    }

    #[test]
    fn the_state_is_said_every_ten_seconds_and_at_once_when_the_mode_changes() {
        let (off, heat) = ((Mode::Off, false, true), (Mode::Heat, false, true));
        let then = Instant::now();
        let told = Told { state: Some((off, then)), ..Default::default() };

        assert!(Told::default().due(off, then), "the first one");
        assert!(!told.due(off, then + Duration::from_secs(9)));
        assert!(told.due(off, then + Duration::from_secs(10)));
        assert!(told.due(heat, then + Duration::from_secs(1)));
        assert!(Told { again: true, ..told }.due(off, then), "everything again");
    }

    #[tokio::test]
    async fn without_a_broker_or_turned_off_nothing_connects() {
        let broker = Broker::start().await;
        let mqtt = Mqtt::default();
        let running = start(&mqtt, QUICK);
        mqtt.set(Some(Setup { enabled: false, ..broker.setup() })).unwrap();

        tokio::time::sleep(Duration::from_millis(150)).await;

        assert!(broker.got().is_empty(), "{:?}", broker.got());
        assert_eq!(mqtt.status(), Status::default());
        running.stop.send(true).unwrap();
        running.task.await.unwrap();
    }

    #[tokio::test]
    async fn discovery_is_retained_then_online_then_the_state_which_is_not() {
        let broker = Broker::start().await;
        let (mqtt, _running) = connected_to(&broker, QUICK).await;
        let published = broker.published();
        let discovery = discovered(&payload::for_broker(&snapshot()));

        for (i, (topic, payload)) in discovery.iter().enumerate() {
            assert_eq!(published[i], (topic.clone(), payload.to_string(), true));
        }
        assert_eq!(published[discovery.len()], (AVAILABILITY.to_string(), "online".to_string(), true));
        let (topic, state, retained) = &published[discovery.len() + 1];
        assert_eq!((topic.as_str(), *retained), ("hashheater/0a1b2c3d/state", false));
        assert_eq!(serde_json::from_str::<serde_json::Value>(state).unwrap()["room_c"], 20.3);
        assert_eq!(mqtt.status().link, Link::Connected);
    }

    #[tokio::test]
    async fn the_broker_gets_the_user_a_last_will_and_one_subscription() {
        let broker = Broker::start().await;
        let _running = connected_to(&broker, QUICK).await;

        let Some(Packet::Connect(connect)) = broker.got().into_iter().next() else { panic!("no connect first") };
        let will = connect.last_will.unwrap();
        assert_eq!((will.topic.as_str(), &will.message[..], will.retain), (AVAILABILITY, &b"offline"[..], true));
        let login = connect.login.unwrap();
        assert_eq!((login.username.as_str(), login.password.as_str()), ("heater", "broker-pw-marker"));
        assert_eq!(connect.client_id, "hashheater-0a1b2c3d");
        let subscribed: Vec<String> = broker
            .got()
            .into_iter()
            .filter_map(|p| if let Packet::Subscribe(s) = p { Some(s.filters) } else { None })
            .flatten()
            .map(|filter| filter.path)
            .collect();
        assert_eq!(subscribed, [HA_STATUS], "it listens for Home Assistant starting and for nothing else");
    }

    #[tokio::test]
    async fn when_home_assistant_starts_it_hears_everything_again() {
        let broker = Broker::start().await;
        let _running = connected_to(&broker, QUICK).await;
        let room = |p: &[(String, String, bool)]| p.iter().filter(|(t, ..)| t.ends_with("/room_c/config")).count();
        assert_eq!(room(&broker.published()), 1);

        broker.act.send(Do::Say(HA_STATUS, "online")).unwrap();

        broker.until("discovery again", |p| room(p) == 2).await;
        broker
            .until("online and the state again", |p| {
                p.iter().filter(|m| is(AVAILABILITY, "online")(m)).count() == 2 && states(p) == 2
            })
            .await;
    }

    #[tokio::test]
    async fn anything_else_that_comes_in_does_nothing() {
        let broker = Broker::start().await;
        let (_mqtt, running) = connected_to(&broker, QUICK).await;
        let before = broker.published().len();

        for (topic, payload) in [
            (HA_STATUS, "offline"),
            (HA_STATUS, ""),
            ("hashheater/0a1b2c3d/set/mode", "heat"),
            ("some/topic", "online"),
        ] {
            broker.act.send(Do::Say(topic, payload)).unwrap();
        }
        // The next thing said comes after all of them were read.
        running.snapshot.send(heating()).unwrap();
        broker.until("the new mode", |p| states(p) == 2).await;

        let published = broker.published();
        assert_eq!(published.len(), before + 1, "one state and nothing else: {:?}", &published[before..]);
        assert!(published[before].1.contains(r#""mode":"heat""#), "as the snapshot says, not as the broker said");
    }

    #[tokio::test]
    async fn a_change_of_mode_is_said_at_once_and_nothing_is_said_in_between() {
        let broker = Broker::start().await;
        let (_mqtt, running) = connected_to(&broker, QUICK).await;
        let said = broker.published().len();

        for _ in 0..5 {
            running.snapshot.send(Some(Arc::new(snapshot()))).unwrap();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(broker.published().len(), said, "a snapshot that says nothing new is not said");

        running.snapshot.send(heating()).unwrap();

        broker
            .until("the new mode", |p| {
                p.iter().any(|(t, s, _)| t.ends_with("/state") && s.contains(r#""mode":"heat""#))
            })
            .await;
        assert_eq!(broker.published().len(), said + 1, "discovery did not change, so it is not said again");
    }

    #[tokio::test]
    async fn a_device_without_a_reading_for_once_keeps_its_entity() {
        let broker = Broker::start().await;
        let (_mqtt, running) = connected_to(&broker, QUICK).await;
        let said = broker.published().len();
        let mut silent = snapshot();
        silent.workload.mode = Mode::Heat;
        silent.devices.iter_mut().for_each(|d| d.temp_c = None);

        running.snapshot.send(Some(Arc::new(silent))).unwrap();

        broker.until("the next state", |p| states(p) == 2).await;
        let after = &broker.published()[said..];
        assert_eq!(after.len(), 1, "no entity is taken out or sent again: {after:?}");
        assert!(after[0].1.contains(r#""devices":{}"#), "{}", after[0].1);
    }

    #[tokio::test]
    async fn turning_it_off_takes_the_machine_out_of_home_assistant() {
        let broker = Broker::start().await;
        let (mqtt, _running) = connected_to(&broker, QUICK).await;

        let change = mqtt.set(Some(Setup { enabled: false, ..broker.setup() })).unwrap();
        mqtt.settled(change).await;

        assert!(all_taken_back(&broker.published()), "{:?}", broker.published());
        assert!(soon(|| broker.got().contains(&Packet::Disconnect)).await, "the connection is closed");
        assert_eq!(mqtt.status(), Status { link: Link::Off, left_behind: false });
        assert_eq!(broker.connects(), 1);
    }

    #[tokio::test]
    async fn forgetting_the_broker_does_the_same() {
        let broker = Broker::start().await;
        let (mqtt, _running) = connected_to(&broker, QUICK).await;

        let change = mqtt.set(None).unwrap();
        mqtt.settled(change).await;

        assert!(all_taken_back(&broker.published()), "{:?}", broker.published());
        assert!(!mqtt.status().left_behind);
    }

    #[tokio::test]
    async fn turned_off_while_the_connection_is_down_it_connects_once_more_to_take_itself_out() {
        let broker = Broker::start().await;
        let (mqtt, _running) = connected_to(&broker, Duration::from_secs(30)).await;
        broker.act.send(Do::Drop).unwrap();
        assert!(soon(|| matches!(mqtt.status().link, Link::Failed(_))).await, "{:?}", mqtt.status());

        let change = mqtt.set(None).unwrap();
        mqtt.settled(change).await;

        assert!(all_taken_back(&broker.published()), "{:?}", broker.published());
        assert_eq!((broker.connects(), mqtt.status()), (2, Status::default()));
        let Some(Packet::Connect(cleaning)) = broker.got().into_iter().rfind(|p| matches!(p, Packet::Connect(_)))
        else {
            panic!()
        };
        assert_eq!(cleaning.last_will, None, "a will would put the availability back");
    }

    #[tokio::test]
    async fn a_broker_that_cannot_be_reached_any_more_leaves_the_machine_in_home_assistant_and_that_is_said() {
        let broker = Broker::start().await;
        let nobody = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
        let mqtt = Mqtt::default();
        mqtt.set(Some(Setup { port: nobody, ..broker.setup() })).unwrap();
        let _running = start(&mqtt, Duration::from_secs(30));
        assert!(soon(|| mqtt.status().link == Link::Failed(Why::Unreachable)).await, "{:?}", mqtt.status());

        let change = mqtt.set(None).unwrap();
        mqtt.settled(change).await;

        assert_eq!(mqtt.status(), Status { link: Link::Off, left_behind: true });

        // Set up again and connected, it is where it is meant to be.
        mqtt.set(Some(broker.setup())).unwrap();
        broker.until_state().await;
        assert!(!mqtt.status().left_behind);
    }

    #[tokio::test]
    async fn another_broker_is_followed_without_a_restart_and_the_first_is_cleaned() {
        let (first, second) = (Broker::start().await, Broker::start().await);
        let (mqtt, _running) = connected_to(&first, QUICK).await;

        mqtt.set(Some(second.setup())).unwrap();

        second.until_state().await;
        assert!(all_taken_back(&first.published()), "{:?}", first.published());
    }

    #[tokio::test]
    async fn another_user_at_the_same_broker_takes_nothing_out() {
        let broker = Broker::start().await;
        let (mqtt, _running) = connected_to(&broker, QUICK).await;

        mqtt.set(Some(Setup { user: "another".into(), ..broker.setup() })).unwrap();

        assert!(soon(|| broker.connects() == 2).await);
        broker.until("the state again", |p| states(p) == 2).await;
        assert!(!broker.published().iter().any(|(t, p, _)| t.ends_with("/config") && p.is_empty()));
    }

    #[tokio::test]
    async fn stopping_says_offline_and_leaves_the_device_in_home_assistant() {
        let broker = Broker::start().await;
        let (_mqtt, running) = connected_to(&broker, QUICK).await;

        running.stop.send(true).unwrap();
        running.task.await.unwrap();

        let published = broker.published();
        assert!(is(AVAILABILITY, "offline")(published.last().unwrap()), "{published:?}");
        assert!(!published.iter().any(|(t, p, _)| t.ends_with("/config") && p.is_empty()), "nothing is taken out");
        assert!(broker.got().contains(&Packet::Disconnect));
    }

    #[tokio::test]
    async fn a_broker_that_never_closes_does_not_hold_up_the_goodbye() {
        let broker = Broker::with(Manner { clings: true, ..POLITE }).await;
        let (_mqtt, running) = connected_to(&broker, QUICK).await;
        let asked = Instant::now();

        running.stop.send(true).unwrap();
        tokio::time::timeout(GOODBYE_WITHIN + Duration::from_secs(1), running.task).await.expect("it ends").unwrap();

        assert!(asked.elapsed() >= GOODBYE_WITHIN, "it did wait for the broker to close");
        assert!(broker.published().iter().any(is(AVAILABILITY, "offline")));
    }

    #[tokio::test]
    async fn a_connection_that_drops_is_made_again_and_everything_said_again() {
        let broker = Broker::start().await;
        let (mqtt, _running) = connected_to(&broker, QUICK).await;

        broker.act.send(Do::Drop).unwrap();

        broker.until("online twice", |p| p.iter().filter(|m| is(AVAILABILITY, "online")(m)).count() == 2).await;
        let configs = broker.published().iter().filter(|(t, ..)| t.ends_with("/room_c/config")).count();
        assert_eq!((broker.connects(), configs), (2, 2));
        assert_eq!(mqtt.status().link, Link::Connected);
    }

    #[tokio::test]
    async fn a_broker_that_lets_in_and_drops_is_tried_ever_more_slowly() {
        let broker = Broker::with(Manner { drops: true, ..POLITE }).await;
        let mqtt = Mqtt::default();
        mqtt.set(Some(broker.setup())).unwrap();
        let _running = start(&mqtt, QUICK);

        tokio::time::sleep(Duration::from_millis(400)).await;

        // After 0, 20, 60, 140 and 300 ms; every 20 ms would be twenty times.
        let tries = broker.connects();
        assert!((3..=6).contains(&tries), "the password went out {tries} times");
    }

    #[tokio::test]
    async fn a_refusal_of_any_kind_is_not_tried_again() {
        use ConnectReturnCode::{
            BadClientId, BadUserNamePassword, NotAuthorized, RefusedProtocolVersion, ServiceUnavailable,
        };
        for answer in [BadUserNamePassword, NotAuthorized, ServiceUnavailable, BadClientId, RefusedProtocolVersion] {
            let refusing = Broker::with(Manner { answer, ..POLITE }).await;
            let mqtt = Mqtt::default();
            mqtt.set(Some(refusing.setup())).unwrap();
            let _running = start(&mqtt, QUICK);
            assert!(soon(|| mqtt.status().link == Link::Failed(Why::Refused)).await, "{answer:?}: {:?}", mqtt.status());

            tokio::time::sleep(Duration::from_millis(150)).await;

            assert!(refusing.published().is_empty(), "nothing is said to a broker that refused");
            assert_eq!(refusing.connects(), 1, "{answer:?}: the password is not sent again and again");
        }
    }

    #[tokio::test]
    async fn a_broker_that_is_not_there_is_told_apart_from_one_that_refuses() {
        let nobody = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
        let mqtt = Mqtt::default();
        mqtt.set(Some(Setup {
            enabled: true,
            host: [127, 0, 0, 1].into(),
            port: nobody,
            user: String::new(),
            password: String::new(),
        }))
        .unwrap();
        let _running = start(&mqtt, QUICK);

        assert!(soon(|| mqtt.status().link == Link::Failed(Why::Unreachable)).await, "{:?}", mqtt.status());
    }

    #[tokio::test]
    async fn saving_the_broker_again_tries_a_refused_login_once_more_and_blames_nobody() {
        let refusing = Broker::with(Manner { answer: ConnectReturnCode::BadUserNamePassword, ..POLITE }).await;
        let mqtt = Mqtt::default();
        mqtt.set(Some(refusing.setup())).unwrap();
        let _running = start(&mqtt, QUICK);
        assert!(soon(|| refusing.connects() == 1 && mqtt.status().link == Link::Failed(Why::Refused)).await);

        for (tries, password) in [(2, "broker-pw-marker"), (3, "another")] {
            let change = mqtt.set(Some(Setup { password: password.into(), ..refusing.setup() })).unwrap();
            mqtt.settled(change).await;

            assert!(soon(|| refusing.connects() == tries).await, "not tried {tries} times");
            assert!(!mqtt.status().left_behind, "the same broker: nothing was to be taken out");
        }
    }

    #[tokio::test]
    async fn a_refused_broker_that_is_forgotten_is_not_sent_the_password_again() {
        let refusing = Broker::with(Manner { answer: ConnectReturnCode::NotAuthorized, ..POLITE }).await;
        let mqtt = Mqtt::default();
        mqtt.set(Some(refusing.setup())).unwrap();
        let _running = start(&mqtt, QUICK);
        assert!(soon(|| mqtt.status().link == Link::Failed(Why::Refused)).await);

        let change = mqtt.set(None).unwrap();
        mqtt.settled(change).await;

        assert_eq!((refusing.connects(), mqtt.status()), (1, Status { link: Link::Off, left_behind: true }));
    }

    #[tokio::test]
    async fn a_route_does_not_wait_for_a_thread_that_is_not_there() {
        let mqtt = Mqtt::default();
        let asked = Instant::now();

        let change = mqtt.set(None).unwrap();
        mqtt.settled(change).await;

        assert!(asked.elapsed() < Duration::from_secs(1));
    }
}
