//! Heat physics: exhaust air temperature and a simple room thermal model.
//!
//! Every watt a computer draws from the wall ends up as heat in the room,
//! so "heating power" == wall power.

/// Density of air at ~20 °C, kg/m³.
pub const AIR_DENSITY: f64 = 1.204;
/// Specific heat capacity of air, J/(kg·K).
pub const AIR_CP: f64 = 1005.0;
/// 1 CFM in m³/s.
pub const CFM_TO_M3S: f64 = 0.000_471_947;

/// Temperature rise of the air passing through the case, in kelvin.
///
/// `ΔT = P / (ρ · cₚ · Q)`, where `Q` is the volumetric airflow.
/// Returns `None` for non-positive airflow.
pub fn exhaust_delta_t(power_w: f64, airflow_m3s: f64) -> Option<f64> {
    if airflow_m3s <= 0.0 {
        return None;
    }
    Some(power_w.max(0.0) / (AIR_DENSITY * AIR_CP * airflow_m3s))
}

/// How well the room keeps heat in. Used for a first guess before calibration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Insulation {
    Poor,
    Average,
    Good,
}

impl Insulation {
    /// Heat loss coefficient per m³ of room volume, W/(m³·K).
    fn loss_per_m3(self) -> f64 {
        match self {
            Insulation::Poor => 1.0,
            Insulation::Average => 0.6,
            Insulation::Good => 0.35,
        }
    }
}

/// How much "stuff" (walls, furniture) warms up together with the air.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Construction {
    /// Drywall, little furniture.
    Light,
    Medium,
    /// Brick/concrete, lots of furniture.
    Heavy,
}

impl Construction {
    /// Effective thermal mass as a multiple of the air's own heat capacity.
    fn mass_multiplier(self) -> f64 {
        match self {
            Construction::Light => 10.0,
            Construction::Medium => 20.0,
            Construction::Heavy => 40.0,
        }
    }
}

/// Room geometry as entered by the user.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RoomGeometry {
    pub width_m: f64,
    pub length_m: f64,
    pub height_m: f64,
}

impl RoomGeometry {
    pub fn floor_m2(&self) -> f64 {
        self.width_m * self.length_m
    }
    pub fn volume_m3(&self) -> f64 {
        self.floor_m2() * self.height_m
    }
    pub fn air_mass_kg(&self) -> f64 {
        self.volume_m3() * AIR_DENSITY
    }
    /// Heat capacity of the air alone, J/K.
    pub fn air_heat_capacity(&self) -> f64 {
        self.air_mass_kg() * AIR_CP
    }
}

/// Lumped single-node room model: `C · dT/dt = P − UA · (T − T_base)`.
///
/// `T_base` is the temperature the room settles at *without* the PC
/// (outdoor temperature in an unheated room, or whatever the house heating
/// holds it at). `C` and `UA` start as estimates and can later be replaced
/// by calibrated values.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RoomModel {
    /// Effective heat capacity, J/K.
    pub heat_capacity_j_per_k: f64,
    /// Heat loss coefficient, W/K.
    pub loss_w_per_k: f64,
}

impl RoomModel {
    /// First-guess model from geometry and presets.
    pub fn estimate(geometry: RoomGeometry, insulation: Insulation, construction: Construction) -> Self {
        Self {
            heat_capacity_j_per_k: geometry.air_heat_capacity() * construction.mass_multiplier(),
            loss_w_per_k: geometry.volume_m3() * insulation.loss_per_m3(),
        }
    }

    /// Time constant τ = C / UA, seconds.
    pub fn time_constant_s(&self) -> f64 {
        self.heat_capacity_j_per_k / self.loss_w_per_k
    }

    /// Temperature the room settles at with a constant heating power.
    pub fn equilibrium_c(&self, base_c: f64, power_w: f64) -> f64 {
        base_c + power_w / self.loss_w_per_k
    }

    /// Room temperature after `t_s` seconds, starting from `start_c`.
    pub fn temperature_after(&self, start_c: f64, base_c: f64, power_w: f64, t_s: f64) -> f64 {
        let eq = self.equilibrium_c(base_c, power_w);
        eq + (start_c - eq) * (-t_s / self.time_constant_s()).exp()
    }

    /// Seconds until the room reaches `target_c`.
    ///
    /// `Some(0.0)` if already there, `None` if the target is at or above
    /// the equilibrium temperature (it would never get there).
    pub fn time_to_reach(&self, start_c: f64, base_c: f64, power_w: f64, target_c: f64) -> Option<f64> {
        if target_c <= start_c {
            return Some(0.0);
        }
        let eq = self.equilibrium_c(base_c, power_w);
        if target_c >= eq {
            return None;
        }
        Some(self.time_constant_s() * ((eq - start_c) / (eq - target_c)).ln())
    }
}

/// Volumetric heat capacity of air × 1/3600: W per (m³/h · K).
pub const AIR_W_PER_M3H_K: f64 = AIR_DENSITY * AIR_CP / 3600.0;

/// What is on the other side of a surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoundaryKind {
    /// Outside air: outer walls, windows, roof.
    Outdoor,
    /// Unheated space: cellar, attic, garage, stairwell.
    Unheated,
    /// Heated rooms or flats next door, above or below.
    Heated,
}

/// Which side of the room's box a surface is on (windows and doors are part
/// of a wall). Lets the UI show what part of the box isn't described yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Face {
    Wall,
    Floor,
    Ceiling,
}

