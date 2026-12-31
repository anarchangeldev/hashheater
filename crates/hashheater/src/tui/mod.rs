//! Terminal UI. Runs its own engine, so no server is needed.

mod bigtext;
mod fire;
mod settings;

use crate::{fmt, fmt_duration};
use fire::Fire;
use hashheater_core::heat::HeatSummary;
use hashheater_core::sensors::{Availability, DeviceKind, DeviceSample, Quality, SensorHub};
use hashheater_core::settings::{ChangeError, Settings};
use hashheater_core::snapshot::Snapshot;
use hashheater_core::workload::guard::{GuardLimits, GuardState};
use hashheater_core::workload::{Mode, RunState, SharedWorkload};
use hashheater_core::DEFAULT_PORT;
use hashheater_server::app;
use hashheater_server::engine::{set_workload, ActivityHandle, Engine, EngineThread, LatestSnapshot, RoomObservation};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Cell, Gauge, Padding, Paragraph, Row, Sparkline, Table, Tabs, Wrap};
use ratatui::{DefaultTerminal, Frame};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

const EMBER: Color = Color::Rgb(255, 122, 47);
const EMBER_2: Color = Color::Rgb(255, 179, 71);
const MUTED: Color = Color::Rgb(150, 132, 120);
const LINE: Color = Color::Rgb(70, 52, 42);
const COLD: Color = Color::Rgb(108, 180, 255);
const OK: Color = Color::Rgb(123, 211, 137);
const WARN: Color = Color::Rgb(255, 204, 77);
const HOT: Color = Color::Rgb(255, 90, 90);

const HISTORY_LEN: usize = 300;
const FRAME: Duration = Duration::from_millis(80);
const TABS: [&str; 4] = ["Heater", "Devices", "Sensors", "Settings"];
const SETTINGS_TAB: usize = 3;

/// What a key would change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    /// The room or who's in it: a fleet shares these.
    Room,
    /// This computer only.
    Machine,
}

/// What `code` changes; `field` is the setting being edited.
fn change_by(code: KeyCode, on_settings: bool, field: Option<settings::Field>) -> Option<Change> {
    match code {
        KeyCode::Char('t' | 'a' | 'h' | 'p' | 'c' | '+' | '-') => Some(Change::Room),
        KeyCode::Char('w' | '[' | ']') => Some(Change::Machine),
        KeyCode::Left | KeyCode::Right => field.map(|f| if f.is_room() { Change::Room } else { Change::Machine }),
        KeyCode::Up if field.is_none() => Some(Change::Room),
        KeyCode::Down if !on_settings => Some(Change::Room),
        _ => None,
    }
}

/// Why a change can't be made here. The running app keeps its own copy of
/// the settings and would overwrite ours; a fleet only hears about changes
/// made in the app, and its room would win again after a restart.
fn refused(change: Change, app_running: bool, shared: bool) -> Option<String> {
    match change {
        _ if app_running => Some(format!("HashHeater is running, change it there (http://localhost:{DEFAULT_PORT})")),
        Change::Room if shared => Some("This room is shared with your fleet, change it in the app".into()),
        _ => None,
    }
}

/// `reset`: the parts of the settings file that made no sense and are back at their defaults.
pub fn run(hub: SensorHub, sim: bool, settings: Settings, reset: &[&str]) -> anyhow::Result<()> {
    // Record history too (and resume the room estimate); same DB as the server.
    // Not next to a running app: it records the same machine already.
    let db = (!app::already_running(DEFAULT_PORT))
        .then(hashheater_core::storage::default_db_path)
        .flatten()
        .map(|p| if sim { p.with_file_name("hashheater-sim.db") } else { p })
        .and_then(|p| hashheater_core::storage::Store::open(&p).ok());
    let (engine, latest) = Engine::new(hub, sim, settings.clone(), db);
    let observation = engine.observation();
    let activity = engine.activity();
    let workload = engine.workload();
    let engine = Arc::new(Mutex::new(Some(engine.spawn())));
    let closing = engine.clone();
    crate::when_asked_to_stop(move || {
        stop(&closing);
        let _ = ratatui::try_restore();
    })?;
    let mut app = App {
        latest,
        settings,
        snap: None,
        history: VecDeque::with_capacity(HISTORY_LEN),
        fire: Fire::new(),
        tab: 0,
        status: reset_notice(reset).map(|notice| (Err(notice), Instant::now())),
        sim,
        observation,
        activity,
        workload,
        input: None,
        selected: None,
        shared: app::in_fleet(),
    };
    let mut terminal = ratatui::init();
    let result = app.run(&mut terminal);
    // First what heats: with the terminal gone, restoring it can fail.
    stop(&engine);
    let _ = ratatui::try_restore();

    result
}

/// Whoever comes first stops the engine; the other one waits until that is done.
fn stop(engine: &Mutex<Option<EngineThread>>) {
    let mut running = engine.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(engine) = running.take() {
        engine.stop();
    }
}

