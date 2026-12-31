//! How far off is the estimate in rooms that aren't what they were described
//! as? Two hundred made-up rooms with real-life trouble: wrong insulation,
//! walls that store heat, weather, airing nobody logs, people counted wrong,
//! corrections rounded to half a degree. The limits below are what the model
//! reaches today plus some room, so a change that makes it worse fails here.
//!
//! `cargo test -p hashheater-core --test room_sim -- --nocapture` prints the
//! numbers.

use hashheater_core::config::{LearnedOffset, RoomActivity, RoomConfig};
use hashheater_core::physics::{Boundary, BoundaryKind, RoomGeometry, Surroundings, AIR_W_PER_M3H_K};
use hashheater_core::room::replay::{replay, Moment, Shown};
use std::f64::consts::TAU;

const STEP_S: f64 = 300.0;
const DAY: usize = 288;
const DAYS: usize = 14;
const N: usize = DAYS * DAY;
const PERSON_W: f64 = 70.0;

/// Splitmix64: the same rooms on every machine.
struct Rng(u64);

impl Rng {
    fn unit(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
    }
    fn between(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.unit()
    }
    fn normal(&mut self, sd: f64) -> f64 {
        sd * (-2.0 * (1.0 - self.unit()).ln()).sqrt() * (TAU * self.unit()).cos()
    }
}

/// What happened in one room, and how it was described.
struct Room {
    described: RoomConfig,
    outdoor: Vec<f64>,
    machine_w: Vec<f64>,
    running: Vec<bool>,
    people: u8,
    /// The real temperature.
    air: Vec<f64>,
    /// What somebody typed in, if anything.
    typed: Vec<Option<f64>>,
}

/// What neither the description nor a correction can tell apart from a
/// room that simply loses more or less heat.
#[derive(Clone, Copy)]
struct Trouble {
    /// Real power of the machines to the measured one.
    power: f64,
    /// Sun through the windows at noon, two days of three.
    sun_w: f64,
    /// How much warmer the neighbours really are.
    neighbours_c: f64,
}

const NONE: Trouble = Trouble { power: 1.0, sun_w: 0.0, neighbours_c: 0.0 };

fn room(seed: u64) -> Room {
    troubled(seed, NONE)
}

