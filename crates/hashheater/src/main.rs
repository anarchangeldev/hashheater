use clap::{Parser, Subcommand};
use hashheater_core::heat::{self, HeatAssumptions};
use hashheater_core::physics::{Construction, Insulation, RoomGeometry, RoomModel};
use hashheater_core::sensors::{Availability, Quality, Reading, SensorHub};
use hashheater_core::settings::Settings;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Parser)]
#[command(name = "hashheater", version = hashheater_core::VERSION, about = "Your PC is a space heater. Make it a useful one.")]
struct Cli {
    /// Use simulated hardware instead of real sensors
    #[arg(long, global = true)]
    sim: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

mod tui;

#[derive(Subcommand)]
enum Command {
    /// Terminal dashboard (default)
    Tui,
    /// Show which sensors and devices were found
    Detect,
    /// Print the API token (paste it into the web dashboard's Settings)
    Token,
    /// How far off the room estimate was, from the temperatures you typed in
    ModelReport {
        /// How many days back to look
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u16).range(1..))]
        days: u16,
        /// Run the stored history through today's model instead of taking
        /// what was shown then
        ///
        /// It goes by what was stored: heat from people, the cat and the
        /// heater only since versions that keep it (before that the machines'
        /// heat alone), and the outdoor temperature of the settings where none
        /// is stored. It starts at the first stored estimate, so the first
        /// days still carry that one's error.
        #[arg(long)]
        replay: bool,
    },
    /// Print live heat readings every second
    Watch {
        /// Room size W×L×H in metres, e.g. 3.5x5x3
        #[arg(long, default_value = "3.5x5x3")]
        room: String,
        /// Current room temperature, °C
        #[arg(long, default_value_t = 20.0)]
        room_temp: f64,
        /// Target room temperature, °C
        #[arg(long, default_value_t = 23.0)]
        target: f64,
    },
    /// Run the engine with the local API and web dashboard
    Serve {
        #[arg(long, default_value_t = hashheater_core::DEFAULT_PORT)]
        port: u16,
        /// Turn the fleet on (LAN + mDNS) for this run, whatever the saved setting is
        #[arg(long)]
        lan: bool,
        /// Extra host names to accept with --lan, e.g. my-pc.local
        #[arg(long = "allow-host")]
        allow_hosts: Vec<String>,
        /// Folder with the built dashboard (ui/dist)
        #[arg(long)]
        ui_dir: Option<std::path::PathBuf>,
        /// Don't record history to disk
        #[arg(long)]
        no_history: bool,
    },
}

fn parse_room(s: &str) -> anyhow::Result<RoomGeometry> {
    let p: Vec<f64> = s.split(['x', 'X', '×']).map(|v| v.trim().parse()).collect::<Result<_, _>>()?;
    anyhow::ensure!(p.len() == 3 && p.iter().all(|v| *v > 0.0), "expected W×L×H, e.g. 3.5x5x3");
    Ok(RoomGeometry { width_m: p[0], length_m: p[1], height_m: p[2] })
}

fn fmt(r: Option<Reading>, unit: &str) -> String {
    match r {
        Some(Reading { value, quality: Quality::Measured }) => format!("{value:.0} {unit}"),
        Some(Reading { value, quality: Quality::Estimated }) => format!("~{value:.0} {unit} (est.)"),
        None => "—".into(),
    }
}

fn fmt_duration(s: f64) -> String {
    let m = (s / 60.0).round() as u64;
    if m < 60 {
        format!("{m} min")
    } else {
        format!("{} h {:02} min", m / 60, m % 60)
    }
}

fn hub(sim: bool) -> SensorHub {
    if sim {
        SensorHub::simulated()
    } else {
        SensorHub::with_default_providers()
    }
}

fn detect(sim: bool) {
    let mut hub = hub(sim);
    // CPU load needs two readings some time apart.
    hub.poll();
    std::thread::sleep(Duration::from_millis(500));
    let samples = hub.poll();
    println!("Providers:");
    for st in hub.statuses() {
        match st.availability {
            Availability::Available => println!("  ✅ {}", st.label),
            Availability::Unavailable { reason, hint } => {
                println!("  ❌ {} — {reason}", st.label);
                if let Some(h) = hint {
                    println!("     ↳ {h}");
                }
            }
        }
    }
    println!("\nDevices:");
    for s in samples {
        println!("  • {} [{}]  power {}  temp {}", s.name, s.id, fmt(s.power_w, "W"), fmt(s.temp_c, "°C"));
    }
}

