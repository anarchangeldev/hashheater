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

/// Which of the four walls, looking at the room's box from the door side:
/// front and back are `width × height`, left and right `length × height`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Front,
    Right,
    Back,
    Left,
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
    /// Which wall, for walls placed on the box.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<Side>,
    /// The area follows the room's size: the whole wall/floor/ceiling minus
    /// the other surfaces on it (windows, doors). `area_m2` is ignored.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_area: bool,
    /// Temperature behind this surface, °C, when it differs from the shared
    /// one for its kind (a warmer neighbour, a colder cellar).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behind_c: Option<f64>,
    /// A window or door (drawn in its wall).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub opening: bool,
}

impl Default for Boundary {
    fn default() -> Self {
        Self {
            name: String::new(),
            kind: BoundaryKind::Heated,
            area_m2: 0.0,
            u_value: 1.5,
            face: None,
            side: None,
            auto_area: false,
            behind_c: None,
            opening: false,
        }
    }
}

impl RoomGeometry {
    /// Area of one side of the box: a wall (`side` None = all four walls),
    /// the floor or the ceiling.
    pub fn face_area(&self, face: Face, side: Option<Side>) -> f64 {
        match (face, side) {
            (Face::Floor | Face::Ceiling, _) => self.floor_m2(),
            (Face::Wall, Some(Side::Front | Side::Back)) => self.width_m * self.height_m,
            (Face::Wall, Some(Side::Left | Side::Right)) => self.length_m * self.height_m,
            (Face::Wall, None) => 2.0 * (self.width_m + self.length_m) * self.height_m,
        }
    }
}

/// Which side of the box a surface is on. Older configs don't say: the
/// name decides then, the same way the UI guesses.
pub fn face_of(b: &Boundary) -> Face {
    if let Some(f) = b.face {
        return f;
    }
    let n = b.name.to_lowercase();
    if n.contains("floor") || n.contains("podlah") {
        Face::Floor
    } else if ["ceiling", "strop", "attic", "roof"].iter().any(|k| n.contains(k)) {
        Face::Ceiling
    } else {
        Face::Wall
    }
}

/// Boundaries with `auto_area` given their real area: the whole side of the
/// box minus every other surface on it. Only the first automatic surface
/// of a side gets the rest (a second one gets 0, so nothing counts twice).
/// An automatic wall that isn't placed on a side takes what's left of all
/// four walls after everything else on them.
pub fn resolve_areas(geometry: RoomGeometry, boundaries: &[Boundary]) -> Vec<Boundary> {
    let spot = |b: &Boundary| {
        let f = face_of(b);
        (f, if f == Face::Wall { b.side } else { None })
    };
    let mut out: Vec<Boundary> = boundaries.to_vec();
    let mut taken: Vec<(Face, Option<Side>)> = Vec::new();
    // Placed sides first (walls with a side, floor, ceiling), then unplaced walls.
    for pass in 0..2 {
        for i in 0..out.len() {
            if !out[i].auto_area {
                continue;
            }
            let (face, side) = spot(&out[i]);
            let unplaced_wall = face == Face::Wall && side.is_none();
            if unplaced_wall != (pass == 1) {
                continue;
            }
            if taken.contains(&(face, side)) {
                out[i].area_m2 = 0.0;
                continue;
            }
            taken.push((face, side));
            let others: f64 = out
                .iter()
                .enumerate()
                .filter(|(j, o)| {
                    let (of, os) = spot(o);
                    *j != i
                        && of == face
                        && (unplaced_wall || face != Face::Wall || os == side)
                        && (!o.auto_area || (unplaced_wall && os.is_some()))
                })
                .map(|(_, o)| o.area_m2.max(0.0))
                .sum();
            out[i].area_m2 = (geometry.face_area(face, side) - others).max(0.0);
        }
    }
    out
}

/// The boundaries are used once they describe at least this share of the
/// room's box; before that (say one door and nothing else) the simple
/// preset is a far better guess than "everything else passes no heat".
pub const MIN_DESCRIBED_SHARE: f64 = 0.5;

