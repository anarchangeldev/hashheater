//! Settings tab: a list of fields, ↑/↓ to pick one, ←/→ to change it.
//! Every change is validated and saved straight away.

use hashheater_core::config::Config;
use hashheater_core::physics::{Construction, Insulation};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Width,
    Length,
    Height,
    Insulation,
    Construction,
    Base,
    Target,
    Price,
    Currency,
    Psu,
    Rest,
    Airflow,
}

pub const FIELDS: [Field; 12] = [
    Field::Width,
    Field::Length,
    Field::Height,
    Field::Insulation,
    Field::Construction,
    Field::Base,
    Field::Target,
    Field::Price,
    Field::Currency,
    Field::Psu,
    Field::Rest,
    Field::Airflow,
];

/// The fields to list: a room shared with the fleet is changed in the app.
pub fn fields(shared: bool) -> Vec<Field> {
    FIELDS.into_iter().filter(|f| !(shared && f.is_room())).collect()
}

const CURRENCIES: [&str; 8] = ["CZK", "EUR", "USD", "GBP", "PLN", "CHF", "SEK", "HUF"];

fn cycle<T: Copy + PartialEq>(items: &[T], current: T, dir: i8) -> T {
    let i = items.iter().position(|x| *x == current).unwrap_or(0) as isize;
    let n = items.len() as isize;
    items[((i + dir as isize).rem_euclid(n)) as usize]
}

fn step(v: &mut f64, by: f64, dir: i8) {
    // Plain add (no snapping to the step grid, so e.g. 8 W ±5 returns to 8),
    // rounded only to hide floating point noise.
    *v = ((*v + by * dir as f64) * 1e6).round() / 1e6;
}

impl Field {
    /// Part of the room's description, which a fleet shares.
    pub fn is_room(self) -> bool {
        matches!(self.group(), "Room" | "Temperatures")
    }

    pub fn group(self) -> &'static str {
        match self {
            Field::Width | Field::Length | Field::Height | Field::Insulation | Field::Construction => "Room",
            Field::Base | Field::Target => "Temperatures",
            Field::Price | Field::Currency => "Electricity",
            Field::Psu | Field::Rest | Field::Airflow => "This PC",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Field::Width => "Width",
            Field::Length => "Length",
            Field::Height => "Height",
            Field::Insulation => "Insulation",
            Field::Construction => "Construction",
            Field::Base => "Room without the PC",
            Field::Target => "Target",
            Field::Price => "Price per kWh",
            Field::Currency => "Currency",
            Field::Psu => "PSU efficiency",
            Field::Rest => "Rest of system",
            Field::Airflow => "Case airflow",
        }
    }

    pub fn help(self) -> &'static str {
        match self {
            Field::Width | Field::Length | Field::Height => {
                "Room size. Sets how much air (and stuff) there is to warm up."
            }
            Field::Insulation => "How fast the room loses heat. A first guess — calibration will learn the real value.",
            Field::Construction => "How much the walls and furniture warm up together with the air. Heavier = slower.",
            Field::Base => {
                "Where the room settles without the PC — a starting guess, not a fixed truth. \
                 Press t any time to tell HashHeater the real temperature right now."
            }
            Field::Target => "The temperature you want. Also changes with ↑/↓ on the Heater tab.",
            Field::Price => "Used for cost and earnings. Spot prices and tariffs are coming.",
            Field::Currency => "Shown everywhere money appears, and used for tax exports later.",
            Field::Psu => "Power supply efficiency. Its losses are heat in your room too.",
            Field::Rest => "Motherboard, RAM, drives, fans, RGB — power not measured by any sensor.",
            Field::Airflow => "Total air the case moves. Sets the exhaust air temperature estimate.",
        }
    }

    pub fn value(self, c: &Config) -> String {
        let g = &c.room.geometry;
        match self {
            Field::Width => format!("{:.1} m", g.width_m),
            Field::Length => format!("{:.1} m", g.length_m),
            Field::Height => format!("{:.1} m", g.height_m),
            Field::Insulation => match c.room.insulation {
                Insulation::Poor => "poor".into(),
                Insulation::Average => "average".into(),
                Insulation::Good => "good".into(),
            },
            Field::Construction => match c.room.construction {
                Construction::Light => "light".into(),
                Construction::Medium => "medium".into(),
                Construction::Heavy => "heavy".into(),
            },
            Field::Base => format!("{:.1} °C", c.room.base_c),
            Field::Target => format!("{:.1} °C", c.room.target_c),
            Field::Price => format!("{:.2}", c.electricity.price_per_kwh),
            Field::Currency => c.electricity.currency.clone(),
            Field::Psu => format!("{:.0} %", c.heat.psu_efficiency * 100.0),
            Field::Rest => format!("{:.0} W", c.heat.rest_of_system_w),
            Field::Airflow => format!("{:.0} CFM", c.heat.case_airflow_cfm),
        }
    }

    /// Change the value one step in `dir` (−1 or +1), or say why not.
    pub fn adjust(self, c: &mut Config, dir: i8) -> Result<(), String> {
        let g = &mut c.room.geometry;
        match self {
            Field::Width => step(&mut g.width_m, 0.1, dir),
            Field::Length => step(&mut g.length_m, 0.1, dir),
            Field::Height => step(&mut g.height_m, 0.1, dir),
            Field::Insulation => {
                c.room.insulation =
                    cycle(&[Insulation::Poor, Insulation::Average, Insulation::Good], c.room.insulation, dir)
            }
            Field::Construction => {
                c.room.construction =
                    cycle(&[Construction::Light, Construction::Medium, Construction::Heavy], c.room.construction, dir)
            }
            Field::Base => step(&mut c.room.base_c, 0.5, dir),
            Field::Target => step(&mut c.room.target_c, 0.5, dir),
            Field::Price => step(&mut c.electricity.price_per_kwh, 0.05, dir),
            Field::Currency => {
                let now = &c.electricity.currency;
                let Some(listed) = CURRENCIES.into_iter().find(|x| x == now) else {
                    return Err(format!("{now} isn't on the list here, change it in the app"));
                };
                c.electricity.currency = cycle(&CURRENCIES, listed, dir).to_string();
            }
            Field::Psu => step(&mut c.heat.psu_efficiency, 0.01, dir),
            Field::Rest => step(&mut c.heat.rest_of_system_w, 5.0, dir),
            Field::Airflow => step(&mut c.heat.case_airflow_cfm, 5.0, dir),
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shared_room_is_not_listed() {
        use Field::*;
        assert_eq!(fields(true), [Price, Currency, Psu, Rest, Airflow]);
        assert_eq!(fields(false), FIELDS);
    }

    #[test]
    fn every_field_round_trips() {
        for f in FIELDS {
            let mut c = Config::default();
            let before = f.value(&c);
            f.adjust(&mut c, 1).unwrap();
            assert_ne!(f.value(&c), before, "{f:?} didn't change");
            f.adjust(&mut c, -1).unwrap();
            assert_eq!(f.value(&c), before, "{f:?} didn't come back");
            c.validate().unwrap();
        }
    }
}