fn troubled(seed: u64, trouble: Trouble) -> Room {
    let r = &mut Rng(seed);
    let geometry = RoomGeometry { width_m: r.between(2.5, 5.0), length_m: r.between(3.0, 6.5), height_m: 2.6 };
    let volume = geometry.volume_m3();
    let outdoor_mean = r.between(-3.0, 8.0);
    let neighbours = r.between(16.0, 21.0);
    let surface = |name: &str, kind, area_m2, u_value| Boundary {
        name: name.into(),
        kind,
        area_m2,
        u_value,
        ..Default::default()
    };
    let wall = geometry.length_m * geometry.height_m;
    let boundaries = vec![
        surface("Outer wall", BoundaryKind::Outdoor, wall, r.between(0.3, 1.3)),
        surface("Inner walls", BoundaryKind::Heated, 2.0 * wall, r.between(0.6, 1.6)),
        surface("Floor", BoundaryKind::Heated, geometry.floor_m2(), r.between(0.4, 1.0)),
        surface("Ceiling", BoundaryKind::Heated, geometry.floor_m2(), r.between(0.4, 1.0)),
    ];
    let described = RoomConfig {
        geometry,
        boundaries,
        surroundings: Surroundings {
            outdoor_c: outdoor_mean + r.normal(3.0),
            heated_c: neighbours + r.normal(1.5),
            ..Default::default()
        },
        ..Default::default()
    };
    described.validate().unwrap();

    // The real room: the same walls, but losing more or less than described,
    // and with the air and the walls as two separate stores of heat.
    let model = described.thermal(RoomActivity::default()).model;
    let wrong = r.normal(0.35).exp();
    let truth = |outdoor: f64, neighbour: f64| {
        let s = Surroundings { outdoor_c: outdoor, heated_c: neighbour, ..described.surroundings };
        let t = RoomConfig { surroundings: s, ..described.clone() }.thermal(RoomActivity::default());
        (t.model.loss_w_per_k * wrong, t.base_c)
    };
    let air_j = geometry.air_heat_capacity() * r.between(3.0, 7.0);
    let walls_j = model.heat_capacity_j_per_k * r.normal(0.4).exp();
    let between_w = r.between(6.0, 14.0) * volume;

    let always_on = r.unit() < 0.4;
    let lives = 1 + (r.unit() * 2.0) as u8;
    let mut out = Room {
        described: described.clone(),
        outdoor: Vec::new(),
        machine_w: Vec::new(),
        running: Vec::new(),
        people: lives,
        air: Vec::new(),
        typed: vec![None; N],
    };
    let (mut drift, mut level, mut airing_left) = (0.0, 100.0, 0usize);
    let (mut on_from, mut on_to, mut airing_at) = (0.0, 0.0, None);
    let mut temps: Option<(f64, f64)> = None;
    for i in 0..N {
        let hour = (i % DAY) as f64 / 12.0;
        if i % DAY == 0 {
            (on_from, on_to) = (r.between(7.0, 11.0), r.between(20.0, 24.0));
            airing_at = (r.unit() < 0.6).then(|| i + (r.between(7.0, 21.0) * 12.0) as usize);
        }
        if airing_at == Some(i) {
            airing_left = 1 + (r.unit() * 4.0) as usize;
        }
        if r.unit() < STEP_S / (3.0 * 3600.0) {
            level = [90.0, 140.0, 320.0, 400.0][(r.unit() * 4.0) as usize];
        }
        // Weather that stays warmer or colder for a day or two, and nights.
        let keep = (-STEP_S / (40.0 * 3600.0)).exp();
        drift = drift * keep + r.normal(3.0 * (1.0 - keep * keep).sqrt());
        let outdoor = outdoor_mean + drift + 3.0 * ((hour - 9.0) / 24.0 * TAU).sin();
        let neighbour = neighbours + trouble.neighbours_c + 0.5 * ((hour - 14.0) / 24.0 * TAU).sin();
        let running = always_on || (on_from..on_to).contains(&hour);
        let watts = if running { level } else { 0.0 };
        // Out from 8 to 16, though the app thinks everybody is always in.
        let people_w = if (8.0..16.0).contains(&hour) { 0.0 } else { lives as f64 * PERSON_W };

        let sun = if i / DAY % 3 == 0 { 0.0 } else { ((hour - 7.0) / 10.0 * TAU / 2.0).sin() };
        let sun_w = if (7.0..17.0).contains(&hour) { trouble.sun_w * sun } else { 0.0 };
        let real_w = watts * trouble.power;

        let (loss, base) = truth(outdoor, neighbour);
        let (mut a, mut w) = temps.unwrap_or_else(|| {
            let t = base + real_w / loss;
            (t, t)
        });
        let vent = if airing_left > 0 { AIR_W_PER_M3H_K * volume * 9.0 } else { 0.0 };
        airing_left = airing_left.saturating_sub(1);
        for _ in 0..5 {
            let h = STEP_S / 5.0;
            let into_air = real_w + sun_w + people_w + between_w * (w - a) - loss * (a - base) - vent * (a - outdoor);
            (a, w) = (a + h * into_air / air_j, w + h * between_w * (a - w) / walls_j);
        }
        temps = Some((a, w));
        out.outdoor.push(outdoor);
        out.machine_w.push(watts);
        out.running.push(running);
        out.air.push(a);
    }
    // A thermometer is looked at every other day or so, and read to 0.5 °C.
    let mut i = (r.between(0.1, 1.0) * DAY as f64) as usize;
    while i < N {
        if out.running[i] {
            out.typed[i] = Some(((out.air[i] + r.normal(0.25)) * 2.0).round() / 2.0);
        }
        i += 20 + (-(1.0 - r.unit()).ln() * 1.7 * DAY as f64) as usize;
    }
    out
}

#[derive(Clone, Copy)]
struct App {
    weather: bool,
    learning: bool,
}

/// What the app shows, step by step, as the engine computes it.
fn estimate(room: &Room, app: App) -> (Vec<f64>, LearnedOffset) {
    let shown = replayed(room, app);

    (shown.iter().map(|s| s.room_c).collect(), shown.last().unwrap().learned)
}