/// How much of the room's box (walls, floor, ceiling) the boundaries
/// describe, 0–1. Each side counts at most its own area.
pub fn described_share(geometry: RoomGeometry, boundaries: &[Boundary]) -> f64 {
    let r = resolve_areas(geometry, boundaries);
    let mut total = 0.0;
    let mut described = 0.0;
    for face in [Face::Wall, Face::Floor, Face::Ceiling] {
        let all = geometry.face_area(face, None);
        let here: f64 = r.iter().filter(|b| face_of(b) == face).map(|b| b.area_m2.max(0.0)).sum();
        total += all;
        described += here.min(all);
    }
    if total <= 0.0 {
        0.0
    } else {
        described / total
    }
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
    for b in resolve_areas(geometry, boundaries) {
        let u = (b.u_value.max(0.0)) * b.area_m2.max(0.0);
        ua += u;
        weighted += u * b.behind_c.unwrap_or_else(|| s.temp(b.kind));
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
            Boundary {
                name: "window".into(),
                kind: BoundaryKind::Outdoor,
                area_m2: 2.0,
                u_value: 3.0,
                ..Default::default()
            },
            Boundary {
                name: "floor".into(),
                kind: BoundaryKind::Unheated,
                area_m2: 20.0,
                u_value: 1.0,
                face: Some(Face::Floor),
                ..Default::default()
            },
            Boundary {
                name: "ceiling".into(),
                kind: BoundaryKind::Heated,
                area_m2: 20.0,
                u_value: 1.0,
                ..Default::default()
            },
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
    fn auto_walls_take_the_rest_of_their_side() {
        let g = RoomGeometry { width_m: 4.0, length_m: 5.0, height_m: 2.5 };
        let b = vec![
            Boundary {
                name: "front wall".into(),
                kind: BoundaryKind::Outdoor,
                u_value: 1.0,
                face: Some(Face::Wall),
                side: Some(Side::Front),
                auto_area: true,
                area_m2: 999.0,
                ..Default::default()
            },
            Boundary {
                name: "window".into(),
                kind: BoundaryKind::Outdoor,
                area_m2: 2.0,
                u_value: 3.0,
                face: Some(Face::Wall),
                side: Some(Side::Front),
                ..Default::default()
            },
            // On another wall: doesn't reduce the front wall.
            Boundary {
                name: "door".into(),
                area_m2: 1.8,
                face: Some(Face::Wall),
                side: Some(Side::Left),
                ..Default::default()
            },
            Boundary {
                name: "floor".into(),
                kind: BoundaryKind::Unheated,
                u_value: 1.0,
                face: Some(Face::Floor),
                auto_area: true,
                behind_c: Some(4.0),
                ..Default::default()
            },
        ];
        let r = resolve_areas(g, &b);
        assert!((r[0].area_m2 - 8.0).abs() < 1e-9, "{}", r[0].area_m2); // 10 − 2
        assert!((r[3].area_m2 - 20.0).abs() < 1e-9);
        let s = Surroundings { outdoor_c: 0.0, unheated_c: 10.0, heated_c: 20.0, air_changes_per_h: 0.0 };
        let (ua, base) = boundary_losses(g, &b, &s, 0.0);
        // 8·1 + 2·3 + 1.8·1.5 + 20·1
        assert!((ua - 36.7).abs() < 1e-9, "{ua}");
        // The floor's own 4 °C wins over the shared 10 °C for unheated space.
        let want = (8.0 * 0.0 + 6.0 * 0.0 + 2.7 * 20.0 + 20.0 * 4.0) / 36.7;
        assert!((base - want).abs() < 1e-9, "{base}");
    }

    #[test]
    fn automatic_areas_never_count_twice() {
        let g = RoomGeometry { width_m: 4.0, length_m: 5.0, height_m: 2.5 }; // walls 45 m²
        let auto = |name: &str, face: Option<Face>, side: Option<Side>| Boundary {
            name: name.into(),
            face,
            side,
            auto_area: true,
            ..Default::default()
        };
        let b = vec![
            auto("back wall", Some(Face::Wall), Some(Side::Back)),       // 10
            auto("back wall again", Some(Face::Wall), Some(Side::Back)), // 0
            Boundary {
                name: "window".into(),
                area_m2: 2.0,
                face: Some(Face::Wall),
                side: Some(Side::Left),
                ..Default::default()
            },
            auto("other walls", Some(Face::Wall), None), // 45 − 10 − 2
            // No face: the name says floor, like in the UI.
            auto("Floor over cellar", None, None),
        ];
        let r = resolve_areas(g, &b);
        let a: Vec<f64> = r.iter().map(|x| x.area_m2).collect();
        assert_eq!(a, vec![10.0, 0.0, 2.0, 33.0, 20.0]);
    }

    #[test]
    fn unreachable_target() {
        let m = RoomModel::estimate(room(), Insulation::Poor, Construction::Light);
        assert!(m.time_to_reach(20.0, 20.0, 100.0, 40.0).is_none());
        assert_eq!(m.time_to_reach(22.0, 20.0, 100.0, 21.0), Some(0.0));
    }
}