fn model_report(days: u16, again: bool) -> anyhow::Result<()> {
    use hashheater_core::room::learning::{CORRECTED, DESCRIBED};
    use hashheater_core::room::{replay::Past, report::Report};
    use hashheater_core::storage::{default_db_path, Store};
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs() as i64;
    let from = now - i64::from(days) * 86_400;
    let events = match default_db_path().filter(|p| p.exists()) {
        Some(p) => {
            let s = Store::open_read_only(&p)?;
            let described = s.events_of(DESCRIBED, 0)?;
            let typed = if again {
                let config = match hashheater_core::config::default_config_path() {
                    Some(p) => hashheater_core::config::Config::load(&p)?,
                    None => Default::default(),
                };
                // Only since the room is described as it is now.
                let from = described.iter().map(|e| e.ts).max().map_or(from, |d| d.max(from));
                Past::stored(&s, from)?.map(|past| past.estimated_again(&config.room)).unwrap_or_default()
            } else {
                s.events_of(CORRECTED, 0)?
            };
            [typed, described].concat()
        }
        None => Vec::new(),
    };
    let Some(r) = Report::of(&events, from) else {
        println!("No usable corrections in the last {days} days, or since the room's description changed.");
        println!("Type the real temperature into the app now and then, a few hours apart.");
        return Ok(());
    };
    // Without this, -0.04 prints as "-0.0".
    let tenth = |v: f64| (v * 10.0).round() / 10.0 + 0.0;
    println!("     when      estimate    real   error");
    for c in &r.corrections {
        let h = (now - c.ts).max(0) / 3600;
        let ago = if h < 48 { format!("{h} h ago") } else { format!("{} days ago", h / 24) };
        println!("{ago:>12}  {:>7.1} °C {:>5.1} °C {:>+5.1} °C", c.estimated_c, c.typed_c, tenth(c.error_c()));
    }
    if r.says_something() {
        println!(
            "\nTypical error {:.1} °C, worst {:.1} °C, on average {:+.1} °C.",
            r.typical_c,
            r.worst_c,
            tenth(r.lean_c)
        );
    } else {
        println!("\nToo few corrections to say how good the model is: {} of {}.", r.corrections.len(), Report::ENOUGH);
    }
    println!("(+ means the room was warmer than the estimate)");
    if r.too_soon > 0 {
        println!("Left out: {} typed within 3 hours of another one, too soon to say anything.", r.too_soon);
    }
    if r.says_something() && r.corrections.len() < 5 {
        println!("Only {} so far, so take these numbers with a pinch of salt.", r.corrections.len());
    }
    Ok(())
}

fn watch(sim: bool, room: RoomGeometry, room_temp: f64, target: f64) {
    let mut hub = hub(sim);
    let assumptions = HeatAssumptions::default();
    let model = RoomModel::estimate(room, Insulation::Average, Construction::Medium);
    hub.poll(); // first CPU reading needs a baseline
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let samples = hub.poll();
        let sum = heat::summarize(&samples, &assumptions);
        let fc = heat::forecast(&model, room_temp, room_temp, sum.heat_w.value, target);
        let devices: Vec<String> = samples.iter().map(|s| format!("{} {}", s.id, fmt(s.power_w, "W"))).collect();
        let ttt = fc.time_to_target_s.map_or("never at this power".into(), fmt_duration);
        println!(
            "🔥 heat {} | {} | exhaust +{:.1} °C | room max {:.1} °C | {target:.1} °C in {ttt}",
            fmt(Some(sum.heat_w), "W"),
            devices.join(", "),
            sum.exhaust_delta_k.unwrap_or(0.0),
            fc.equilibrium_c,
        );
    }
}

/// `ui/dist` in the working directory, next to the executable, or in the repo.
fn ui_candidates() -> Vec<PathBuf> {
    let mut candidates = vec![PathBuf::from("ui/dist")];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("ui"));
            candidates.push(dir.join("../../ui/dist")); // target/debug → repo
        }
    }
    candidates
}

