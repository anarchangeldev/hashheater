//! Terminal UI. Runs its own engine, so no server is needed.

mod bigtext;
mod fire;

use crate::{fmt, fmt_duration};
use fire::Fire;
use hashheater_core::config::Config;
use hashheater_core::sensors::{Availability, DeviceKind, DeviceSample, SensorHub};
use hashheater_core::snapshot::Snapshot;
use hashheater_server::engine::{Engine, LatestSnapshot};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Cell, Gauge, Padding, Paragraph, Row, Sparkline, Table, Tabs, Wrap};
use ratatui::{DefaultTerminal, Frame};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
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
const TABS: [&str; 3] = ["Heater", "Devices", "Sensors"];

pub fn run(hub: SensorHub, sim: bool, config: Arc<RwLock<Config>>, config_path: Option<PathBuf>) -> anyhow::Result<()> {
    // Record history too (and resume the room estimate); same DB as the server.
    let db = hashheater_core::storage::default_db_path()
        .map(|p| if sim { p.with_file_name("hashheater-sim.db") } else { p })
        .and_then(|p| hashheater_core::storage::Store::open(&p).ok());
    let (engine, latest) = Engine::new(hub, sim, config.clone(), db);
    engine.spawn();
    let mut app = App {
        latest,
        config,
        config_path,
        snap: None,
        history: VecDeque::with_capacity(HISTORY_LEN),
        fire: Fire::new(),
        tab: 0,
        status: None,
        sim,
    };
    let mut terminal = ratatui::init();
    let result = app.run(&mut terminal);
    ratatui::restore();
    result
}

struct App {
    latest: LatestSnapshot,
    config: Arc<RwLock<Config>>,
    config_path: Option<PathBuf>,
    snap: Option<Arc<Snapshot>>,
    history: VecDeque<u64>,
    fire: Fire,
    tab: usize,
    status: Option<(String, Instant)>,
    sim: bool,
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
                    match k.code {
                        _ if ctrl_c => return Ok(()),
                        KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                        KeyCode::Tab | KeyCode::Right => self.tab = (self.tab + 1) % TABS.len(),
                        KeyCode::BackTab | KeyCode::Left => self.tab = (self.tab + TABS.len() - 1) % TABS.len(),
                        KeyCode::Char(c @ '1'..='3') => self.tab = c as usize - '1' as usize,
                        KeyCode::Up | KeyCode::Char('+') => self.nudge_target(0.5),
                        KeyCode::Down | KeyCode::Char('-') => self.nudge_target(-0.5),
                        _ => {}
                    }
                }
            }
        }
    }

    fn nudge_target(&mut self, delta: f64) {
        let Ok(mut cfg) = self.config.write() else { return };
        cfg.room.target_c = (cfg.room.target_c + delta).clamp(5.0, 35.0);
        let msg = match &self.config_path {
            Some(p) => match cfg.save(p) {
                Ok(()) => format!("Target {:.1} °C — saved", cfg.room.target_c),
                Err(e) => format!("Target {:.1} °C — not saved: {e}", cfg.room.target_c),
            },
            None => format!("Target {:.1} °C", cfg.room.target_c),
        };
        self.status = Some((msg, Instant::now()));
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
            _ => draw_sensors(f, body, &snap),
        }
    }

    fn draw_header(&self, f: &mut Frame, area: Rect) {
        let [brand, tabs, badge] =
            Layout::horizontal([Constraint::Length(16), Constraint::Min(0), Constraint::Length(12)]).areas(area);
        f.render_widget(Line::from(vec![" 🔥 ".into(), "HashHeater".bold()]), brand);
        f.render_widget(
            Tabs::new(TABS)
                .select(self.tab)
                .style(Style::new().fg(MUTED))
                .highlight_style(Style::new().fg(EMBER_2).add_modifier(Modifier::BOLD))
                .divider(" "),
            tabs,
        );
        if self.sim {
            f.render_widget(Line::from(" simulated ").fg(WARN).right_aligned(), badge);
        }
    }

    fn draw_footer(&self, f: &mut Frame, area: Rect) {
        let line = match &self.status {
            Some((msg, at)) if at.elapsed() < Duration::from_secs(3) => Line::from(format!(" {msg}")).fg(OK),
            _ => Line::from(vec![
                " q".fg(EMBER_2),
                " quit  ".fg(MUTED),
                "←/→".fg(EMBER_2),
                " tabs  ".fg(MUTED),
                "↑/↓".fg(EMBER_2),
                " target temperature".fg(MUTED),
            ]),
        };
        f.render_widget(line, area);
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
        lines.push(
            Line::from(format!(
                " components {:.0} W · rest ~{:.0} W · PSU loss ~{:.0} W",
                s.heat.components_w.value, s.heat.rest_w.value, s.heat.psu_loss_w.value
            ))
            .fg(MUTED),
        );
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
                Line::from("~100 CFM airflow").fg(MUTED),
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
                format!("{:.1} °C", s.room.current_c).bold(),
                format!("  →  {:.1} °C", s.room.target_c).fg(MUTED),
            ]),
            now_line,
        );
        let base = self.config.read().map(|c| c.room.base_c).unwrap_or(20.0);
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
        f.render_widget(
            Line::from(format!(
                "{} × {} × {} m · τ {:.1} h",
                s.room.width_m, s.room.length_m, s.room.height_m, s.forecast.time_constant_h
            ))
            .fg(MUTED),
            dims,
        );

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
        let people = (h / 100.0).round().max(1.0);
        let tea_min = 0.25 * 4186.0 * 80.0 / h / 60.0;
        f.render_widget(
            Paragraph::new(Line::from(vec![
                " ✨ That's like ".fg(MUTED),
                format!("{:.2} space heaters", h / 2000.0).into(),
                " · ".fg(MUTED),
                format!("{people:.0} {}", if people == 1.0 { "person" } else { "people" }).into(),
                " · ".fg(MUTED),
                format!("tea every {tea_min:.0} min").into(),
            ]))
            .wrap(Wrap { trim: true }),
            fun,
        );
    }
}