/// Everything the app shows and knows at each step.
fn replayed(room: &Room, app: App) -> Vec<Shown> {
    let start_c = room.described.thermal(RoomActivity::default()).base_c;
    let past: Vec<Moment> = (0..N)
        .map(|i| Moment { typed_c: room.typed[i], ..moment(room, i, app.weather.then(|| room.outdoor[i / 12 * 12])) })
        .collect();

    replay(&room.described, start_c, &past, app.learning)
}

fn moment(room: &Room, i: usize, outdoor_c: Option<f64>) -> Moment {
    let heat_w = room.machine_w[i] + room.people as f64 * PERSON_W;

    Moment { seconds: STEP_S, heat_w, outdoor_c, ..Default::default() }
}

/// Typical error (RMS) after the first four days while the computer runs.
fn error(room: &Room, shown: &[f64]) -> f64 {
    let v: Vec<f64> = (4 * DAY..N).filter(|&i| room.running[i]).map(|i| (shown[i] - room.air[i]).powi(2)).collect();
    (v.iter().sum::<f64>() / v.len() as f64).sqrt()
}

/// (the middle room, the worst tenth starts here)
fn spread(mut errors: Vec<f64>) -> (f64, f64) {
    errors.sort_by(f64::total_cmp);
    (errors[errors.len() / 2], errors[errors.len() * 9 / 10])
}

#[test]
fn weather_and_learning_make_the_estimate_better() {
    let rooms: Vec<Room> = (0..200).map(room).collect();
    let run = |name: &str, app: App| {
        let (typical, bad) = spread(rooms.iter().map(|r| error(r, &estimate(r, app).0)).collect());
        println!("{name:22} typical {typical:.2} °C, worst tenth from {bad:.2} °C");
        (typical, bad)
    };
    let described = run("description only", App { weather: false, learning: false });
    let learning = run("+ learning", App { weather: false, learning: true });
    let both = run("+ learning + weather", App { weather: true, learning: true });
    assert!(learning.0 < described.0 && learning.1 < described.1);
    assert!(both.0 < learning.0 && both.1 < learning.1);
    assert!(both.0 < 0.9 && both.1 < 1.5, "worse than it was: {both:?}");
}

#[test]
fn learning_helps_also_where_the_heat_or_the_neighbours_are_wrong() {
    // With what learning reaches today plus some room.
    let troubles = [
        ("machines take 30 % more", Trouble { power: 1.3, ..NONE }, (1.0, 1.8)),
        ("machines take 30 % less", Trouble { power: 0.7, ..NONE }, (1.0, 1.8)),
        ("neighbours 4 °C colder", Trouble { neighbours_c: -4.0, ..NONE }, (1.0, 1.8)),
        // The model knows nothing of the sun: the weakest spot.
        ("sun up to 400 W", Trouble { sun_w: 400.0, ..NONE }, (1.5, 2.7)),
        ("all at once", Trouble { power: 1.3, sun_w: 400.0, neighbours_c: -4.0 }, (1.5, 2.7)),
    ];
    for (name, trouble, limit) in troubles {
        let rooms: Vec<Room> = (0..100).map(|seed| troubled(seed, trouble)).collect();
        let run = |learning| {
            spread(rooms.iter().map(|r| error(r, &estimate(r, App { weather: true, learning }).0)).collect())
        };
        let (described, learned) = (run(false), run(true));
        println!(
            "{name:24} typical {:.2} -> {:.2} °C, worst tenth from {:.2} -> {:.2} °C",
            described.0, learned.0, described.1, learned.1
        );
        assert!(learned.0 < described.0 && learned.1 < described.1, "{name}: {described:?} {learned:?}");
        assert!(learned.0 < limit.0 && learned.1 < limit.1, "{name}: worse than it was: {learned:?}");
    }
}