fn serve(
    sim: bool,
    port: u16,
    lan: bool,
    allow_hosts: Vec<String>,
    ui_dir: Option<PathBuf>,
    no_history: bool,
) -> anyhow::Result<()> {
    use hashheater_server::{app, UiSource};

    // Check first: on macOS a second listener on 127.0.0.1 can bind next to one
    // on 0.0.0.0 without an error, so bind() alone doesn't catch it.
    if app::already_running(port) {
        anyhow::bail!(
            "HashHeater is already running on port {port} (open http://localhost:{port}), \
             or pick another port with --port"
        );
    }
    let ui = UiSource::detect(ui_dir, &ui_candidates());
    let ui_desc = ui.describe();
    let rt = tokio::runtime::Runtime::new()?;
    // Always localhost; the fleet adds LAN listeners itself when turned on.
    let listener = match rt.block_on(tokio::net::TcpListener::bind(("127.0.0.1", port))) {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => anyhow::bail!(
            "port {port} is already in use. HashHeater may already be running \
             (open http://localhost:{port}), or pick another port with --port"
        ),
        Err(e) => return Err(e.into()),
    };
    let built = app::build(app::Options {
        sim,
        allow_hosts,
        ui,
        history: !no_history,
        port,
        lan,
        handle: rt.handle().clone(),
        home: None,
        dial: Vec::new(),
    })?;
    let fleet = built.running.fleet.status();

    println!(
        "🔥 HashHeater {}{} running at http://localhost:{port}",
        hashheater_core::VERSION,
        if sim { " (simulated)" } else { "" }
    );
    println!("   dashboard: {ui_desc}");
    if let Some(p) = &built.db_path {
        println!("   history:   {}", p.display());
    }
    println!("   API token: {}", built.token_path.display());
    if !fleet.enabled {
        println!("   fleet off (turn it on in the dashboard's Fleet tab, or run with --lan)");
    } else if fleet.active {
        println!(
            "   🌐 fleet on as \"{}\" ({}). Others on this network can read this machine's heat and room.",
            fleet.name,
            fleet.listening.join(", ")
        );
    } else if !fleet.pending_networks.is_empty() {
        println!(
            "   ⏸ fleet paused: this network ({}) isn't approved yet. Approve it in the dashboard's Fleet tab.",
            fleet.pending_networks.join(", ")
        );
    } else {
        println!("   ⏸ fleet on, but no home network found (VPN and virtual adapters are never used)");
    }
    if let Some(e) = &fleet.error {
        println!("   ⚠ fleet: {e}");
    }

    let (router, running) = (built.router, built.running);
    // A task of its own: it answers until everything here has ended, so the
    // app doesn't take over while this one still holds the right to heat.
    let service = router.into_make_service_with_connect_info::<std::net::SocketAddr>();
    let server = rt.spawn(async move { axum::serve(listener, service).await });
    let served = rt.block_on(async {
        tokio::select! {
            ended = server => ended.map_err(std::io::Error::other).and_then(|served| served),
            () = asked_to_stop() => Ok(()),
            () = broken(&running) => Ok(()),
        }
    });
    let broke = running.broke();
    running.stop();

    served?;
    anyhow::ensure!(!broke, "HashHeater's engine broke; hashheater.log in the data folder says where");
    Ok(())
}

/// Ctrl-C, the terminal being closed, or the system ending the program. What
/// heats is stopped then; Folding@home would go on otherwise.
#[cfg(unix)]
async fn asked_to_stop() {
    use tokio::signal::unix::{signal, SignalKind};

    let asked = |kind| async move {
        match signal(kind) {
            Ok(mut signal) => signal.recv().await,
            Err(_) => std::future::pending().await,
        }
    };
    let closed = async {
        match hangup_ignored() {
            true => std::future::pending().await,
            false => asked(SignalKind::hangup()).await,
        }
    };

    tokio::select! {
        _ = asked(SignalKind::interrupt()) => {}
        _ = asked(SignalKind::terminate()) => {}
        _ = closed => {}
    }
}

/// Started with `nohup`: it is meant to outlive its terminal.
#[cfg(unix)]
fn hangup_ignored() -> bool {
    // SAFETY: with no new action given, sigaction only writes the current one.
    unsafe {
        let mut current: libc::sigaction = std::mem::zeroed();
        libc::sigaction(libc::SIGHUP, std::ptr::null(), &mut current) == 0 && current.sa_sigaction == libc::SIG_IGN
    }
}

/// Ctrl-C, the console being closed, or the system shutting down. What heats
/// is stopped then; Folding@home would go on otherwise.
#[cfg(windows)]
async fn asked_to_stop() {
    use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close, ctrl_shutdown};

    let (Ok(mut c), Ok(mut stop), Ok(mut close), Ok(mut shutdown)) =
        (ctrl_c(), ctrl_break(), ctrl_close(), ctrl_shutdown())
    else {
        return std::future::pending().await;
    };

    tokio::select! {
        _ = c.recv() => {}
        _ = stop.recv() => {}
        _ = close.recv() => {}
        _ = shutdown.recv() => {}
    }
}

/// Do `leave` and end the program when it is asked to stop, whatever the main
/// thread is busy with: one that waits for a key never hears of a closed terminal.
fn when_asked_to_stop(leave: impl FnOnce() + Send + 'static) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    std::thread::spawn(move || {
        runtime.block_on(asked_to_stop());
        leave();
        std::process::exit(0);
    });

    Ok(())
}

async fn broken(running: &hashheater_server::app::Running) {
    while !running.broke() {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    match cli.command.unwrap_or(Command::Tui) {
        Command::Tui => {
            let (settings, reset) = Settings::load(hashheater_core::config::default_config_path())?;
            tui::run(hub(cli.sim), cli.sim, settings, &reset)?
        }
        Command::Detect => detect(cli.sim),
        Command::Token => println!("{}", hashheater_server::app::token()?),
        Command::ModelReport { days, replay } => model_report(days, replay)?,
        Command::Watch { room, room_temp, target } => watch(cli.sim, parse_room(&room)?, room_temp, target),
        Command::Serve { port, lan, allow_hosts, ui_dir, no_history } => {
            serve(cli.sim, port, lan, allow_hosts, ui_dir, no_history)?
        }
    }
    Ok(())
}