/// One surface of the room, e.g. "window", 2 m², U = 2.8 W/(m²·K).
/// Parts of the room's box that no boundary describes pass no heat (as if
/// a room at the same temperature were behind them).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Boundary {
    pub name: String,
    pub kind: BoundaryKind,
    pub area_m2: f64,
    /// Thermal transmittance, W/(m²·K).
    pub u_value: f64,
    /// Wall, floor or ceiling; older configs don't say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub face: Option<Face>,
}

/// Temperatures on the other side of the boundaries.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Surroundings {
    pub outdoor_c: f64,
    pub unheated_c: f64,
    pub heated_c: f64,
    /// Natural air exchange with outside (infiltration), per hour.
    pub air_changes_per_h: f64,
}

impl Default for Surroundings {
    fn default() -> Self {
        Self { outdoor_c: 5.0, unheated_c: 10.0, heated_c: 20.0, air_changes_per_h: 0.5 }
    }
}

impl Surroundings {
    fn temp(&self, kind: BoundaryKind) -> f64 {
        match kind {
            BoundaryKind::Outdoor => self.outdoor_c,
            BoundaryKind::Unheated => self.unheated_c,
            BoundaryKind::Heated => self.heated_c,
        }
    }
}

/// Air changes per hour while a window is wide open (airing).
pub const AIRING_AIR_CHANGES_PER_H: f64 = 10.0;

/// Losses through each boundary and through air exchange, combined into one
/// loss coefficient and the temperature the room would settle at without
/// any internal heat (the UA-weighted mean of the surroundings).
///
/// Returns `(UA in W/K, base temperature in °C)`.
pub fn boundary_losses(
    geometry: RoomGeometry,
    boundaries: &[Boundary],
    s: &Surroundings,
    extra_air_changes_per_h: f64,
) -> (f64, f64) {
    let mut ua = 0.0;
    let mut weighted = 0.0;
    for b in boundaries {
        let u = (b.u_value.max(0.0)) * b.area_m2.max(0.0);
        ua += u;
        weighted += u * s.temp(b.kind);
    }
    let ach = (s.air_changes_per_h + extra_air_changes_per_h).max(0.0);
    let vent = AIR_W_PER_M3H_K * geometry.volume_m3() * ach;
    ua += vent;
    weighted += vent * s.outdoor_c;
    if ua <= 0.0 {
        return (0.0, s.heated_c);
    }
    (ua, weighted / ua)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room() -> RoomGeometry {
        RoomGeometry { width_m: 3.5, length_m: 5.0, height_m: 3.0 }
    }

    #[test]
    fn geometry() {
        assert!((room().volume_m3() - 52.5).abs() < 1e-9);
    }

    #[test]
    fn exhaust_400w_100cfm_is_about_7k() {
        let dt = exhaust_delta_t(400.0, 100.0 * CFM_TO_M3S).unwrap();
        assert!((6.5..7.5).contains(&dt), "{dt}");
        assert!(exhaust_delta_t(400.0, 0.0).is_none());
    }

    #[test]
    fn time_to_reach_matches_simulation() {
        let m = RoomModel::estimate(room(), Insulation::Average, Construction::Medium);
        let t = m.time_to_reach(20.0, 20.0, 400.0, 23.0).unwrap();
        let reached = m.temperature_after(20.0, 20.0, 400.0, t);
        assert!((reached - 23.0).abs() < 1e-6);
        // A few hours, not minutes and not days.
        assert!((3600.0..12.0 * 3600.0).contains(&t), "{t}");
    }

    #[test]
    fn boundaries_weight_the_base_temperature() {
        let g = RoomGeometry { width_m: 4.0, length_m: 5.0, height_m: 2.5 }; // 50 m³
        let b = vec![
            Boundary { name: "window".into(), kind: BoundaryKind::Outdoor, area_m2: 2.0, u_value: 3.0, face: None },
            Boundary {
                name: "floor".into(),
                kind: BoundaryKind::Unheated,
                area_m2: 20.0,
                u_value: 1.0,
                face: Some(Face::Floor),
            },
            Boundary { name: "ceiling".into(), kind: BoundaryKind::Heated, area_m2: 20.0, u_value: 1.0, face: None },
        ];
        let s = Surroundings { outdoor_c: 0.0, unheated_c: 10.0, heated_c: 20.0, air_changes_per_h: 0.0 };
        let (ua, base) = boundary_losses(g, &b, &s, 0.0);
        assert!((ua - 46.0).abs() < 1e-9, "{ua}");
        assert!((base - (0.0 * 6.0 + 10.0 * 20.0 + 20.0 * 20.0) / 46.0).abs() < 1e-9, "{base}");
        // Airing adds a big loss to the outdoor temperature.
        let (ua_airing, base_airing) = boundary_losses(g, &b, &s, AIRING_AIR_CHANGES_PER_H);
        assert!(ua_airing > ua + 150.0, "{ua_airing}");
        assert!(base_airing < base - 5.0, "{base_airing}");
    }

    #[test]
    fn unreachable_target() {
        let m = RoomModel::estimate(room(), Insulation::Poor, Construction::Light);
        assert!(m.time_to_reach(20.0, 20.0, 100.0, 40.0).is_none());
        assert_eq!(m.time_to_reach(22.0, 20.0, 100.0, 21.0), Some(0.0));
    }
}