fn reset_notice(reset: &[&str]) -> Option<String> {
    let parts = reset.join(", ");

    (!reset.is_empty()).then(|| format!("Settings file: {parts} made no sense, back at defaults (old file kept)"))
}

struct App {
    latest: LatestSnapshot,
    settings: Settings,
    snap: Option<Arc<Snapshot>>,
    history: VecDeque<u64>,
    fire: Fire,
    tab: usize,
    /// The last thing said: what was done, or why not.
    status: Option<(Result<String, String>, Instant)>,
    sim: bool,
    observation: RoomObservation,
    activity: ActivityHandle,
    workload: SharedWorkload,
    /// Typing "it's X °C now" when `Some`.
    input: Option<String>,
    /// Selected row on the Settings tab.
    selected: Option<usize>,
    /// The room is shared with a fleet.
    shared: bool,
}

impl App {
    fn run(&mut self, terminal: &mut DefaultTerminal) -> anyhow::Result<()> {
        loop {
            if self.latest.has_changed().unwrap_or(false) {
                if let Some(s) = self.latest.borrow_and_update().clone() {
                    if self.history.len() == HISTORY_LEN {
                        self.history.pop_front();
                    }
                    self.history.push_back(s.heat.heat_w.value.max(0.0).round() as u64);
                    self.fire.intensity = (s.heat.heat_w.value / 450.0).clamp(0.12, 1.0);
                    self.snap = Some(s);
                }
            }
            terminal.draw(|f| self.draw(f))?;

            if event::poll(FRAME)? {
                if let Event::Key(k) = event::read()? {
                    if k.kind != KeyEventKind::Press {
                        continue;
                    }
                    let ctrl_c = k.code == KeyCode::Char('c') && k.modifiers.contains(event::KeyModifiers::CONTROL);
                    if ctrl_c {
                        return Ok(());
                    }
                    if self.input.is_some() {
                        self.input_key(k.code);
                        continue;
                    }
                    let on_settings = self.tab == SETTINGS_TAB;
                    // On Settings, focus starts on the tab bar (same keys as everywhere);
                    // ↓ moves into the list, ↑ from the first row moves back out.
                    let editing = on_settings && self.selected.is_some();
                    let n = TABS.len();
                    let field = self.selected.filter(|_| on_settings).map(|i| settings::fields(self.shared)[i]);
                    let why = change_by(k.code, on_settings, field)
                        .and_then(|c| refused(c, app::already_running(DEFAULT_PORT), self.shared));
                    if let Some(why) = why {
                        self.say(Err(why));
                        continue;
                    }
                    match k.code {
                        KeyCode::Char('q') | KeyCode::Esc if editing => self.selected = None,
                        KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                        KeyCode::Tab => self.set_tab((self.tab + 1) % n),
                        KeyCode::BackTab => self.set_tab((self.tab + n - 1) % n),
                        KeyCode::Char(c @ '1'..='4') => self.set_tab(c as usize - '1' as usize),
                        KeyCode::Char('t') => self.input = Some(String::new()),
                        KeyCode::Char('a') => {
                            let a = self.activity.update(|a| a.airing = !a.airing);
                            let msg = if a.airing { "Airing — window open" } else { "Airing stopped" };
                            self.say(Ok(msg.into()));
                        }
                        KeyCode::Char('w') => self.toggle_heat(),
                        KeyCode::Char('[') => self.nudge_intensity(-10.0),
                        KeyCode::Char(']') => self.nudge_intensity(10.0),
                        KeyCode::Char('h') => {
                            let a = self.activity.update(|a| a.space_heater = !a.space_heater);
                            let msg = if a.space_heater { "Space heater on" } else { "Space heater off" };
                            self.say(Ok(msg.into()));
                        }
                        KeyCode::Char('p') => {
                            let a = self.activity.update(|a| a.people = (a.people + 1) % 4);
                            self.say(Ok(format!("People in the room: {}", a.people)));
                        }
                        KeyCode::Char('c') => {
                            let a = self.activity.update(|a| a.cat = !a.cat);
                            let msg = if a.cat { "🐈 Cat counted in the model" } else { "Cat no longer counted" };
                            self.say(Ok(msg.into()));
                        }
                        KeyCode::Up if editing => self.selected = self.selected.and_then(|i| i.checked_sub(1)),
                        KeyCode::Down if on_settings => {
                            self.selected =
                                Some(self.selected.map_or(0, |i| (i + 1).min(settings::fields(self.shared).len() - 1)))
                        }
                        KeyCode::Left if editing => self.change_setting(-1),
                        KeyCode::Right if editing => self.change_setting(1),
                        KeyCode::Right => self.set_tab((self.tab + 1) % n),
                        KeyCode::Left => self.set_tab((self.tab + n - 1) % n),
                        KeyCode::Up | KeyCode::Char('+') => self.nudge_target(1),
                        KeyCode::Down | KeyCode::Char('-') => self.nudge_target(-1),
                        _ => {}
                    }
                }
            }
        }
    }