#[test]
fn the_doubt_is_neither_too_narrow_nor_too_wide() {
    let rooms: Vec<Room> = (1000..1200).map(room).collect();
    for weather in [false, true] {
        let app = App { weather, learning: true };
        // Never corrected, just corrected, a while ago, long ago.
        let mut within = [(0, 0); 4];
        for r in &rooms {
            let shown = replayed(r, app);
            let first = r.typed.iter().position(Option::is_some).unwrap_or(N);
            for i in (0..N).filter(|&i| r.running[i]) {
                let corrected = i > first;
                let when = match shown[i].learning.weight {
                    _ if !corrected => 0,
                    w if w < 0.3 => 1,
                    w if w < 0.8 => 2,
                    _ => 3,
                };
                let doubt_c = shown[i].learning.doubt_c(shown[i].learned, corrected, weather);
                within[when].0 += usize::from((shown[i].room_c - r.air[i]).abs() <= doubt_c);
                within[when].1 += 1;
            }
        }
        let share = within.map(|(inside, all)| 100.0 * inside as f64 / all as f64);
        println!("weather {weather}: within the doubt {share:.0?} % of the time");
        assert!(share.iter().all(|s| (85.0..=97.0).contains(s)), "weather {weather}: {share:?}");
    }
}

/// The computer whose temperature counted falls asleep, and another in the
/// room carries on from the last one it heard: with what corrections taught
/// (`offset`), and its own look at the weather, half an hour apart. The
/// most the two differ over the next day had the first one stayed awake.
fn drift_after_hand_over(room: &Room, offset: impl Fn(LearnedOffset) -> LearnedOffset) -> f64 {
    let from = 10 * DAY;
    let main = replayed(room, App { weather: true, learning: true });
    let config = RoomConfig { learned: offset(main[from].learned), ..room.described.clone() };
    // Until somebody corrects it: from then on they are the same again.
    let until = (from + 1..from + DAY).find(|&i| room.typed[i - 1].is_some()).unwrap_or(from + DAY);
    let past: Vec<Moment> =
        (from + 1..until).map(|i| moment(room, i, Some(room.outdoor[(i - 6) / 12 * 12 + 6]))).collect();

    let shown = replay(&config, main[from].room_c, &past, false);
    shown.iter().zip(&main[from + 1..]).map(|(s, m)| (s.room_c - m.room_c).abs()).fold(0.0, f64::max)
}

#[test]
fn another_machine_takes_over_without_a_jump() {
    let rooms: Vec<Room> = (0..200).map(room).collect();
    let run = |name: &str, offset: fn(LearnedOffset) -> LearnedOffset| {
        let (typical, bad) = spread(rooms.iter().map(|r| drift_after_hand_over(r, offset)).collect());
        println!("{name:22} typical {typical:.2} °C, worst tenth from {bad:.2} °C");
        (typical, bad)
    };
    let shared = run("learning shared", |l| l);
    let alone = run("learning not shared", |_| LearnedOffset::default());
    assert!(shared.1 < 0.3, "{shared:?}");
    assert!(alone.0 > 0.3, "without sharing there is a jump, so this test can fail: {alone:?}");
}

#[test]
fn one_typo_is_forgotten() {
    // Somebody types 5 °C too much, once in the first week.
    let at_the_end: Vec<f64> = (0..100)
        .filter_map(|seed| {
            let good = room(seed);
            let mut typo = room(seed);
            let at = (3 * DAY..7 * DAY).find(|&i| typo.typed[i].is_some())?;
            typo.typed[at] = typo.typed[at].map(|t| t + 5.0);
            let app = App { weather: true, learning: true };
            let (a, b) = (estimate(&good, app).0, estimate(&typo, app).0);
            Some((a[N - 1] - b[N - 1]).abs())
        })
        .collect();
    assert!(at_the_end.len() > 50);
    let (typical, bad) = spread(at_the_end);
    println!("typo of 5 °C, a week later: typical {typical:.2} °C, worst tenth from {bad:.2} °C");
    assert!(typical < 0.3 && bad < 1.5, "{typical} {bad}");
}

#[test]
fn learning_stays_calm_when_corrected_all_the_time() {
    // Corrected every hour, always to the truth: nothing may swing.
    for seed in 0..40 {
        let mut r = room(seed);
        for i in (0..N).step_by(12) {
            r.typed[i] = Some(r.air[i]);
        }
        let app = App { weather: true, learning: true };
        let (shown, learned) = estimate(&r, app);
        assert!(learned.offset_c.abs() < LearnedOffset::MAX_C, "room {seed} ran away: {learned:?}");
        assert!(error(&r, &shown) < error(&r, &estimate(&room(seed), app).0), "room {seed}: more corrections, worse");
    }
}
