//! The classic "doom fire" effect, rendered with half blocks so each terminal
//! cell shows two fire pixels.

use rand::Rng;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::widgets::Widget;

const MAX_HEAT: u8 = 36;

pub struct Fire {
    w: usize,
    h: usize,
    px: Vec<u8>,
    /// 0–1, how strong the fire source is.
    pub intensity: f64,
}

impl Fire {
    pub fn new() -> Self {
        Self { w: 0, h: 0, px: Vec::new(), intensity: 0.3 }
    }

    fn resize(&mut self, w: usize, h: usize) {
        if self.w != w || self.h != h {
            self.w = w;
            self.h = h;
            self.px = vec![0; w * h];
        }
    }

    /// Advance one frame for a widget area of `area` (pixels = 2 rows per cell).
    pub fn step(&mut self, area: Rect) {
        let (w, h) = (area.width as usize, area.height as usize * 2);
        self.resize(w, h);
        if w == 0 || h < 2 {
            return;
        }
        let mut rng = rand::rng();
        // Source row: hotter and denser with more watts; a little flicker.
        let src = (self.intensity.clamp(0.0, 1.0) * MAX_HEAT as f64).round() as u8;
        let bottom = (h - 1) * w;
        for x in 0..w {
            let edge = x < w / 6 || x >= w - w / 6;
            let v = if edge { src / 3 } else { src.saturating_sub(rng.random_range(0..3)) };
            self.px[bottom + x] = v;
        }
        // Spread upwards with random sideways drift and cooling.
        for y in 1..h {
            for x in 0..w {
                let from = y * w + x;
                let heat = self.px[from];
                let r: usize = rng.random_range(0..3);
                let to_x = (x + 1).saturating_sub(r).min(w - 1);
                let to = (y - 1) * w + to_x;
                let cool = (r & 1) as u8 + u8::from(rng.random_bool(0.15));
                self.px[to] = heat.saturating_sub(cool);
            }
        }
    }
}

fn palette(heat: u8) -> Option<Color> {
    if heat == 0 {
        return None;
    }
    const KEYS: [(f64, (f64, f64, f64)); 6] = [
        (0.0, (20.0, 8.0, 6.0)),
        (0.2, (120.0, 20.0, 8.0)),
        (0.45, (220.0, 60.0, 8.0)),
        (0.7, (245.0, 140.0, 20.0)),
        (0.88, (252.0, 210.0, 70.0)),
        (1.0, (255.0, 250.0, 210.0)),
    ];
    let t = heat as f64 / MAX_HEAT as f64;
    let i = KEYS.iter().rposition(|(k, _)| *k <= t).unwrap_or(0).min(KEYS.len() - 2);
    let (k0, c0) = KEYS[i];
    let (k1, c1) = KEYS[i + 1];
    let f = ((t - k0) / (k1 - k0)).clamp(0.0, 1.0);
    let lerp = |a: f64, b: f64| (a + (b - a) * f).round() as u8;
    Some(Color::Rgb(lerp(c0.0, c1.0), lerp(c0.1, c1.1), lerp(c0.2, c1.2)))
}

impl Widget for &Fire {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if self.w != area.width as usize || self.h != area.height as usize * 2 {
            return; // not stepped for this size yet
        }
        for cy in 0..area.height as usize {
            for x in 0..self.w {
                let top = palette(self.px[(cy * 2) * self.w + x]);
                let bottom = palette(self.px[(cy * 2 + 1) * self.w + x]);
                let cell = &mut buf[(area.x + x as u16, area.y + cy as u16)];
                match (top, bottom) {
                    (None, None) => {}
                    (Some(t), None) => {
                        cell.set_symbol("▀").set_fg(t);
                    }
                    (None, Some(b)) => {
                        cell.set_symbol("▄").set_fg(b);
                    }
                    (Some(t), Some(b)) => {
                        cell.set_symbol("▀").set_fg(t).set_bg(b);
                    }
                }
            }
        }
    }
}