    fn input_key(&mut self, code: KeyCode) {
        let Some(buf) = self.input.as_mut() else { return };
        match code {
            KeyCode::Esc => self.input = None,
            KeyCode::Backspace => {
                buf.pop();
            }
            KeyCode::Char(c) if (c.is_ascii_digit() || matches!(c, '.' | ',' | '-')) && buf.len() < 6 => buf.push(c),
            KeyCode::Enter => {
                let text = buf.replace(',', ".");
                self.input = None;
                let set = text.parse::<f64>().map_err(|_| format!("\"{text}\" is not a temperature")).and_then(|t| {
                    self.observation.set(t)?;

                    Ok(format!("Room set to {t:.1} °C — thanks, the model will learn from it"))
                });
                self.say(set);
            }
            _ => {}
        }
    }

    fn say(&mut self, what: Result<String, String>) {
        self.status = Some((what, Instant::now()));
    }

    /// What to say about a change of settings: what it is now, or why not.
    fn changed(&mut self, change: Result<String, ChangeError>) {
        let saved = if self.settings.path().is_some() { " — saved" } else { "" };
        self.say(change.map(|now| format!("{now}{saved}")).map_err(|e| e.to_string()));
    }

    fn change_setting(&mut self, dir: i8) {
        let Some(i) = self.selected else { return };
        self.step_setting(settings::fields(self.shared)[i], dir);
    }

    fn nudge_target(&mut self, dir: i8) {
        self.step_setting(settings::Field::Target, dir);
    }

    fn step_setting(&mut self, field: settings::Field, dir: i8) {
        let change = self.settings.change(|c| {
            field.adjust(c, dir)?;

            Ok(format!("{} {}", field.label(), field.value(c)))
        });
        self.changed(change);
    }

    fn set_tab(&mut self, tab: usize) {
        self.tab = tab;
        self.selected = None;
    }

    fn workload_set(&mut self, mode: Option<Mode>, intensity: Option<f64>) {
        let set = set_workload(&self.workload, &self.settings, mode, intensity);
        self.say(set.map(|st| match st.mode {
            Mode::Heat => format!("Heat load on at {:.0} % — starts after a guard check", st.intensity_pct),
            _ => format!("Heat load off (intensity {:.0} %)", st.intensity_pct),
        }));
    }

    /// `w`: built-in heat load on/off.
    fn toggle_heat(&mut self) {
        let on = self.workload.lock().map(|w| w.mode() == Mode::Heat).unwrap_or(false);
        let mode = if on { Mode::Off } else { Mode::Heat };
        self.workload_set(Some(mode), None);
    }

    /// `[` / `]`: heat load intensity ±10 % (remembered in the config).
    fn nudge_intensity(&mut self, delta: f64) {
        let now = self.workload.lock().map(|w| w.status().intensity_pct).unwrap_or(0.0);
        let p = ((now + delta) / 10.0).round() * 10.0;
        let p = p.clamp(0.0, 100.0);
        self.workload_set(None, Some(p));
    }

