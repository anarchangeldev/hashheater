//! External miners as the Mining-mode workload.
//!
//! HashHeater never downloads a miner. The user installs one from its
//! official release page and points HashHeater at the binary; HashHeater
//! starts it as a [`SupervisedChild`] (it dies with HashHeater), reads its
//! local JSON API for stats and stops it when the mode goes off, the guard
//! trips or the lease runs out.
//!
//! The wallet and pool password are private: they are only ever passed to
//! the miner's command line. They are never logged, never part of an event,
//! and [`MinerProfile::redacted`] hides them from other machines. The miner's
//! own output (which may echo the wallet) is kept in memory with the secrets
//! masked, only to explain why a miner quit.

use super::profit::{self, Estimate, PriceFeed, Quotes, Revenue, ScriptFeed, ScriptInput, Switcher};
use super::supervise::SupervisedChild;
use super::{WorkStat, Workload, WorkloadEvent, WorkloadKind};
use crate::sensors::{Availability, DeviceKind};
use crate::storage::Level;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

mod api;
mod config;
mod lane;
mod lanes;
mod status;

pub use api::*;
pub use config::*;
pub use lane::*;
pub use lanes::*;
pub use status::*;

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/miners").join(name);
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
    }

    fn cfg(miner: MinerKind) -> MinerProfile {
        MinerProfile {
            miner,
            binary: Some(PathBuf::from("miner.exe")),
            algorithm: "ALGO".into(),
            pool: "stratum+tcp://pool.example:1234".into(),
            wallet: "WALLETADDR123".into(),
            worker: "rig1".into(),
            password: String::new(),
            api_port: Some(4000),
            id: "p1".into(),
            ..Default::default()
        }
    }

    /// A workload that sees just this profile, selected.
    fn single(p: MinerProfile) -> MinerWorkload {
        let ctx = MiningContext {
            mining: MiningConfig { selected: Some(p.id.clone()), profiles: vec![p], ..Default::default() },
            price_per_kwh: 5.5,
            currency: "CZK".into(),
        };
        MinerWorkload::new(Box::new(move || ctx.clone()))
    }

    #[test]
    fn a_wallet_typed_into_the_extra_arguments_is_masked_too() {
        let p = MinerProfile {
            wallet: "WALLETADDR123".into(),
            extra_args: ["--user", "OTHERWALLET456", "--wallet=EQUALSWALLET789", "-uSHORTWALLET012", "--threads", "4"]
                .map(String::from)
                .to_vec(),
            ..Default::default()
        };
        let glued = MinerProfile { extra_args: vec!["--user=GLUEDWALLET345.rig1:hunter22".into()], ..p.clone() };

        let line = mask("login failed for OTHERWALLET456 (WALLETADDR123), --threads 4", &p.secrets());
        let flags = mask("EQUALSWALLET789 SHORTWALLET012 --wallet -u --threads", &p.secrets());
        let worker = mask("GLUEDWALLET345.rig1 with hunter22", &glued.secrets());

        assert_eq!(line, format!("login failed for {REDACTED} ({REDACTED}), --threads 4"));
        assert_eq!(flags, format!("{REDACTED} {REDACTED} --wallet -u --threads"));
        assert_eq!(worker, format!("{REDACTED}.rig1 with {REDACTED}"));
    }

    #[test]
    fn redaction_hides_secrets_and_round_trips() {
        let mut c = cfg(MinerKind::SrbMiner);
        c.password = "secretpass".into();
        let r = c.redacted();
        let json = serde_json::to_string(&r).unwrap();
        assert!(!json.contains("WALLETADDR123") && !json.contains("secretpass") && !json.contains("miner.exe"));
        assert_eq!(r.pool, c.pool);
        let mut back = r.clone();
        back.keep_secrets_from(&c);
        assert_eq!(back, c);
    }

    #[test]
    fn a_wallet_typed_into_the_pool_address_is_a_secret_too() {
        let shown = |pool: &str| {
            let c = MinerProfile { pool: pool.into(), ..cfg(MinerKind::SrbMiner) };
            let mut back = c.redacted();
            let shown = back.pool.clone();
            back.keep_secrets_from(&c);
            assert_eq!(back, c, "comes back whole");
            shown
        };
        assert_eq!(shown("stratum+tcp://pool.example:4444"), "stratum+tcp://pool.example:4444");
        assert_eq!(shown("pool.example:4444"), "pool.example:4444");
        assert_eq!(
            shown("stratum1+tcp://POOLWALLET678.rig1:x@pool.example:4444"),
            "stratum1+tcp://(hidden)@pool.example:4444"
        );
        assert_eq!(shown("POOLWALLET678/rig1@pool.example:4444"), "(hidden)@pool.example:4444");
        assert_eq!(shown("http://pool.example:4444/POOLWALLET678/rig1"), "http://pool.example:4444/(hidden)");

        let c = MinerProfile { pool: "stratum://POOLWALLET678.rig1@pool.example:4444".into(), ..Default::default() };
        let line = mask("connected to pool.example as POOLWALLET678.rig1", &c.secrets());
        assert_eq!(line, format!("connected to pool.example as {REDACTED}.rig1"));
    }

    #[test]
    fn history_has_one_scale_for_hashrates() {
        let plain = |hs: f64, w: f64| {
            let st = MinerStats { hashrate_hs: Some(hs), power_w: Some(w), ..Default::default() }.work_stats();
            st.iter().map(|s| (s.id.clone(), s.plain_value().round())).collect::<Vec<_>>()
        };
        let of = |hs: f64| {
            vec![("hashrate".to_string(), hs), ("miner_power".into(), 100.0), ("efficiency".into(), hs / 100.0)]
        };
        assert_eq!(plain(950e6, 100.0), of(950e6));
        assert_eq!(plain(1.05e9, 100.0), of(1.05e9));
        assert_eq!(plain(800.0, 100.0), of(800.0));
        let ppd = WorkStat { id: "ppd".into(), label: "Points".into(), value: 5.0, unit: "points/day".into() };
        assert_eq!(ppd.plain_value(), 5.0);
    }

    #[test]
    fn output_lines_are_masked() {
        let secrets = cfg(MinerKind::LolMiner).secrets();
        let l = mask("\u{1b}[32mLogin as WALLETADDR123.rig1\u{1b}[0m", &secrets);
        assert_eq!(l, format!("Login as {REDACTED}.rig1"));
    }

    #[test]
    fn validation() {
        let mut c = cfg(MinerKind::Xmrig);
        c.validate().unwrap();
        c.worker = "my rig".into();
        assert!(c.validate().is_err());
        let mut c = cfg(MinerKind::Xmrig);
        c.wallet = "a b".into();
        assert!(c.validate().is_err());
        assert!(MinerProfile::default().validate().is_err(), "needs an id");
        assert!(MiningConfig::default().validate().is_ok());
        let two =
            MiningConfig { profiles: vec![cfg(MinerKind::Xmrig), cfg(MinerKind::SrbMiner)], ..Default::default() };
        assert!(two.validate().unwrap_err().contains("two mining profiles"));
    }

    #[test]
    fn unconfigured_is_unavailable_and_looks_like_a_placeholder() {
        let w = MinerWorkload::new(Box::new(MiningContext::default));
        assert_eq!(w.kind(), WorkloadKind::NotBuilt);
        assert!(!w.availability().is_available());
        let mut c = cfg(MinerKind::SrbMiner);
        c.wallet.clear();
        let w = single(c);
        assert_eq!(w.kind(), WorkloadKind::Miner);
        assert!(
            matches!(w.availability(), Availability::Unavailable { reason, .. } if reason.ends_with("no wallet set"))
        );
    }

    #[test]
    fn missing_binary_is_reported_after_poll() {
        let c = MinerProfile { binary: Some(PathBuf::from("/definitely/not/here/miner")), ..cfg(MinerKind::SrbMiner) };
        let mut w = single(c);
        w.poll(Instant::now());
        assert!(matches!(w.availability(), Availability::Unavailable { reason, .. } if reason.contains("not found")));
        assert!(w.start(1.0, Instant::now() + Duration::from_secs(5), Instant::now()).is_err());
        assert!(!w.started());
    }

    #[test]
    fn earnings_script_path_stays_on_this_machine() {
        let script = Revenue::Script { command: PathBuf::from("C:/me/earn.ps1"), args: vec!["--coin".into()] };
        let p = MinerProfile { revenue: script.clone(), ..cfg(MinerKind::SrbMiner) };
        let mut seen = p.redacted();
        assert!(!format!("{seen:?}").contains("earn.ps1"));
        seen.keep_secrets_from(&p);
        assert_eq!(seen.revenue, script);
        let mut forged = p.redacted();
        forged.keep_secrets_from(&cfg(MinerKind::SrbMiner));
        assert_eq!(forged.revenue, Revenue::None, "a placeholder never becomes a command");
    }

    #[test]
    fn mining_status_hides_games_and_accounts_for_the_network() {
        let account = || profit::KryptexAccount {
            workers: vec![],
            payouts: profit::KryptexPayouts { unpaid: Some(1.5), ..Default::default() },
        };
        let profile = || ProfileState {
            id: "k".into(),
            name: "Kryptex".into(),
            ready: true,
            reason: None,
            estimate: Default::default(),
            account: Some(account()),
        };
        let cpu = MiningState { profiles: vec![profile()], ..Default::default() };
        let mut st = MiningState {
            profiles: vec![profile()],
            paused: Some(GamePaused { game: Some("secret-game.exe".into()), resume_in_s: None }),
            cpu_lane: Some(Box::new(cpu)),
            ..Default::default()
        };
        st.redact_for_network();
        let text = serde_json::to_string(&st).unwrap();
        assert!(!text.contains("secret-game") && !text.contains("unpaid"), "{text}");
        assert!(st.paused.is_some(), "that mining waits may be seen");
    }

    #[test]
    fn the_cpu_lane_takes_the_cpu_only_profiles() {
        let gpu = MinerProfile { id: "gpu".into(), ..cfg(MinerKind::SrbMiner) };
        let cpu = MinerProfile { id: "cpu".into(), ..cfg(MinerKind::Xmrig) };
        let both = MinerProfile { id: "both".into(), custom_heats: CustomHeats::Both, ..cfg(MinerKind::Custom) };
        let mut m = MiningConfig {
            profiles: vec![gpu, cpu, both],
            selected: Some("gpu".into()),
            cpu_lane: CpuLane { enabled: false, switching: Switching::Auto, selected: Some("cpu".into()) },
            ..Default::default()
        };
        let ids = |c: &MiningConfig| c.profiles.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&m.lane(Lane::Main)), ["gpu", "cpu", "both"], "lane off: one miner, as before");
        assert!(m.lane(Lane::Cpu).profiles.is_empty());
        m.cpu_lane.enabled = true;
        assert_eq!(ids(&m.lane(Lane::Main)), ["gpu", "both"]);
        let c = m.lane(Lane::Cpu);
        assert_eq!(ids(&c), ["cpu"]);
        assert_eq!((c.switching, c.selected.as_deref()), (Switching::Auto, Some("cpu")));
    }

    #[test]
    fn custom_miner_fills_its_command_line() {
        let p = MinerProfile {
            extra_args: vec!["-o".into(), "{pool}".into(), "-u".into(), "{wallet}.{worker}".into(), "--fixed".into()],
            custom_heats: CustomHeats::Both,
            ..cfg(MinerKind::Custom)
        };
        assert_eq!(p.args(), ["-o", "stratum+tcp://pool.example:1234", "-u", "WALLETADDR123.rig1", "--fixed"]);
        assert_eq!(p.missing(), None, "pool and wallet may live in the command line");
        assert_eq!(p.heats(), &[DeviceKind::Gpu, DeviceKind::Cpu]);
        assert_eq!(p.api_kind(), MinerKind::None, "no API unless the user names one");
        let like = MinerProfile { api_like: MinerKind::Xmrig, api_port: None, ..p.clone() };
        assert_eq!((like.api_kind(), like.api_port()), (MinerKind::Xmrig, 44_104));
        let empty = MinerProfile { extra_args: vec![], ..p };
        assert_eq!(empty.missing().map(|m| m.0), Some("no command line set"));
    }

    #[test]
    fn heats_follow_the_miner() {
        assert_eq!(single(cfg(MinerKind::Xmrig)).heats(), &[DeviceKind::Cpu]);
        assert_eq!(single(cfg(MinerKind::LolMiner)).heats(), &[DeviceKind::Gpu]);
    }

    #[test]
    fn old_single_miner_config_becomes_a_profile() {
        let old = r#"{"miner":"srb_miner","binary":"m.exe","algorithm":"pearlhash","pool":"p:1","wallet":"W","worker":"rig"}"#;
        let c: MiningConfig = serde_json::from_str(old).unwrap();
        assert_eq!(c.profiles.len(), 1);
        assert_eq!((c.profiles[0].id.as_str(), c.profiles[0].wallet.as_str()), ("miner-1", "W"));
        c.validate().unwrap();
        // New layout round-trips; empty means no profiles.
        let back: MiningConfig = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);
        assert!(serde_json::from_str::<MiningConfig>("{}").unwrap().profiles.is_empty());
    }

    #[test]
    fn redacted_profiles_keep_secrets_by_id() {
        let mut a = cfg(MinerKind::SrbMiner);
        a.password = "pw1".into();
        let real = MiningConfig { profiles: vec![a], ..Default::default() };
        let mut sent = real.redacted();
        assert!(!serde_json::to_string(&sent).unwrap().contains("WALLETADDR123"));
        // A new profile that copies the placeholder doesn't get anyone's wallet.
        let mut b = sent.profiles[0].clone();
        b.id = "p2".into();
        sent.profiles.push(b);
        sent.keep_secrets_from(&real);
        assert_eq!(sent.profiles[0], real.profiles[0]);
        assert!(sent.profiles[1].wallet.is_empty() && sent.profiles[1].binary.is_none());
    }

    /// Two ready profiles (the binary just has to exist).
    fn two_profiles(a_per_day: f64, b_per_day: f64, switching: Switching) -> MiningContext {
        let exe = std::env::current_exe().unwrap();
        let p = |id: &str, per_day: f64| MinerProfile {
            id: id.into(),
            name: id.to_uppercase(),
            binary: Some(exe.clone()),
            revenue: Revenue::Fixed { per_day },
            power_w: Some(100.0),
            ..cfg(MinerKind::SrbMiner)
        };
        MiningContext {
            mining: MiningConfig {
                profiles: vec![p("a", a_per_day), p("b", b_per_day)],
                switching,
                selected: Some("a".into()),
                ..Default::default()
            },
            price_per_kwh: 5.5,
            currency: "CZK".into(),
        }
    }

    #[test]
    fn auto_picks_the_most_profitable_and_manual_overrides() {
        let ctx = Arc::new(Mutex::new(two_profiles(20.0, 30.0, Switching::Auto)));
        let src = Arc::clone(&ctx);
        let mut w = MinerWorkload::new(Box::new(move || src.lock().unwrap().clone()));
        w.poll(Instant::now());
        let st = w.handle().lock().unwrap().clone();
        assert_eq!(st.active.as_deref(), Some("b"));
        let b = st.profiles.iter().find(|p| p.id == "b").unwrap();
        assert!((b.estimate.profit_day.unwrap() - (30.0 - 13.2)).abs() < 1e-9);
        assert!(w.label().starts_with('B'));
        assert!(w.take_events().is_empty(), "first pick is not a switch");
        // a becomes much better, but the 30 minutes haven't passed.
        ctx.lock().unwrap().mining.profiles[0].revenue = Revenue::Fixed { per_day: 60.0 };
        w.poll(Instant::now());
        assert_eq!(w.handle().lock().unwrap().active.as_deref(), Some("b"));
        // Manual override: a at once, with a logged switch.
        ctx.lock().unwrap().mining.switching = Switching::Manual;
        w.poll(Instant::now());
        assert_eq!(w.handle().lock().unwrap().active.as_deref(), Some("a"));
        let ev = w.take_events();
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].kind, "workload.mining.switch");
        assert!(!ev[0].message.contains("WALLETADDR123") && !ev[0].data.to_string().contains("WALLETADDR123"));
    }

    #[test]
    fn kryptex_and_unmineable_get_the_worker_in_the_login() {
        let mut p = cfg(MinerKind::SrbMiner);
        p.pool = "stratum+tcp://prl-eu.kryptex.network:7048".into();
        p.wallet = "krxABC123".into();
        p.worker = "pc".into();
        assert_eq!(p.login(), "krxABC123.pc");
        let a = p.args();
        let i = a.iter().position(|x| x == "--wallet").unwrap();
        assert_eq!(a[i + 1], "krxABC123.pc");
        // Already named in the login: left alone.
        p.wallet = "krxABC123.rig".into();
        assert_eq!(p.login(), "krxABC123.rig");
        p.pool = "stratum+tcp://pearlpow.unmineable.com:3333".into();
        p.wallet = "BTC:bc1qxyz#abcd-1234".into();
        assert_eq!(p.login(), "BTC:bc1qxyz.pc#abcd-1234");
        // Other pools: the worker goes in its own flag.
        p.pool = "stratum+tcp://de.pearl.herominers.com:1200".into();
        p.wallet = "prl1abc".into();
        assert_eq!(p.login(), "prl1abc");
        // lolMiner doesn't add a second worker.
        let mut l = cfg(MinerKind::LolMiner);
        l.pool = "prl.kryptex.network:7048".into();
        l.wallet = "krxABC123".into();
        l.worker = "pc".into();
        assert!(l.args().contains(&"krxABC123.pc".to_string()));
    }

    /// The setup of a custom "miner" that is a shell command.
    fn shell_context(script: &str, gaming: super::super::gaming::GamePause) -> MiningContext {
        #[cfg(windows)]
        let (bin, args) = (
            PathBuf::from(std::env::var("SystemRoot").unwrap_or("C:\\Windows".into())).join("System32\\cmd.exe"),
            vec!["/C".to_string(), script.to_string()],
        );
        #[cfg(unix)]
        let (bin, args) = (PathBuf::from("/bin/sh"), vec!["-c".to_string(), script.to_string()]);
        let p = MinerProfile {
            id: "sh".into(),
            miner: MinerKind::Custom,
            binary: Some(bin),
            extra_args: args,
            ..Default::default()
        };
        MiningContext {
            mining: MiningConfig { selected: Some("sh".into()), profiles: vec![p], gaming, ..Default::default() },
            price_per_kwh: 5.5,
            currency: "CZK".into(),
        }
    }

    /// A custom "miner" that is a shell command, as one mining workload.
    fn shell_mining(script: &str, gaming: super::super::gaming::GamePause) -> MiningWorkload {
        let ctx = shell_context(script, gaming);

        MiningWorkload::new(Box::new(move || ctx.clone()))
    }

    fn no_games() -> super::super::gaming::GamePause {
        super::super::gaming::GamePause { enabled: false, ..Default::default() }
    }

    #[test]
    fn a_miner_that_quits_is_started_again_not_failed() {
        let mut w = shell_mining("exit 3", no_games());
        // One clock drives the tries: the manager's, as at a tick.
        let now = Instant::now();
        w.poll(now);
        w.start(1.0, now + Duration::from_secs(60), now).unwrap();
        let t = Instant::now();
        while w.lanes()[0].started() {
            assert!(t.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(50));
        }
        w.renew(now + Duration::from_secs(60), now);
        w.poll(now);
        assert!(w.started(), "mining stays on");
        assert!(!w.running());
        let ev = w.take_events();
        assert!(ev.iter().any(|e| e.kind == "workload.mining.restart"), "{ev:?}");
        let st = w.handle().lock().unwrap().clone();
        let r = st.restart.expect("restart shown");
        assert_eq!(r.attempt, 1);
        assert_eq!(r.in_s, 30.0, "the first wait, on the clock that was passed");
        // Off clears it all.
        w.stop();
        assert!(!w.started());
        w.poll(now);
        assert!(w.handle().lock().unwrap().restart.is_none());
    }

    /// Wait (really, but briefly) until the lane's miner has ended.
    fn until_ended(w: &MiningWorkload) {
        let t = Instant::now();
        while w.lanes()[0].started() {
            assert!(t.elapsed() < Duration::from_secs(5), "the stand-in miner should have ended");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn a_miner_that_keeps_quitting_is_tried_again_after_30_60_and_120_seconds() {
        let mut w = shell_mining("exit 3", no_games());
        let mut now = Instant::now();
        w.poll(now);
        w.start(1.0, now + Duration::from_secs(3600), now).unwrap();

        for (attempt, wait_s) in [(1, 30), (2, 60), (3, 120)] {
            until_ended(&w);
            w.supervise(now, true);
            let wait = w.retry_at[0].expect("a retry is planned").saturating_duration_since(now);
            assert_eq!((w.attempts[0], wait.as_secs()), (attempt, wait_s));

            now += wait - Duration::from_secs(1);
            w.supervise(now, true);
            assert!(w.retry_at[0].is_some(), "not before its time (try {attempt})");

            now += Duration::from_secs(2);
            w.supervise(now, true);
            assert!(w.retry_at[0].is_none(), "started again when the wait was over (try {attempt})");
        }
    }

    #[test]
    fn a_miner_that_cannot_start_waits_its_backoff_not_the_managers_retry() {
        // A file that is there but is no program: every start fails.
        let dir = std::env::temp_dir().join(format!("hh-not-a-miner-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("miner.txt");
        std::fs::write(&bin, "not a program").unwrap();
        let mut ctx = shell_context("", no_games());
        ctx.mining.profiles[0].binary = Some(bin);
        ctx.mining.profiles[0].extra_args = vec!["--run".into()];
        let mut w = MiningWorkload::new(Box::new(move || ctx.clone()));
        let now = Instant::now();
        w.poll(now);

        w.start(1.0, now + Duration::from_secs(3600), now).expect("on: the lane waits for its next try");

        assert!(w.started(), "the manager renews instead of calling start again");
        assert_eq!(w.attempts[0], 1);
        let wait = w.retry_at[0].expect("a retry is planned").saturating_duration_since(now);
        assert_eq!(wait, Duration::from_secs(30));
        w.renew(now + Duration::from_secs(3600), now + Duration::from_secs(29));
        assert_eq!(w.attempts[0], 1, "not tried again before its time");
        w.renew(now + Duration::from_secs(3600), now + Duration::from_secs(30));
        assert_eq!(w.attempts[0], 2, "tried again when its wait is over");
        w.stop();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_lease_already_past_in_real_time_starts_no_miner() {
        // A tick that reached the workload late: the manager's `now` says the
        // lease is good, the wall clock says it is over.
        #[cfg(windows)]
        let long = "ping -n 30 127.0.0.1 >NUL";
        #[cfg(unix)]
        let long = "sleep 30";
        let mut w = shell_mining(long, no_games());
        let real = Instant::now();
        let lease = real.checked_sub(Duration::from_secs(1)).expect("the clock is past one second");
        let then = lease.checked_sub(Duration::from_secs(5)).expect("and past six");
        w.poll(then);

        w.start(1.0, lease, then).unwrap();
        w.renew(lease, then);

        assert!(!w.lanes()[0].started(), "no miner on readings older than the limit");
        w.stop();
    }

    #[test]
    fn polling_starts_no_miner_before_the_guard_has_looked() {
        let mut w = shell_mining("exit 3", no_games());
        let now = Instant::now();
        w.poll(now);
        w.start(1.0, now + Duration::from_secs(3600), now).unwrap();
        until_ended(&w);
        w.supervise(now, false);
        w.retry_at[0] = Some(now); // due now

        w.poll(now); // what the manager does before the guard check

        assert!(!w.lanes()[0].started() && w.retry_at[0].is_some(), "waits for renew, after the guard");
        w.renew(now + Duration::from_secs(3600), now);
        assert!(w.retry_at[0].is_none(), "started once the guard said yes");
        w.stop();
    }

    #[test]
    fn editing_or_switching_a_profile_is_not_a_crash() {
        #[cfg(windows)]
        let long = "ping -n 30 127.0.0.1 >NUL";
        #[cfg(unix)]
        let long = "sleep 30";
        let setup = Arc::new(Mutex::new(shell_context(long, no_games())));
        let source = setup.clone();
        let mut w = MiningWorkload::new(Box::new(move || source.lock().unwrap().clone()));
        w.poll(Instant::now());
        w.start(1.0, Instant::now() + Duration::from_secs(3600), Instant::now()).unwrap();
        let restarts =
            |w: &mut MiningWorkload| w.take_events().iter().filter(|e| e.kind == "workload.mining.restart").count();

        // A new name starts nothing: the same miner goes on.
        setup.lock().unwrap().mining.profiles[0].name = "Renamed".into();
        w.poll(Instant::now());
        assert!(w.lanes()[0].started());
        assert_eq!((w.attempts[0], w.retry_at[0], restarts(&mut w)), (0, None, 0));

        // Other arguments need another process: at once, and not as a failed try.
        setup.lock().unwrap().mining.profiles[0].extra_args.push("# changed".into());
        w.poll(Instant::now());
        w.renew(Instant::now() + Duration::from_secs(3600), Instant::now()); // the same tick, after the guard
        assert!(w.lanes()[0].started(), "started again in the same tick");
        assert_eq!((w.attempts[0], w.retry_at[0], restarts(&mut w)), (0, None, 0));
        w.stop();
    }

    #[test]
    fn a_corrected_setup_starts_at_once_with_a_clean_slate() {
        let setup = Arc::new(Mutex::new(shell_context("exit 3", no_games())));
        let source = setup.clone();
        let mut w = MiningWorkload::new(Box::new(move || source.lock().unwrap().clone()));
        let now = Instant::now();
        w.poll(now);
        w.start(1.0, now + Duration::from_secs(3600), now).unwrap();
        until_ended(&w);
        w.supervise(now, true);
        assert_eq!((w.attempts[0], w.retry_at[0].is_some()), (1, true), "the wrong setup waits for its retry");

        // A new name is not a correction.
        setup.lock().unwrap().mining.profiles[0].name = "Renamed".into();
        w.poll(now);
        assert_eq!((w.attempts[0], w.lanes()[0].started()), (1, false));

        // Other arguments are: no waiting out the old setup's retry.
        #[cfg(windows)]
        let long = "ping -n 30 127.0.0.1 >NUL";
        #[cfg(unix)]
        let long = "sleep 30";
        *setup.lock().unwrap().mining.profiles[0].extra_args.last_mut().unwrap() = long.into();
        w.poll(now);
        w.renew(now + Duration::from_secs(3600), now);

        assert!(w.lanes()[0].started());
        assert_eq!((w.attempts[0], w.retry_at[0]), (0, None));
        assert!(w.handle().lock().unwrap().restart.is_none(), "and the old reason is gone");
        w.stop();
    }

    #[test]
    fn what_a_miner_printed_stays_on_this_machine() {
        #[cfg(windows)]
        let fails = "echo cannot open /home/someone/miner/config.json& exit 3";
        #[cfg(unix)]
        let fails = "echo cannot open /home/someone/miner/config.json; exit 3";
        let mut w = shell_mining(fails, no_games());
        let now = Instant::now();
        w.poll(now);
        w.start(1.0, now + Duration::from_secs(3600), now).unwrap();
        until_ended(&w);
        std::thread::sleep(Duration::from_millis(200));
        w.poll(now);

        let here = w.handle().lock().unwrap().clone();
        let mut elsewhere = here.clone();
        elsewhere.redact_for_network();

        let reason = |s: &MiningState| s.restart.as_ref().map(|r| r.reason.clone()).unwrap_or_default();
        assert!(reason(&here).contains("/home/someone/miner/config.json"), "{}", reason(&here));
        assert!(!serde_json::to_string(&elsewhere).unwrap().contains("someone"));
        assert_eq!(elsewhere.restart.map(|r| r.attempt), Some(1), "that it is being tried again may be seen");
        w.stop();
    }

    #[test]
    fn a_miner_started_again_at_once_has_one_watchdog() {
        let mut w = single(cfg(MinerKind::Xmrig));
        let lease = Instant::now() + Duration::from_secs(30);
        w.launch(long_running(), lease, Instant::now(), 1, "/", MinerKind::Xmrig).unwrap();

        w.stop();
        w.launch(long_running(), lease, Instant::now(), 1, "/", MinerKind::Xmrig).unwrap();
        std::thread::sleep(Duration::from_millis(700));

        assert_eq!(Arc::strong_count(&w.watchdogs) - 1, 1, "the first miner's watchdog is gone");
        w.stop();
    }

    #[test]
    fn backoff_grows_and_caps() {
        let s: Vec<u64> = (1..=8).map(|a| backoff(a).as_secs()).collect();
        assert_eq!(s, [30, 60, 120, 240, 480, 600, 600, 600]);
    }

    #[test]
    fn a_game_pauses_mining_and_it_resumes_after() {
        // "The game" is this very test program, found like any other.
        let me = std::env::current_exe().unwrap();
        let name = me.file_name().unwrap().to_string_lossy().to_string();
        let gaming = super::super::gaming::GamePause {
            programs: vec![name.clone()],
            detect_libraries: false,
            resume_after_s: 0.0,
            ..Default::default()
        };
        #[cfg(windows)]
        let long = "ping -n 30 127.0.0.1 >NUL";
        #[cfg(unix)]
        let long = "sleep 30";
        let mut w = shell_mining(long, gaming.clone());
        w.poll(Instant::now());
        // The game already runs: Mining turns on, but no miner starts.
        w.start(1.0, Instant::now() + Duration::from_secs(60), Instant::now()).unwrap();
        assert!(!w.lanes()[0].started(), "no miner during a game");
        w.renew(Instant::now() + Duration::from_secs(60), Instant::now());
        w.poll(Instant::now());
        assert!(w.started() && !w.running(), "on, waiting for the game");
        let st = w.handle().lock().unwrap().clone();
        assert_eq!(st.paused.unwrap().game.as_deref(), Some(name.as_str()));
        assert!(w.take_events().iter().any(|e| e.kind == "workload.mining.pause"));
        // While paused, (re)starting mining starts no miner.
        w.start(1.0, Instant::now() + Duration::from_secs(60), Instant::now()).unwrap();
        assert!(!w.lanes()[0].started());
        // The "game" leaves the list: mining resumes by itself.
        let base = w.ctx.lock().unwrap().mining.clone();
        w.ctx_override(MiningConfig { gaming: super::super::gaming::GamePause { programs: vec![], ..gaming }, ..base });
        let t = Instant::now();
        while !w.lanes()[0].started() {
            assert!(t.elapsed() < Duration::from_secs(10), "not resumed");
            std::thread::sleep(Duration::from_millis(100));
            w.renew(Instant::now() + Duration::from_secs(60), Instant::now());
            w.poll(Instant::now());
        }
        assert!(w.take_events().iter().any(|e| e.kind == "workload.mining.resume"));
        w.stop();
    }

    /// Deleting the program does not stop the one that runs: the guard must
    /// still ask for the temperature of what it heats.
    #[test]
    fn a_running_miner_counts_even_when_its_binary_vanished() {
        let mut ctx = shell_context("x", no_games());
        let mining = &mut ctx.mining;
        let gone = std::env::temp_dir().join("hh-no-such-miner");
        mining.profiles[0].binary = Some(gone);
        mining.profiles.push(MinerProfile {
            id: "cpu".into(),
            binary: Some(std::env::current_exe().unwrap()),
            ..cfg(MinerKind::Xmrig)
        });
        mining.cpu_lane = CpuLane { enabled: true, selected: Some("cpu".into()), ..Default::default() };
        let mut w = MiningWorkload::new(Box::new(move || ctx.clone()));
        assert_eq!(w.heats(), &[DeviceKind::Cpu], "only the CPU miner can start");
        w.main
            .launch(long_running(), Instant::now() + Duration::from_secs(30), Instant::now(), 0, "", MinerKind::None)
            .unwrap();
        assert!(w.heats().contains(&DeviceKind::Gpu) && w.heats().contains(&DeviceKind::Cpu), "{:?}", w.heats());
        w.stop();
        assert_eq!(w.heats(), &[DeviceKind::Cpu]);
    }

    #[test]
    fn a_vanished_binary_points_at_the_antivirus() {
        let dir = std::env::temp_dir().join(format!("hh-vanish-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("miner.exe");
        std::fs::write(&bin, b"x").unwrap();
        let mut w = single(MinerProfile { binary: Some(bin.clone()), ..cfg(MinerKind::SrbMiner) });
        w.poll(Instant::now());
        assert!(w.availability().is_available());
        std::fs::remove_file(&bin).unwrap();
        w.binary_ok.clear();
        w.poll(Instant::now());
        match w.availability() {
            Availability::Unavailable { reason, hint } => {
                assert!(reason.contains("quarantined"), "{reason}");
                assert!(hint.unwrap().contains("Protection history"));
            }
            a => panic!("{a:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hashrate_scaling() {
        assert_eq!(scale_hashrate(950.0), (950.0, "H/s"));
        let (v, u) = scale_hashrate(31_400_000.0);
        assert!((v - 31.4).abs() < 1e-9 && u == "MH/s");
    }

    #[test]
    fn an_answer_counts_even_when_the_miner_keeps_the_connection_open() {
        let answers = [
            "HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\n{\"a\":1}",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n7\r\n{\"a\":1}\r\n0\r\n\r\n",
        ];
        for answer in answers {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            let (done, wait) = std::sync::mpsc::channel::<()>();
            let server = std::thread::spawn(move || {
                let (mut s, _) = l.accept().unwrap();
                let _ = s.read(&mut [0; 1024]);
                // In two parts, as a slow miner sends it.
                let (first, rest) = answer.split_at(answer.len() - 9);
                s.write_all(first.as_bytes()).unwrap();
                std::thread::sleep(Duration::from_millis(50));
                s.write_all(rest.as_bytes()).unwrap();
                let _ = wait.recv();
            });
            let got = http_get_json(port, "/", Duration::from_millis(700));
            drop(done);
            server.join().unwrap();
            assert_eq!(got.map(|v| v["a"].as_u64()), Ok(Some(1)));
        }
    }

    #[test]
    fn http_get_reads_plain_and_chunked_answers() {
        use std::net::TcpListener;
        for (body, chunked) in [(r#"{"a":1}"#, false), (r#"{"a":2}"#, true)] {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            let t = std::thread::spawn(move || {
                let (mut s, _) = l.accept().unwrap();
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).unwrap();
                let resp = if chunked {
                    format!(
                        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
                        body.len()
                    )
                } else {
                    format!("HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n{body}")
                };
                s.write_all(resp.as_bytes()).unwrap();
            });
            let v = http_get_json(port, "/", Duration::from_secs(2)).unwrap();
            t.join().unwrap();
            assert_eq!(v["a"], if chunked { 2 } else { 1 });
        }
        // Nothing listening: an error, quickly.
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        assert!(http_get_json(port, "/", Duration::from_millis(300)).is_err());
    }

    #[test]
    fn parses_xmrig_summary() {
        let s = parse_stats(MinerKind::Xmrig, &fixture("xmrig-summary.json"));
        assert!(s.hashrate_hs.is_some());
        assert!(s.accepted.is_some() && s.rejected.is_some());
        assert_eq!(s.power_w, None);
    }

    #[test]
    fn parses_lolminer() {
        let s = parse_stats(MinerKind::LolMiner, &fixture("lolminer.json"));
        assert!(s.hashrate_hs.unwrap() > 0.0);
        assert!(s.accepted.is_some());
    }

    #[test]
    fn parses_onezerominer() {
        let s = parse_stats(MinerKind::OneZeroMiner, &fixture("onezerominer.json"));
        assert!(s.hashrate_hs.unwrap() > 0.0);
        assert!(s.accepted.is_some());
    }

    #[test]
    fn parses_srbminer() {
        let s = parse_stats(MinerKind::SrbMiner, &fixture("srbminer.json"));
        assert!(s.hashrate_hs.unwrap() > 0.0);
        assert!(s.accepted.is_some());
    }

    #[test]
    fn garbage_gives_empty_stats() {
        for p in PRESETS {
            assert_eq!(parse_stats(p.kind, &serde_json::json!({"x": [1, 2]})), MinerStats::default());
        }
    }

    fn long_running() -> Command {
        #[cfg(windows)]
        {
            let mut c = Command::new("ping");
            c.args(["-n", "30", "127.0.0.1"]);
            c
        }
        #[cfg(unix)]
        {
            let mut c = Command::new("sleep");
            c.arg("30");
            c
        }
    }

    /// A real child under the watchdog: a lease that isn't renewed kills it
    /// even if nobody polls (the engine hung).
    #[test]
    fn lease_expiry_kills_the_miner() {
        let mut w = single(cfg(MinerKind::Xmrig));
        // Generous times: this runs next to the CPU heat-load tests, which
        // keep every core busy, so sleeps can overshoot by a lot.
        w.launch(
            long_running(),
            Instant::now() + Duration::from_millis(2000),
            Instant::now(),
            1,
            "/",
            MinerKind::Xmrig,
        )
        .unwrap();
        assert!(w.running());
        std::thread::sleep(Duration::from_millis(300));
        w.renew(Instant::now() + Duration::from_millis(2500), Instant::now());
        std::thread::sleep(Duration::from_millis(300));
        let why = {
            let s = lock(&w.shared);
            format!("{:?} / tail {:?}", s.exited, s.tail)
        };
        assert!(w.running(), "renewed: {why}");
        std::thread::sleep(Duration::from_millis(3500));
        assert!(!w.running() && !w.started(), "watchdog killed it");
        // A lease kill is not a crash: the next start may go ahead.
        assert!(lock(&w.shared).exited.as_deref().is_some_and(|e| e.starts_with("lease")));
    }

    #[test]
    fn stop_kills_at_once_and_quit_is_reported() {
        let mut w = single(cfg(MinerKind::Xmrig));
        w.launch(long_running(), Instant::now() + Duration::from_secs(30), Instant::now(), 1, "/", MinerKind::Xmrig)
            .unwrap();
        let t = Instant::now();
        w.stop();
        assert!(!w.started() && t.elapsed() < Duration::from_secs(5));
        // A miner that quits by itself: why is told once.
        #[cfg(windows)]
        let quick = {
            let mut c = Command::new("cmd");
            c.args(["/C", "echo bad wallet WALLETADDR123 && exit 3"]);
            c
        };
        #[cfg(unix)]
        let quick = {
            let mut c = Command::new("sh");
            c.args(["-c", "echo bad wallet WALLETADDR123; exit 3"]);
            c
        };
        w.launch(quick, Instant::now() + Duration::from_secs(30), Instant::now(), 1, "/", MinerKind::Xmrig).unwrap();
        let t = Instant::now();
        while w.started() {
            assert!(t.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(200));
        assert!(w.output_tail().iter().all(|l| !l.contains("WALLETADDR123")), "{:?}", w.output_tail());
        let why = w.take_exit().expect("it ended by itself");
        assert!(why.contains("miner quit") && !why.contains("WALLETADDR123"), "{why}");
        assert_eq!(w.take_exit(), None, "told once");
    }

    /// A miner that only redraws its progress line (\r, never \n) and
    /// prints one endless line, read while it still runs.
    #[test]
    fn output_with_only_carriage_returns_is_split_and_bounded() {
        struct Progress {
            data: Vec<u8>,
            at: usize,
            shared: Arc<Mutex<Shared>>,
            seen_while_running: Option<Vec<String>>,
        }
        impl Read for Progress {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.at == self.data.len() {
                    // Still running (the first time it is asked for more): what is in the tail now.
                    let shared = &self.shared;
                    self.seen_while_running.get_or_insert_with(|| lock(shared).tail.iter().cloned().collect());
                    return Ok(0);
                }
                let n = buf.len().min(8 << 10).min(self.data.len() - self.at);
                buf[..n].copy_from_slice(&self.data[self.at..self.at + n]);
                self.at += n;
                Ok(n)
            }
        }
        let mut data = Vec::new();
        for i in 0..10_000 {
            data.extend_from_slice(format!("progress {i}\r").as_bytes());
        }
        data.extend_from_slice(&[b'x'; 100_000]);
        data.extend_from_slice(b"\rprogress done\r");
        let shared = Arc::new(Mutex::new(Shared::default()));
        let mut r = Progress { data, at: 0, shared: Arc::clone(&shared), seen_while_running: None };

        lane::read_output(&mut r, &shared, &[]);

        let seen = r.seen_while_running.expect("read to the end");
        assert_eq!(seen.last().map(String::as_str), Some("progress done"), "split on \\r as it comes");
        assert!(seen.len() <= TAIL_LINES);
        let long = seen.iter().find(|l| l.starts_with('x')).expect("the long line, cut");
        assert_eq!(long.len(), lane::LINE_MAX, "its start is kept");
        assert!(seen.iter().any(|l| l == "progress 9999"));
    }

    /// A line longer than is kept: no part of a secret is left in it.
    #[test]
    fn a_cut_line_keeps_no_part_of_a_secret() {
        let secret = "WALLETSECRET123456".to_string();
        let mut line = "\u{1b}[32m".repeat(10);
        line.push_str(&secret);
        // The secret again, across where the kept bytes end.
        let end = lane::LINE_MAX + secret.len();
        line.push_str(&"x".repeat(end - 10 - line.len()));
        line.push_str(&secret);
        line.push_str(&"x".repeat(1000));
        line.push('\n');
        let shared = Arc::new(Mutex::new(Shared::default()));

        lane::read_output(line.as_bytes(), &shared, std::slice::from_ref(&secret));

        let tail: Vec<String> = lock(&shared).tail.iter().cloned().collect();
        assert_eq!(tail.len(), 1);
        assert!(tail[0].len() <= lane::LINE_MAX);
        assert!(tail[0].contains(REDACTED));
        for n in 4..=secret.len() {
            assert!(!tail[0].contains(&secret[..n]), "a part of the secret is left: {}", &secret[..n]);
        }
    }

    /// The watchdog reads the miner's API and stats() shows it.
    #[test]
    fn stats_come_from_the_api() {
        use std::net::TcpListener;
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let body = serde_json::to_string(&fixture("xmrig-summary.json")).unwrap();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(mut s) = s else { return };
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf);
                let _ =
                    s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes());
            }
        });
        let mut w = single(cfg(MinerKind::Xmrig));
        w.launch(
            long_running(),
            Instant::now() + Duration::from_secs(30),
            Instant::now(),
            port,
            "/1/summary",
            MinerKind::Xmrig,
        )
        .unwrap();
        let t = Instant::now();
        while w.stats().is_empty() {
            assert!(t.elapsed() < Duration::from_secs(8), "no stats");
            std::thread::sleep(Duration::from_millis(100));
        }
        let st = w.stats();
        assert_eq!(st[0].id, "hashrate");
        w.stop();
        assert!(w.stats().is_empty());
    }

    /// A miner that quit by itself leaves nothing behind that says it runs.
    #[test]
    fn a_miner_that_quit_by_itself_is_not_shown_as_running() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let body = serde_json::to_string(&fixture("xmrig-summary.json")).unwrap();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(mut s) = s else { return };
                let _ = s.read(&mut [0u8; 1024]);
                let _ =
                    s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes());
            }
        });
        // Runs a few seconds (the API is first read after 3 s), then quits.
        #[cfg(windows)]
        let quits = {
            let mut c = Command::new("ping");
            c.args(["-n", "6", "127.0.0.1"]);
            c
        };
        #[cfg(unix)]
        let quits = {
            let mut c = Command::new("sleep");
            c.arg("5");
            c
        };
        let mut w = single(cfg(MinerKind::Xmrig));
        w.poll(Instant::now());
        w.launch(quits, Instant::now() + Duration::from_secs(60), Instant::now(), port, "/1/summary", MinerKind::Xmrig)
            .unwrap();
        w.poll(Instant::now());
        assert_eq!(w.handle().lock().unwrap().running.as_deref(), Some("p1"));
        let t = Instant::now();
        while w.stats().is_empty() {
            assert!(t.elapsed() < Duration::from_secs(8), "no stats");
            std::thread::sleep(Duration::from_millis(100));
        }
        while w.started() {
            assert!(t.elapsed() < Duration::from_secs(15), "the stand-in should have quit");
            std::thread::sleep(Duration::from_millis(100));
        }

        assert!(w.take_exit().is_some_and(|e| e.contains("miner quit")));
        w.poll(Instant::now());

        assert!(w.stats().is_empty(), "no numbers of a miner that is gone");
        assert_eq!(w.handle().lock().unwrap().running, None);
    }

    /// A refresh setting no check would let through (not a number) still
    /// gives a refresh time, not a panic.
    #[test]
    fn a_refresh_that_is_no_number_does_not_stop_polling() {
        let p = cfg(MinerKind::Xmrig);
        let ctx = MiningContext {
            mining: MiningConfig {
                selected: Some(p.id.clone()),
                profiles: vec![p],
                prices: PriceFeedConfig { enabled: false, refresh_min: f64::NAN, account_stats: false },
                ..Default::default()
            },
            price_per_kwh: 5.5,
            currency: "CZK".into(),
        };

        let mut w = MinerWorkload::new(Box::new(move || ctx.clone()));
        w.poll(Instant::now());

        assert!(w.handle().lock().unwrap().profiles.len() == 1);
    }

    #[test]
    fn a_new_algorithm_forgets_the_old_hashrate() {
        let ctx = Arc::new(Mutex::new(two_profiles(20.0, 30.0, Switching::Manual)));
        ctx.lock().unwrap().mining.profiles[0].hashrate_hs = Some(5e6);
        let src = Arc::clone(&ctx);
        let mut w = MinerWorkload::new(Box::new(move || src.lock().unwrap().clone()));
        let running = ctx.lock().unwrap().mining.profiles[0].clone();
        w.measured.push((running, lane::Measured { hashrate_hs: Some(135e12), power_w: Some(206.0) }));
        let estimate = |w: &mut MinerWorkload| {
            w.poll(Instant::now());
            let e = w.handle().lock().unwrap().profiles[0].estimate.clone();
            (e.hashrate_hs, e.power_w, e.hashrate_measured)
        };
        assert_eq!(estimate(&mut w), (Some(135e12), Some(206.0), true));
        // Where it is paid out changes nothing about how fast it is.
        ctx.lock().unwrap().mining.profiles[0].worker = "rig2".into();
        assert_eq!(estimate(&mut w), (Some(135e12), Some(206.0), true));
        ctx.lock().unwrap().mining.profiles[0].algorithm = "kawpow".into();
        assert_eq!(estimate(&mut w), (Some(5e6), Some(100.0), false), "as entered, until it is measured again");
    }

    /// The API answers just after the miner was stopped.
    #[test]
    fn a_late_answer_is_not_shown_for_a_stopped_miner() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let body = serde_json::to_string(&fixture("xmrig-summary.json")).unwrap();
        let (asked, was_asked) = std::sync::mpsc::channel();
        let (answer, may_answer) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let _ = s.read(&mut [0u8; 1024]);
            asked.send(()).unwrap();
            may_answer.recv().unwrap();
            let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes());
        });
        let mut w = single(cfg(MinerKind::Xmrig));
        w.launch(
            long_running(),
            Instant::now() + Duration::from_secs(30),
            Instant::now(),
            port,
            "/1/summary",
            MinerKind::Xmrig,
        )
        .unwrap();
        was_asked.recv_timeout(Duration::from_secs(8)).unwrap();
        w.stop();
        answer.send(()).unwrap();
        server.join().unwrap();
        let t = Instant::now();
        while Arc::strong_count(&w.watchdogs) > 1 {
            assert!(t.elapsed() < Duration::from_secs(5), "the watchdog ends");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(w.stats().is_empty());
    }
}
