use clap::{Parser, Subcommand};
use hashheater_core::heat::{self, HeatAssumptions};
use hashheater_core::physics::{Construction, Insulation, RoomGeometry, RoomModel};
use hashheater_core::sensors::{Availability, Quality, Reading, SensorHub};
use std::time::Duration;

#[derive(Parser)]
#[command(name = "hashheater", version, about = "Your PC is a space heater. Make it a useful one.")]
struct Cli {
    /// Use simulated hardware instead of real sensors
    #[arg(long, global = true)]
    sim: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Show which sensors and devices were found
    Detect,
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
    if m < 60 { format!("{m} min") } else { format!("{} h {:02} min", m / 60, m % 60) }
}

fn hub(sim: bool) -> SensorHub {
    if sim { SensorHub::simulated() } else { SensorHub::with_default_providers() }
}

fn detect(sim: bool) {
    let mut hub = hub(sim);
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

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    match cli.command.unwrap_or(Command::Detect) {
        Command::Detect => detect(cli.sim),
        Command::Watch { room, room_temp, target } => watch(cli.sim, parse_room(&room)?, room_temp, target),
    }
    Ok(())
}
