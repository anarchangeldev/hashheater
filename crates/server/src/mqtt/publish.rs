//! The thread that talks to the broker (like the weather's): it follows
//! the setup, connects when a broker is wanted, says what `payload` makes
//! and tries again after a wait when the connection fails. It reads the
//! latest snapshot and never holds anything the engine needs.

use super::payload::{self, Names, State, HA_STATUS};
use super::{Link, Mqtt, Setup, Why};
use crate::engine::LatestSnapshot;
use rumqttc::{AsyncClient, ConnectReturnCode, ConnectionError, Event, EventLoop, LastWill, MqttOptions, Packet, QoS};
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// The state is said again at least this often.
const STATE_EVERY: Duration = Duration::from_secs(10);
/// The wait after the first failed try; doubled with each further one.
pub const FIRST_WAIT: Duration = Duration::from_secs(5);
const LONGEST_WAIT: Duration = Duration::from_secs(60);
/// How long saying goodbye to the broker may take.
const GOODBYE_WITHIN: Duration = Duration::from_secs(2);
/// Messages waiting to go out: all of discovery fits several times.
const QUEUE: usize = 128;

/// How long to wait before trying again after `failures` in a row.
fn wait_after(failures: u32, first: Duration) -> Duration {
    first.saturating_mul(1 << failures.saturating_sub(1).min(8)).min(LONGEST_WAIT.max(first))
}

fn why(e: &ConnectionError) -> Why {
    use ConnectReturnCode::{BadUserNamePassword, NotAuthorized};
    match e {
        ConnectionError::ConnectionRefused(BadUserNamePassword | NotAuthorized) => Why::Refused,
        ConnectionError::Io(_) | ConnectionError::NetworkTimeout | ConnectionError::FlushTimeout => Why::Unreachable,
        _ => Why::Broke,
    }
}

/// What the broker was told in this connection.
#[derive(Default)]
struct Told {
    /// The discovery topics.
    topics: Vec<String>,
    state: Option<(State, Instant)>,
}

impl Told {
    /// Is it time to say `state`: nothing said yet, long ago, or something
    /// one wants to see at once has changed.
    fn due(&self, state: &State, now: Instant) -> bool {
        self.state.as_ref().is_none_or(|(last, at)| {
            now.duration_since(*at) >= STATE_EVERY
                || (last.mode, last.running, last.guard_ok) != (state.mode, state.running, state.guard_ok)
        })
    }
}

/// One connection's worth of talking.
struct Session<'a> {
    client: AsyncClient,
    names: &'a Names,
    told: Told,
}

impl Session<'_> {
    fn retained(&self, topic: &str, payload: Vec<u8>) -> bool {
        self.client.try_publish(topic, QoS::AtLeastOnce, true, payload).is_ok()
    }

    /// Discovery when it changed (always in a new connection), then the
    /// state when it is due. What didn't fit in the queue is said next time.
    fn say(&mut self, latest: &LatestSnapshot, now: Instant) {
        let Some(snapshot) = latest.borrow().as_deref().map(payload::for_broker) else { return };
        let discovery = payload::discovery(self.names, &snapshot);
        let topics: Vec<String> = discovery.iter().map(|(topic, _)| topic.clone()).collect();
        if self.told.topics != topics {
            let mut gone = self.told.topics.iter().filter(|t| !topics.contains(t));
            let said = gone.all(|t| self.retained(t, Vec::new()))
                && discovery.iter().all(|(topic, payload)| self.retained(topic, payload.to_string().into_bytes()))
                && self.retained(&self.names.availability(), b"online".to_vec());
            if !said {
                return;
            }
            self.told = Told { topics, state: None };
        }
        let state = State::of(&snapshot);
        if self.told.due(&state, now) {
            let json = serde_json::to_vec(&state).unwrap_or_default();
            if self.client.try_publish(self.names.state(), QoS::AtMostOnce, false, json).is_ok() {
                self.told.state = Some((state, now));
            }
        }
    }

    /// Offline, and with `forget` out of Home Assistant altogether; then
    /// the connection is closed.
    async fn goodbye(self, events: &mut EventLoop, forget: bool) {
        if forget {
            self.told.topics.iter().for_each(|t| _ = self.retained(t, Vec::new()));
        }
        self.retained(&self.names.availability(), b"offline".to_vec());
        let _ = self.client.try_disconnect();
        // Until the broker closes the connection: closing it here first, with
        // its answers unread, can lose what was just sent.
        let closed = async { while events.poll().await.is_ok() {} };
        let _ = tokio::time::timeout(GOODBYE_WITHIN, closed).await;
    }
}