    fn draw(&mut self, f: &mut Frame) {
        let [header, body, footer] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0), Constraint::Length(1)]).areas(f.area());
        self.draw_header(f, header);
        self.draw_footer(f, footer);
        let Some(snap) = self.snap.clone() else {
            f.render_widget(Paragraph::new("  Reading sensors…").fg(MUTED), body);
            return;
        };
        match self.tab {
            0 => self.draw_heater(f, body, &snap),
            1 => draw_devices(f, body, &snap),
            2 => draw_sensors(f, body, &snap),
            _ => self.draw_settings(f, body),
        }
    }

    fn draw_header(&self, f: &mut Frame, area: Rect) {
        let [brand, tabs, badge] =
            Layout::horizontal([Constraint::Length(16), Constraint::Min(0), Constraint::Length(34)]).areas(area);
        f.render_widget(Line::from(vec![" 🔥 ".into(), "HashHeater".bold()]), brand);
        f.render_widget(
            Tabs::new(TABS)
                .select(self.tab)
                .style(Style::new().fg(MUTED))
                .highlight_style(Style::new().fg(EMBER_2).add_modifier(Modifier::BOLD))
                .divider(" "),
            tabs,
        );
        let mut right = Vec::new();
        if self.sim {
            right.push("simulated".fg(WARN));
            right.push(" · ".fg(LINE));
        }
        right.push(hashheater_core::VERSION.fg(LINE));
        right.push(" ".into());
        f.render_widget(Line::from(right).right_aligned(), badge);
    }

    fn draw_footer(&self, f: &mut Frame, area: Rect) {
        let key = |k: &'static str| k.fg(EMBER_2);
        let txt = |t: &'static str| t.fg(MUTED);
        let line = if let Some(buf) = &self.input {
            Line::from(vec![
                " 🌡  Room temperature right now: ".into(),
                format!("{buf}▏").bold(),
                " °C   ".into(),
                key("Enter"),
                txt(" save  "),
                key("Esc"),
                txt(" cancel"),
            ])
        } else {
            match &self.status {
                Some((said, at)) if at.elapsed() < Duration::from_secs(3) => match said {
                    Ok(done) => Line::from(format!(" {done}")).fg(OK),
                    Err(why) => Line::from(format!(" {why}")).fg(WARN),
                },
                _ if self.tab == SETTINGS_TAB && self.selected.is_some() => Line::from(vec![
                    key(" ↑/↓"),
                    txt(" pick  "),
                    key("←/→"),
                    txt(" change  "),
                    key("Esc"),
                    txt(" back to tabs"),
                ]),
                _ if self.tab == SETTINGS_TAB => Line::from(vec![
                    key(" q"),
                    txt(" quit  "),
                    key("←/→"),
                    txt(" tabs  "),
                    key("↓"),
                    txt(" edit settings"),
                ]),
                _ => Line::from(vec![
                    key(" q"),
                    txt(" quit  "),
                    key("←/→"),
                    txt(" tabs  "),
                    key("↑/↓"),
                    txt(" target  "),
                    key("t"),
                    txt(" it's X °C now  "),
                    key("a"),
                    txt(" airing  "),
                    key("h"),
                    txt(" heater  "),
                    key("p"),
                    txt(" people  "),
                    key("w"),
                    txt(" heat load  "),
                    key("[ ]"),
                    txt(" intensity"),
                ]),
            }
        };
        f.render_widget(line, area);
    }

    fn draw_settings(&self, f: &mut Frame, area: Rect) {
        let cfg = self.settings.get();
        let [list, help] = Layout::horizontal([Constraint::Percentage(55), Constraint::Percentage(45)]).areas(area);
        let mut rows = Vec::new();
        let mut group = "";
        for (i, field) in settings::fields(self.shared).into_iter().enumerate() {
            if field.group() != group {
                group = field.group();
                if !rows.is_empty() {
                    rows.push(Row::new([""; 2]));
                }
                rows.push(Row::new([Cell::from(group).fg(EMBER).bold(), Cell::from("")]));
            }
            let selected = Some(i) == self.selected;
            let value = if selected { format!("◀ {} ▶", field.value(&cfg)) } else { field.value(&cfg) };
            let style = if selected { Style::new().fg(EMBER_2).bold() } else { Style::new() };
            rows.push(Row::new([Cell::from(format!("  {}", field.label())), Cell::from(value)]).style(style));
        }
        let block = |t: &str| {
            Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(Style::new().fg(LINE))
                .title(format!(" {t} "))
                .padding(Padding::horizontal(1))
        };
        f.render_widget(Table::new(rows, [Constraint::Length(24), Constraint::Min(10)]).block(block("Settings")), list);

        let Some(sel) = self.selected else {
            let mut text = vec![
                Line::from("Settings").bold(),
                Line::from(""),
                Line::from("Press ↓ to start editing. ↑/↓ pick a setting, ←/→ change it, Esc goes back to the tabs.")
                    .fg(MUTED),
                Line::from(""),
                Line::from("Every change is checked and saved straight away.").fg(MUTED),
            ];
            if self.shared {
                text.push(Line::from(""));
                text.push(Line::from(
                    "The room is shared with your fleet: change it in the app, so every machine hears about it.",
                ));
            }
            f.render_widget(Paragraph::new(text).wrap(Wrap { trim: true }).block(block("About")), help);
            return;
        };
        let field = settings::fields(self.shared)[sel];
        let mut text = vec![Line::from(field.label()).bold(), Line::from(""), Line::from(field.help()).fg(MUTED)];
        if let Some(p) = self.settings.path() {
            text.push(Line::from(""));
            text.push(Line::from(format!("Saved to {}", p.display())).fg(LINE));
        }
        f.render_widget(Paragraph::new(text).wrap(Wrap { trim: true }).block(block("About")), help);
    }

    fn draw_heater(&mut self, f: &mut Frame, area: Rect, s: &Snapshot) {
        let fire_w = if area.width >= 90 {
            30
        } else if area.width >= 60 {
            18
        } else {
            0
        };
        let [fire_area, main] = Layout::horizontal([Constraint::Length(fire_w), Constraint::Min(0)]).areas(area);
        if fire_w > 0 {
            let inner = Rect { y: fire_area.y + 1, height: fire_area.height.saturating_sub(2), ..fire_area };
            self.fire.step(inner);
            f.render_widget(&self.fire, inner);
        }

        let [big, cards, chart, fun] =
            Layout::vertical([Constraint::Length(8), Constraint::Length(7), Constraint::Min(5), Constraint::Length(3)])
                .areas(main);

        // Big number
        let watts = s.heat.heat_w.value.round().max(0.0) as i64;
        let estimated = s.heat.heat_w.quality == hashheater_core::sensors::Quality::Estimated;
        let mut lines: Vec<Line> = vec![Line::from(vec![
            " Heating your room with".fg(MUTED),
            if estimated { " (estimate)".fg(LINE) } else { "".into() },
        ])];
        for row in bigtext::render(&format!("{watts} W")) {
            lines.push(Line::from(format!(" {row}")).fg(EMBER));
        }
        let HeatSummary { components_w, rest_w, psu_loss_w, .. } = &s.heat;
        let drawn = match rest_w.quality {
            Quality::Measured => format!("whole computer {:.0} W", components_w.value),
            Quality::Estimated => format!("components {:.0} W · rest ~{:.0} W", components_w.value, rest_w.value),
        };
        lines.push(Line::from(format!(" {drawn} · PSU loss ~{:.0} W", psu_loss_w.value)).fg(MUTED));
        lines.push(workload_line(s));
        f.render_widget(Paragraph::new(lines), big);

        // Cards
        let [exhaust, room] = Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)]).areas(cards);
        let card = |title: &str| {
            Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(Style::new().fg(LINE))
                .title(format!(" {title} "))
                .title_style(Style::new().fg(MUTED))
                .padding(Padding::horizontal(1))
        };

        let exhaust_lines = match s.heat.exhaust_delta_k {
            Some(dk) => vec![
                Line::from(format!("{:.1} °C", s.room.current_c + dk)).bold(),
                Line::from(format!("+{dk:.1} °C above room")).fg(MUTED),
                Line::from(format!("~{:.0} CFM airflow", s.heat.airflow_cfm)).fg(MUTED),
            ],
            None => vec![Line::from("airflow unknown").fg(MUTED)],
        };
        f.render_widget(Paragraph::new(exhaust_lines).block(card("💨 Exhaust air")), exhaust);

        let block = card("🏠 Room");
        let inner = block.inner(room);
        f.render_widget(block, room);
        let [now_line, gauge, eta, dims] = Layout::vertical([Constraint::Length(1); 4]).areas(inner);
        f.render_widget(
            Line::from(vec![
                format!("{:.1}{} °C", s.room.current_c, s.room.doubt_c.map_or(String::new(), |d| format!(" ± {d:.1}")))
                    .bold(),
                format!("  →  {:.1} °C", s.room.target_c).fg(MUTED),
            ]),
            now_line,
        );
        let base = s.room.base_c;
        let span = s.room.target_c - base;
        let ratio = if span <= 0.0 { 1.0 } else { ((s.room.current_c - base) / span).clamp(0.0, 1.0) };
        f.render_widget(Gauge::default().ratio(ratio).label("").gauge_style(Style::new().fg(EMBER).bg(LINE)), gauge);
        let eta_line = match s.forecast.time_to_target_s {
            None => Line::from(vec![
                "can't reach target".fg(WARN),
                format!(" · max {:.1} °C 🧣", s.forecast.equilibrium_c).fg(MUTED),
            ]),
            Some(t) if t <= 0.0 => Line::from("target reached 🎉").fg(OK),
            Some(t) => Line::from(vec![
                "target in ".fg(MUTED),
                fmt_duration(t).bold(),
                format!(" · max {:.1} °C", s.forecast.equilibrium_c).fg(MUTED),
            ]),
        };
        f.render_widget(eta_line, eta);
        let mut dims_line = vec![format!(
            "{} × {} × {} m · τ {:.1} h",
            s.room.width_m, s.room.length_m, s.room.height_m, s.forecast.time_constant_h
        )
        .fg(MUTED)];
        if s.room.activity.airing {
            dims_line.push("  🪟 airing".fg(COLD));
        }
        let watts = |src: &str| s.room.heat_sources.iter().find(|h| h.source == src).map_or(0.0, |h| h.watts);
        if s.room.activity.people > 0 {
            dims_line.push(format!("  🧑 {} +{:.0} W", s.room.activity.people, watts("people")).fg(MUTED));
        }
        if s.room.activity.cat {
            dims_line.push(format!("  🐈 cat +{:.0} W", watts("cat")).fg(EMBER_2));
        }
        if s.room.activity.space_heater {
            dims_line.push(format!("  🔥 heater +{:.0} W", watts("space_heater")).fg(EMBER_2));
        }
        if watts("fleet") >= 1.0 {
            dims_line.push(format!("  🖥 others +{:.0} W", watts("fleet")).fg(MUTED));
        }
        f.render_widget(Line::from(dims_line), dims);

        // Chart
        let data: Vec<u64> = self.history.iter().copied().collect();
        let max = data.iter().copied().max().unwrap_or(0);
        f.render_widget(
            Sparkline::default()
                .block(card(&format!("Heat, last {} min · peak {max} W", HISTORY_LEN / 60)))
                .data(&data)
                .max(max.max(100))
                .style(Style::new().fg(EMBER_2)),
            chart,
        );

        // Fun
        let h = s.heat.heat_w.value.max(1.0);
        let people = match h / 100.0 {
            n if n >= 1.5 => format!("{n:.0} people"),
            n if n > 1.0 / 1.5 => "a person".into(),
            n => format!("1/{:.0} of a person", 1.0 / n),
        };
        let tea = match 0.25 * 4186.0 * 80.0 / h / 60.0 {
            min if min < 120.0 => format!("tea every {min:.0} min"),
            min => format!("tea every {:.0} h", min / 60.0),
        };
        f.render_widget(
            Paragraph::new(Line::from(vec![
                " ✨ That's like ".fg(MUTED),
                format!("{:.2} space heaters", h / 2000.0).into(),
                " · ".fg(MUTED),
                people.into(),
                " · ".fg(MUTED),
                tea.into(),
            ]))
            .wrap(Wrap { trim: true }),
            fun,
        );
    }
}