fn temp_color(c: f64) -> Color {
    if c >= 85.0 {
        HOT
    } else if c >= 75.0 {
        WARN
    } else {
        Color::Reset
    }
}

fn draw_devices(f: &mut Frame, area: Rect, s: &Snapshot) {
    let rows = s.devices.iter().map(|d: &DeviceSample| {
        let kind = match d.kind {
            DeviceKind::Gpu => "GPU",
            DeviceKind::Cpu => "CPU",
        };
        let temp = d.temp_c.map(|t| t.value);
        Row::new(vec![
            Cell::from(kind).fg(EMBER),
            Cell::from(d.name.clone()),
            Cell::from(fmt(d.power_w, "W")),
            Cell::from(temp.map_or("—".into(), |t| format!("{t:.0} °C"))).fg(temp.map_or(Color::Reset, temp_color)),
            Cell::from(d.load_pct.map_or("—".into(), |l| format!("{l:.0} %"))),
            Cell::from(d.fan_pct.map_or("—".into(), |l| format!("{l:.0} %"))),
            Cell::from(d.power_limit_w.map_or("—".into(), |l| format!("{l:.0} W"))),
        ])
    });
    let table = Table::new(
        rows,
        [
            Constraint::Length(5),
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
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn app() -> App {
        let config = Arc::new(RwLock::new(Config::default()));
        let mut hub = SensorHub::simulated();
        hub.poll();
        let devices = hub.poll();
        let snap = Snapshot::build(0.0, true, devices, hub.statuses(), &Config::default(), 20.5);
        let (_tx, latest) = tokio::sync::watch::channel(None);
        App {
            latest,
            config,
            config_path: None,
            snap: Some(Arc::new(snap)),
            history: (0..120).map(|i| 100 + i * 2).collect(),
            fire: Fire::new(),
            tab: 0,
            status: None,
            sim: true,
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
        let out = render(&mut app(), 120, 34);
        assert!(out.contains("Exhaust air") && out.contains("Room"));
        if std::env::var("SHOW_TUI").is_ok() {
            println!("{out}");
        }
    }
}