fn options(setup: &Setup, names: &Names) -> MqttOptions {
    let mut options = MqttOptions::new(format!("hashheater-{}", names.id), setup.host.to_string(), setup.port);
    options.set_keep_alive(Duration::from_secs(30));
    options.set_last_will(LastWill::new(names.availability(), "offline", QoS::AtLeastOnce, true));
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

/// Talk to `setup`'s broker until the setup changes (`true`) or `stop`
/// says to end (`false`).
async fn talk(
    mqtt: &Mqtt,
    setup: &Setup,
    names: &Names,
    latest: &mut LatestSnapshot,
    first_wait: Duration,
    stop: &mut watch::Receiver<bool>,
) -> bool {
    let (client, mut events) = AsyncClient::new(options(setup, names), QUEUE);
    let mut session = Session { client, names, told: Told::default() };
    let mut changes = mqtt.changes();
    let (mut connected, mut failures, mut again_at) = (false, 0, None::<tokio::time::Instant>);
    // A refused login is not tried again: each try sends the password.
    let mut refused = false;
    mqtt.tell(Link::Connecting);

    loop {
        tokio::select! {
            event = events.poll(), if again_at.is_none() && !refused => match event {
                Ok(Event::Incoming(Packet::ConnAck(_))) => {
                    (connected, failures) = (true, 0);
                    mqtt.tell(Link::Connected);
                    let _ = session.client.try_subscribe(HA_STATUS, QoS::AtMostOnce);
                    session.told = Told::default();
                    session.say(latest, Instant::now());
                }
                // Home Assistant started: it wants to hear everything again.
                Ok(Event::Incoming(Packet::Publish(p))) if p.topic == HA_STATUS && &p.payload[..] == b"online" => {
                    session.told = Told::default();
                    session.say(latest, Instant::now());
                }
                Ok(_) => {}
                Err(e) => {
                    (connected, failures) = (false, failures + 1);
                    let why = why(&e);
                    mqtt.tell(Link::Failed(why));
                    refused = why == Why::Refused;
                    again_at = Some(tokio::time::Instant::now() + wait_after(failures, first_wait));
                }
            },
            _ = async { tokio::time::sleep_until(again_at.unwrap_or_else(tokio::time::Instant::now)).await }, if again_at.is_some() => {
                again_at = None;
            }
            _ = changed(latest), if connected => session.say(latest, Instant::now()),
            _ = changed(&mut changes) => {
                // Saved again as it is: the way to say "try that login once more".
                if refused || mqtt.wanted().as_ref() != Some(setup) {
                    if connected {
                        session.goodbye(&mut events, true).await;
                    }

                    return true;
                }
            }
            _ = changed(stop) => {
                if connected {
                    session.goodbye(&mut events, false).await;
                }

                return false;
            }
        }
    }
}

/// Follow the setup until `stop`.
pub async fn run(
    mqtt: Mqtt,
    names: Names,
    mut latest: LatestSnapshot,
    first_wait: Duration,
    mut stop: watch::Receiver<bool>,
) {
    let mut changes = mqtt.changes();
    loop {
        // Seen before looking, so a change in between is not missed.
        changes.borrow_and_update();
        match mqtt.wanted() {
            Some(setup) => {
                if !talk(&mqtt, &setup, &names, &mut latest, first_wait, &mut stop).await {
                    break;
                }
            }
            None => {
                mqtt.tell(Link::Off);
                tokio::select! { _ = changed(&mut changes) => {}, _ = changed(&mut stop) => break }
            }
        }
    }
    mqtt.tell(Link::Off);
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
    use super::super::payload::tests::{names, snapshot};
    use super::*;
    use bytes::BytesMut;
    use hashheater_core::snapshot::Snapshot;
    use hashheater_core::workload::Mode;
    use rumqttc::{ConnAck, PingResp, PubAck, Publish, SubAck, SubscribeReasonCode};
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::broadcast;

    /// What the stand-in does to the clients connected to it.
    #[derive(Debug, Clone)]
    enum Do {
        /// Home Assistant starts.
        Birth,
        Drop,
    }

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
            Self::answering(ConnectReturnCode::Success).await
        }

        async fn answering(code: ConnectReturnCode) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let got = Arc::new(Mutex::new(Vec::new()));
            let (act, _) = broadcast::channel(8);
            let (kept, acts) = (got.clone(), act.clone());
            tokio::spawn(async move {
                while let Ok((socket, _)) = listener.accept().await {
                    tokio::spawn(serve(socket, code, kept.clone(), acts.subscribe()));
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

        /// Everything published so far, (topic, payload, retained).
        pub(crate) fn published(&self) -> Vec<(String, String, bool)> {
            let text = |p: &Publish| (p.topic.clone(), String::from_utf8_lossy(&p.payload).into_owned(), p.retain);

            self.got().iter().filter_map(|p| if let Packet::Publish(p) = p { Some(text(p)) } else { None }).collect()
        }

        /// Wait until what was published makes `seen` true.
        pub(crate) async fn until(&self, what: &str, seen: impl Fn(&[(String, String, bool)]) -> bool) {
            let waiting = async {
                while !seen(&self.published()) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            if tokio::time::timeout(Duration::from_secs(10), waiting).await.is_err() {
                let topics: Vec<_> = self.published().into_iter().map(|(t, p, _)| (t, p.len())).collect();
                panic!("never happened: {what}; published: {topics:?}");
            }
        }

        async fn until_state(&self) {
            self.until("a state", |p| p.iter().any(|(topic, ..)| topic.ends_with("/state"))).await;
        }
    }

    async fn serve(
        mut socket: tokio::net::TcpStream,
        code: ConnectReturnCode,
        got: Arc<Mutex<Vec<Packet>>>,
        mut act: broadcast::Receiver<Do>,
    ) {
        let (mut read, mut out) = (BytesMut::new(), BytesMut::new());
        loop {
            while let Ok(packet) = Packet::read(&mut read, 64 * 1024) {
                got.lock().unwrap().push(packet.clone());
                match packet {
                    Packet::Connect(_) => _ = ConnAck::new(code, false).write(&mut out),
                    Packet::Publish(p) if p.qos == QoS::AtLeastOnce => _ = PubAck::new(p.pkid).write(&mut out),
                    Packet::Subscribe(s) => {
                        _ = SubAck::new(s.pkid, vec![SubscribeReasonCode::Success(QoS::AtMostOnce)]).write(&mut out)
                    }
                    Packet::PingReq => _ = PingResp.write(&mut out),
                    Packet::Disconnect => return,
                    _ => {}
                }
            }
            if socket.write_all(&out.split()).await.is_err() {
                return;
            }
            tokio::select! {
                n = socket.read_buf(&mut read) => if n.unwrap_or(0) == 0 { return },
                todo = act.recv() => match todo {
                    Ok(Do::Birth) => _ = Publish::new(HA_STATUS, QoS::AtMostOnce, "online").write(&mut out),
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

    fn start(mqtt: &Mqtt) -> Running {
        let (snapshot, latest) = watch::channel(Some(Arc::new(snapshot())));
        let (stop, asked) = watch::channel(false);
        let task = tokio::spawn(run(mqtt.clone(), names(), latest, Duration::from_millis(20), asked));

        Running { snapshot, stop, task }
    }

    async fn connected_to(broker: &Broker) -> (Mqtt, Running) {
        let mqtt = Mqtt::default();
        mqtt.set(Some(broker.setup())).unwrap();
        let running = start(&mqtt);
        broker.until_state().await;

        (mqtt, running)
    }

    const AVAILABILITY: &str = "hashheater/0a1b2c3d/availability";

    fn is<'a>(topic: &'a str, payload: &'a str) -> impl Fn(&(String, String, bool)) -> bool + 'a {
        move |(t, p, _)| t == topic && p == payload
    }

    #[test]
    fn the_wait_doubles_up_to_a_minute() {
        let waits: Vec<_> = (1..=6).map(|n| wait_after(n, FIRST_WAIT).as_secs()).collect();

        assert_eq!(waits, [5, 10, 20, 40, 60, 60]);
        assert_eq!(wait_after(u32::MAX, FIRST_WAIT), LONGEST_WAIT);
    }

    #[test]
    fn the_state_is_said_every_ten_seconds_and_at_once_when_the_mode_changes() {
        let state = State::of(&payload::for_broker(&snapshot()));
        let mut heating = snapshot();
        heating.workload.mode = Mode::Heat;
        let heating = State::of(&payload::for_broker(&heating));
        let then = Instant::now();
        let told = Told { topics: vec![], state: Some((state.clone(), then)) };

        assert!(Told::default().due(&state, then), "the first one");
        assert!(!told.due(&state, then + Duration::from_secs(9)));
        assert!(told.due(&state, then + Duration::from_secs(10)));
        assert!(told.due(&heating, then + Duration::from_secs(1)));
    }

    #[tokio::test]
    async fn without_a_broker_or_turned_off_nothing_connects() {
        let broker = Broker::start().await;
        let mqtt = Mqtt::default();
        let running = start(&mqtt);
        mqtt.set(Some(Setup { enabled: false, ..broker.setup() })).unwrap();

        tokio::time::sleep(Duration::from_millis(150)).await;

        assert!(broker.got().is_empty(), "{:?}", broker.got());
        assert_eq!(mqtt.link(), Link::Off);
        running.stop.send(true).unwrap();
        running.task.await.unwrap();
    }

    #[tokio::test]
    async fn discovery_is_retained_then_online_then_the_state_which_is_not() {
        let broker = Broker::start().await;
        let (mqtt, _running) = connected_to(&broker).await;
        let published = broker.published();
        let discovery = payload::discovery(&names(), &payload::for_broker(&snapshot()));

        for (i, (topic, payload)) in discovery.iter().enumerate() {
            assert_eq!(published[i], (topic.clone(), payload.to_string(), true));
        }
        assert_eq!(published[discovery.len()], (AVAILABILITY.to_string(), "online".to_string(), true));
        let (topic, state, retained) = &published[discovery.len() + 1];
        assert_eq!((topic.as_str(), *retained), ("hashheater/0a1b2c3d/state", false));
        assert_eq!(serde_json::from_str::<serde_json::Value>(state).unwrap()["room_c"], 20.3);
        assert_eq!(mqtt.link(), Link::Connected);
    }

    #[tokio::test]
    async fn the_broker_gets_the_user_and_a_last_will_that_says_offline() {
        let broker = Broker::start().await;
        let _running = connected_to(&broker).await;

        let Some(Packet::Connect(connect)) = broker.got().into_iter().next() else { panic!("no connect first") };
        let will = connect.last_will.unwrap();
        assert_eq!((will.topic.as_str(), &will.message[..], will.retain), (AVAILABILITY, &b"offline"[..], true));
        let login = connect.login.unwrap();
        assert_eq!((login.username.as_str(), login.password.as_str()), ("heater", "broker-pw-marker"));
        assert_eq!(connect.client_id, "hashheater-0a1b2c3d");
        let subscribed =
            broker.got().into_iter().any(|p| matches!(p, Packet::Subscribe(s) if s.filters[0].path == HA_STATUS));
        assert!(subscribed, "it listens for Home Assistant starting");
    }

    #[tokio::test]
    async fn when_home_assistant_starts_it_hears_everything_again() {
        let broker = Broker::start().await;
        let _running = connected_to(&broker).await;
        let room = |p: &[(String, String, bool)]| p.iter().filter(|(t, ..)| t.ends_with("/room_c/config")).count();
        assert_eq!(room(&broker.published()), 1);

        broker.act.send(Do::Birth).unwrap();

        broker.until("discovery again", |p| room(p) == 2).await;
        broker.until("the state again", |p| p.iter().filter(|(t, ..)| t.ends_with("/state")).count() == 2).await;
    }

    #[tokio::test]
    async fn a_change_of_mode_is_said_at_once() {
        let broker = Broker::start().await;
        let (_mqtt, running) = connected_to(&broker).await;
        let mut heating = snapshot();
        heating.workload.mode = Mode::Heat;

        running.snapshot.send(Some(Arc::new(heating))).unwrap();

        broker
            .until("the new mode", |p| {
                p.iter().any(|(t, s, _)| t.ends_with("/state") && s.contains(r#""mode":"heat""#))
            })
            .await;
    }

    #[tokio::test]
    async fn a_device_that_is_gone_is_taken_out_of_home_assistant() {
        let broker = Broker::start().await;
        let (_mqtt, running) = connected_to(&broker).await;
        let mut fewer = snapshot();
        let gone = fewer.devices.iter().position(|d| d.temp_c.is_some()).unwrap();
        let gone = fewer.devices.remove(gone);
        let topic = format!("homeassistant/sensor/hashheater_0a1b2c3d/temp_{}/config", gone.id.replace(':', "_"));
        assert!(broker.published().iter().any(|(t, p, _)| *t == topic && !p.is_empty()), "{topic}");

        running.snapshot.send(Some(Arc::new(fewer))).unwrap();

        broker
            .until("the empty message", |p| p.iter().any(|(t, p, retained)| *t == topic && p.is_empty() && *retained))
            .await;
    }

    #[tokio::test]
    async fn turning_it_off_says_offline_and_takes_the_device_out_of_home_assistant() {
        let broker = Broker::start().await;
        let (mqtt, _running) = connected_to(&broker).await;
        let topics: Vec<_> =
            payload::discovery(&names(), &payload::for_broker(&snapshot())).into_iter().map(|d| d.0).collect();

        mqtt.set(Some(Setup { enabled: false, ..broker.setup() })).unwrap();

        broker.until("offline", |p| p.iter().any(is(AVAILABILITY, "offline"))).await;
        let published = broker.published();
        for topic in &topics {
            assert!(published.iter().any(|(t, p, retained)| t == topic && p.is_empty() && *retained), "{topic} stays");
        }
        let closed = async {
            while !broker.got().contains(&Packet::Disconnect) {
                tokio::time::sleep(Duration::from_millis(5)).await
            }
        };
        tokio::time::timeout(Duration::from_secs(5), closed).await.expect("the connection is closed");
        assert_eq!(mqtt.link(), Link::Off);
    }

    #[tokio::test]
    async fn forgetting_the_broker_does_the_same() {
        let broker = Broker::start().await;
        let (mqtt, _running) = connected_to(&broker).await;

        mqtt.set(None).unwrap();

        broker.until("offline", |p| p.iter().any(is(AVAILABILITY, "offline"))).await;
        assert!(broker.published().iter().any(|(t, p, _)| t.ends_with("/room_c/config") && p.is_empty()));
    }

    #[tokio::test]
    async fn stopping_says_offline_and_leaves_the_device_in_home_assistant() {
        let broker = Broker::start().await;
        let (_mqtt, running) = connected_to(&broker).await;

        running.stop.send(true).unwrap();
        running.task.await.unwrap();

        let published = broker.published();
        assert!(is(AVAILABILITY, "offline")(published.last().unwrap()), "{published:?}");
        assert!(!published.iter().any(|(t, p, _)| t.ends_with("/config") && p.is_empty()), "nothing is taken out");
        assert!(broker.got().contains(&Packet::Disconnect));
    }

    #[tokio::test]
    async fn a_connection_that_drops_is_made_again() {
        let broker = Broker::start().await;
        let (mqtt, _running) = connected_to(&broker).await;
        let connects = |b: &Broker| b.got().iter().filter(|p| matches!(p, Packet::Connect(_))).count();

        broker.act.send(Do::Drop).unwrap();

        broker.until("online twice", |p| p.iter().filter(|m| is(AVAILABILITY, "online")(m)).count() == 2).await;
        assert_eq!(connects(&broker), 2);
        assert_eq!(mqtt.link(), Link::Connected);
    }

    #[tokio::test]
    async fn a_refused_password_and_a_broker_that_is_not_there_are_told_apart() {
        let refusing = Broker::answering(ConnectReturnCode::BadUserNamePassword).await;
        let nobody = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();

        for (setup, expected) in
            [(refusing.setup(), Why::Refused), (Setup { port: nobody, ..refusing.setup() }, Why::Unreachable)]
        {
            let mqtt = Mqtt::default();
            mqtt.set(Some(setup)).unwrap();
            let _running = start(&mqtt);
            let failed = async {
                while mqtt.link() != Link::Failed(expected) {
                    tokio::time::sleep(Duration::from_millis(5)).await
                }
            };

            tokio::time::timeout(Duration::from_secs(10), failed).await.unwrap_or_else(|_| panic!("{:?}", mqtt.link()));
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(refusing.published().is_empty(), "nothing is said to a broker that refused");
        let tries = refusing.got().iter().filter(|p| matches!(p, Packet::Connect(_))).count();
        assert_eq!(tries, 1, "the password is not sent again and again");
    }

    #[tokio::test]
    async fn saving_the_broker_again_tries_a_refused_login_once_more() {
        let refusing = Broker::answering(ConnectReturnCode::BadUserNamePassword).await;
        let mqtt = Mqtt::default();
        mqtt.set(Some(refusing.setup())).unwrap();
        let _running = start(&mqtt);
        let tried = |times: usize| {
            let refusing = &refusing;
            let seen = async move {
                while refusing.got().iter().filter(|p| matches!(p, Packet::Connect(_))).count() != times {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };

            async move {
                tokio::time::timeout(Duration::from_secs(5), seen)
                    .await
                    .unwrap_or_else(|_| panic!("not tried {times} times"))
            }
        };
        tried(1).await;

        mqtt.set(Some(refusing.setup())).unwrap();

        tried(2).await;
    }

    #[tokio::test]
    async fn another_broker_is_followed_without_a_restart() {
        let (first, second) = (Broker::start().await, Broker::start().await);
        let (mqtt, _running) = connected_to(&first).await;

        mqtt.set(Some(second.setup())).unwrap();

        second.until_state().await;
        first.until("offline at the first", |p| p.iter().any(is(AVAILABILITY, "offline"))).await;
    }
}