/// "⚙ heat load running 30 % · +42 W" and friends.
fn workload_line(s: &Snapshot) -> Line<'static> {
    let w = &s.workload;
    let name = match w.mode {
        Mode::Off | Mode::Heat => "heat load",
        Mode::Science => "folding",
        Mode::Mining => "mining",
    };
    let mut spans = vec![format!(" ⚙ {name} ").fg(MUTED)];
    match w.state {
        RunState::Off => {
            spans.push("off".fg(MUTED));
            match &w.blocked {
                Some(b) => spans.push(format!(" · {}", b.message).fg(WARN)),
                None => spans.push(format!(" · press w to start at {:.0} %", w.intensity_pct).fg(LINE)),
            }
        }
        RunState::Running => {
            spans.push(format!("running {:.0} %", w.effective_pct).fg(EMBER_2).bold());
            if (w.effective_pct - w.intensity_pct).abs() >= 1.0 {
                spans.push(format!(" → {:.0} %", w.intensity_pct).fg(MUTED));
            }
            if let Some(a) = w.added_w {
                spans.push(format!(" · +{:.0} W", a.value).fg(EMBER));
            } else if let Some(h) = w.hint_max_w {
                spans.push(format!(" · ≈ +{:.0} W", h * w.intensity_pct / 100.0).fg(MUTED));
            }
        }
        RunState::Paused => {
            spans.push("paused".fg(WARN).bold());
            spans.push(format!(" · {}", w.guard.describe()).fg(WARN));
        }
        RunState::Waiting => spans.push("waiting".fg(WARN).bold()),
        RunState::Failed => {
            spans.push("failed".fg(HOT).bold());
            if let Some(st) = &w.stopped {
                spans.push(format!(" · {}", st.reason).fg(HOT));
            }
        }
    }
    if matches!(w.guard, GuardState::Tripped { .. }) && w.state == RunState::Off {
        spans.push(format!(" · guard: {}", w.guard.describe()).fg(WARN));
    }
    Line::from(spans)
}

/// Red from where the guard stops the part, yellow while a stopped one would
/// still have to cool.
fn temp_color(d: &DeviceSample, limits: &GuardLimits) -> Color {
    match (d.temp_c, limits.stop_c(d.kind)) {
        (Some(t), Some(stop)) if t.value >= stop => HOT,
        (Some(t), Some(stop)) if t.value > stop - limits.rearm_drop_c => WARN,
        _ => Color::Reset,
    }
}

fn draw_devices(f: &mut Frame, area: Rect, s: &Snapshot) {
    let rows = s.devices.iter().map(|d: &DeviceSample| {
        let kind = match d.kind {
            // A Hue thermometer: the room's, not this computer's board.
            _ if hashheater_core::smart::hue::is_hue_device(&d.id) => "ROOM",
            DeviceKind::Gpu => "GPU",
            DeviceKind::Cpu => "CPU",
            DeviceKind::Board => "BOARD",
            DeviceKind::Storage => "DISK",
            DeviceKind::Computer => "TOTAL",
        };
        Row::new(vec![
            Cell::from(kind).fg(EMBER),
            Cell::from(d.name.clone()),
            Cell::from(fmt(d.power_w, "W")),
            Cell::from(d.temp_c.map_or("—".into(), |t| format!("{:.0} °C", t.value)))
                .fg(temp_color(d, &s.workload.limits)),
            Cell::from(d.load_pct.map_or("—".into(), |l| format!("{l:.0} %"))),
            Cell::from(d.fan_pct.map_or("—".into(), |l| format!("{l:.0} %"))),
            Cell::from(d.power_limit_w.map_or("—".into(), |l| format!("{l:.0} W"))),
        ])
    });
    let table = Table::new(
        rows,
        [
            Constraint::Length(6),
            Constraint::Min(20),
            Constraint::Length(16),
            Constraint::Length(8),
            Constraint::Length(7),
            Constraint::Length(6),
            Constraint::Length(8),
        ],
    )
    .header(Row::new(["", "Device", "Power", "Temp", "Load", "Fan", "Limit"]).fg(MUTED))
    .block(Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(LINE)).title(" Devices "));
    f.render_widget(table, area);
}

fn draw_sensors(f: &mut Frame, area: Rect, s: &Snapshot) {
    let mut lines = Vec::new();
    for p in &s.providers {
        match &p.availability {
            Availability::Available => lines.push(Line::from(vec![" ● ".fg(OK), p.label.into()])),
            Availability::Unavailable { reason, hint } => {
                lines.push(Line::from(vec![" ○ ".fg(MUTED), p.label.fg(MUTED), format!(" — {reason}").fg(MUTED)]));
                if let Some(h) = hint {
                    lines.push(Line::from(vec![Span::raw("     ↳ "), Span::raw(h.clone()).fg(COLD)]));
                }
            }
        }
    }
    lines.push(Line::from(""));
    lines.push(
        Line::from(" Values marked ~ or (est.) are estimates. Missing sensors are retried every 30 s.").fg(MUTED),
    );
    f.render_widget(
        Paragraph::new(lines).block(
            Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(LINE)).title(" Sensors "),
        ),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use hashheater_core::config::Config;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn app() -> App {
        let mut hub = SensorHub::simulated();
        hub.poll();
        let devices = hub.poll();
        let snap =
            Snapshot::build(0.0, true, devices, hub.statuses(), &Config::default(), 20.5, Default::default(), &[], 0.0);
        let (_tx, latest) = tokio::sync::watch::channel(None);
        App {
            latest,
            settings: Settings::default(),
            snap: Some(Arc::new(snap)),
            history: (0..120).map(|i| 100 + i * 2).collect(),
            fire: Fire::new(),
            tab: 0,
            status: None,
            sim: true,
            observation: RoomObservation::default(),
            activity: ActivityHandle::default(),
            workload: hashheater_core::workload::WorkloadManager::new(
                Box::new(hashheater_core::workload::SimHeatLoad::new(Default::default())),
                &Default::default(),
            )
            .shared(),
            input: None,
            selected: None,
            shared: false,
        }
    }

    fn render(app: &mut App, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>().trim_end().to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn renders_all_tabs_at_common_sizes() {
        for (w, h) in [(120, 34), (80, 24), (50, 20)] {
            for tab in 0..TABS.len() {
                let mut a = app();
                a.tab = tab;
                let out = render(&mut a, w, h);
                assert!(out.contains("HashHeater"), "{w}x{h} tab {tab}");
            }
        }
        // A machine without CPU temperature says why heating is off.
        let mut blocked = app();
        if let Some(s) = blocked.snap.as_mut() {
            Arc::make_mut(s).workload.blocked = Some(hashheater_core::workload::Blocked {
                code: "no_cpu_temp",
                message: "CPU temperature not available".into(),
            });
        }
        assert!(render(&mut blocked, 200, 34).contains("CPU temperature not available"));
        let mut shown = app();
        shown.tab = std::env::var("SHOW_TUI_TAB").ok().and_then(|t| t.parse().ok()).unwrap_or(0);
        let out = render(&mut shown, 120, 34);
        assert!(shown.tab != 0 || (out.contains("Exhaust air") && out.contains("Room")));
        if std::env::var("SHOW_TUI").is_ok() {
            println!("{out}");
        }
    }

    /// The Heater tab of a snapshot changed by `change`.
    fn heater_with(change: impl FnOnce(&mut Snapshot)) -> String {
        let mut a = app();
        change(Arc::make_mut(a.snap.as_mut().unwrap()));
        render(&mut a, 120, 34)
    }

    /// The colour of a part's temperature on the Devices tab.
    fn colour_at(kind: DeviceKind, temp_c: f64, change: impl FnOnce(&mut Snapshot)) -> Color {
        let mut a = app();
        a.tab = 1;
        let s = Arc::make_mut(a.snap.as_mut().unwrap());
        s.devices.truncate(1);
        s.devices[0].kind = kind;
        s.devices[0].temp_c = Some(hashheater_core::sensors::Reading::measured(temp_c));
        change(s);
        let mut t = Terminal::new(TestBackend::new(120, 34)).unwrap();
        t.draw(|f| a.draw(f)).unwrap();
        let cells = &t.backend().buffer().content;

        cells[cells.iter().position(|c| c.symbol() == "°").unwrap() - 2].fg
    }

    #[test]
    fn hot_is_what_the_guard_stops_at() {
        for (kind, stop) in [(DeviceKind::Gpu, 83.0), (DeviceKind::Cpu, 90.0), (DeviceKind::Storage, 70.0)] {
            let at = |temp_c| colour_at(kind, temp_c, |_| ());
            assert_eq!([at(stop), at(stop - 1.0), at(stop - 10.0)], [HOT, WARN, Color::Reset], "{kind:?}");
        }
        assert_eq!(colour_at(DeviceKind::Gpu, 60.0, |s| s.workload.limits.gpu_stop_c = 60.0), HOT);
        assert_eq!(colour_at(DeviceKind::Board, 95.0, |_| ()), Color::Reset, "not guarded");
    }

    #[test]
    fn a_hue_thermometer_shows_as_the_room_not_the_board() {
        let mut a = app();
        a.tab = 1;
        let s = Arc::make_mut(a.snap.as_mut().unwrap());
        s.devices.truncate(1);
        s.devices[0] = DeviceSample::new("hue:temp-made-up-1", DeviceKind::Board, "Hue sensor");
        s.devices[0].temp_c = Some(hashheater_core::sensors::Reading::measured(19.5));

        let screen = render(&mut a, 120, 34);

        assert!(screen.contains("ROOM") && screen.contains("Hue sensor"), "{screen}");
        assert!(!screen.contains("BOARD"), "{screen}");
    }

    #[test]
    fn the_core_says_how_far_the_target_goes() {
        let mut a = app();
        a.settings.set(|c| c.room.target_c = 39.5).unwrap();

        a.nudge_target(1);
        assert_eq!(a.settings.read(|c| c.room.target_c), 40.0);
        a.nudge_target(1);

        assert_eq!(a.settings.read(|c| c.room.target_c), 40.0);
        assert_eq!(a.status.unwrap().0, Err("target temperature must be between 0 and 40".into()));
    }

    #[test]
    fn a_refusal_does_not_look_like_a_success() {
        let mut a = app();
        let mut said_in = |dir| {
            a.nudge_target(dir);
            let mut t = Terminal::new(TestBackend::new(120, 34)).unwrap();
            t.draw(|f| a.draw(f)).unwrap();
            t.backend().buffer()[(1, 33)].fg
        };
        assert_eq!(said_in(-1), OK);

        assert_eq!((0..100).map(|_| said_in(1)).last(), Some(WARN), "past the highest target");
    }

    #[test]
    fn a_currency_not_on_the_list_is_kept() {
        let mut a = app();
        a.settings.set(|c| c.electricity.currency = "NOK".into()).unwrap();
        a.selected = settings::FIELDS.iter().position(|f| *f == settings::Field::Currency);

        a.change_setting(1);

        assert_eq!(a.settings.read(|c| c.electricity.currency.clone()), "NOK");
        assert_eq!(a.status.unwrap().0, Err("NOK isn't on the list here, change it in the app".into()));
    }

    #[test]
    fn a_few_watts_are_not_a_whole_person() {
        let at = |w: f64| heater_with(|s| s.heat.heat_w.value = w);
        assert!(at(4.0).contains("1/25 of a person · tea every 6 h"), "{}", at(4.0));
        assert!(at(100.0).contains("a person · tea every 14 min"));
        assert!(at(420.0).contains("4 people · tea every 3 min"));
    }

    #[test]
    fn the_running_work_has_its_own_name() {
        let named = |mode| {
            heater_with(|s| {
                s.workload.mode = mode;
                s.workload.state = RunState::Running;
            })
        };
        assert!(named(Mode::Heat).contains("heat load running"));
        assert!(named(Mode::Science).contains("folding running"));
        assert!(named(Mode::Mining).contains("mining running"));
    }

    #[test]
    fn the_room_gauge_starts_where_the_model_does() {
        // Half way from 10 to 20 °C; the settings' own base is not asked.
        let out = heater_with(|s| (s.room.base_c, s.room.current_c, s.room.target_c) = (10.0, 15.0, 20.0));
        let filled = |line: &str| line.matches('█').count();
        let gauge = out.lines().skip_while(|l| !l.contains("Room ─")).nth(2).unwrap();
        assert!((20..=30).contains(&filled(gauge)), "{gauge}");
    }

    #[test]
    fn room_changes_are_refused_in_a_fleet_and_everything_next_to_the_app() {
        for (change, app, shared, refuses) in [
            (Change::Room, false, false, false),
            (Change::Room, false, true, true),
            (Change::Machine, false, true, false),
            (Change::Room, true, false, true),
            (Change::Machine, true, false, true),
        ] {
            assert_eq!(refused(change, app, shared).is_some(), refuses, "{change:?} {app} {shared}");
        }
    }

    #[test]
    fn keys_and_what_they_change() {
        use settings::Field;
        for c in ['t', 'a', 'h', 'p', 'c', '+', '-'] {
            assert_eq!(change_by(KeyCode::Char(c), false, None), Some(Change::Room), "{c}");
        }
        assert_eq!(change_by(KeyCode::Char('w'), false, None), Some(Change::Machine));
        assert_eq!(change_by(KeyCode::Up, false, None), Some(Change::Room), "target");
        assert_eq!(change_by(KeyCode::Down, true, None), None, "into the list");
        assert_eq!(change_by(KeyCode::Up, true, Some(Field::Price)), None, "moves in the list");
        assert_eq!(change_by(KeyCode::Right, true, Some(Field::Price)), Some(Change::Machine));
        assert_eq!(change_by(KeyCode::Right, true, Some(Field::Target)), Some(Change::Room));
        assert_eq!(change_by(KeyCode::Right, true, None), None, "next tab");
        assert_eq!(change_by(KeyCode::Char('q'), true, None), None);
    }
}
