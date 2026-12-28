//! User configuration, stored as JSON in the OS config directory.

use crate::heat::HeatAssumptions;
use crate::physics::{Construction, Insulation, RoomGeometry, RoomModel};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RoomConfig {
    pub geometry: RoomGeometry,
    pub insulation: Insulation,
    pub construction: Construction,
    /// Room temperature without the PC running, °C.
    pub base_c: f64,
    pub target_c: f64,
}

impl Default for RoomConfig {
    fn default() -> Self {
        Self {
            geometry: RoomGeometry { width_m: 3.5, length_m: 5.0, height_m: 3.0 },
            insulation: Insulation::Average,
            construction: Construction::Medium,
            base_c: 20.0,
            target_c: 23.0,
        }
    }
}

impl RoomConfig {
    pub fn model(&self) -> RoomModel {
        RoomModel::estimate(self.geometry, self.insulation, self.construction)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ElectricityConfig {
    pub price_per_kwh: f64,
    /// ISO 4217, e.g. CZK, EUR, USD.
    pub currency: String,
}

impl Default for ElectricityConfig {
    fn default() -> Self {
        Self { price_per_kwh: 5.5, currency: "CZK".into() }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FleetConfig {
    /// Join the home fleet on start (turned on from the dashboard).
    pub enabled: bool,
    /// Networks the user agreed to share on, e.g. "192.168.1.0/24". On any
    /// other network the fleet stays paused until approved.
    pub networks: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub room: RoomConfig,
    pub heat: HeatAssumptions,
    pub electricity: ElectricityConfig,
    pub fleet: FleetConfig,
}

impl Config {
    /// Basic sanity limits so a typo can't break the physics.
    pub fn validate(&self) -> Result<(), String> {
        let g = &self.room.geometry;
        for (name, v, lo, hi) in [
            ("room width", g.width_m, 0.5, 100.0),
            ("room length", g.length_m, 0.5, 100.0),
            ("room height", g.height_m, 1.5, 20.0),
            ("base temperature", self.room.base_c, -40.0, 40.0),
            ("target temperature", self.room.target_c, 0.0, 40.0),
            ("PSU efficiency", self.heat.psu_efficiency, 0.5, 1.0),
            ("case airflow", self.heat.case_airflow_cfm, 1.0, 2000.0),
            ("rest of system", self.heat.rest_of_system_w, 0.0, 1000.0),
            ("electricity price", self.electricity.price_per_kwh, 0.0, 10_000.0),
        ] {
            if !(v.is_finite() && (lo..=hi).contains(&v)) {
                return Err(format!("{name} must be between {lo} and {hi}"));
            }
        }
        let c = &self.electricity.currency;
        if c.len() != 3 || !c.chars().all(|ch| ch.is_ascii_alphabetic()) {
            return Err("currency must be a 3-letter code like EUR".into());
        }
        Ok(())
    }

    pub fn load(path: &Path) -> anyhow::Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(s) => Ok(serde_json::from_str(&s)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Write to a temp file first so a crash never leaves a half-written config.
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }
}

fn dirs() -> Option<directories::ProjectDirs> {
    directories::ProjectDirs::from("", "", "HashHeater")
}

/// `HASHHEATER_HOME=<dir>` keeps config, token and history in that folder
/// instead of the user's real data — for development, tests and demos.
pub fn home_override() -> Option<PathBuf> {
    std::env::var_os("HASHHEATER_HOME").filter(|v| !v.is_empty()).map(PathBuf::from)
}

pub fn config_dir() -> Option<PathBuf> {
    home_override().map(|h| h.join("config")).or_else(|| dirs().map(|d| d.config_dir().to_path_buf()))
}

pub fn data_dir() -> Option<PathBuf> {
    home_override().map(|h| h.join("data")).or_else(|| dirs().map(|d| d.data_dir().to_path_buf()))
}

pub fn default_config_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join("config.json"))
}

pub fn default_token_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join("api-token"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid_and_roundtrip() {
        let c = Config::default();
        c.validate().unwrap();
        let json = serde_json::to_string(&c).unwrap();
        let back: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(back.room.geometry, c.room.geometry);
    }

    #[test]
    fn partial_json_fills_defaults() {
        let c: Config = serde_json::from_str(r#"{"room":{"target_c":21.5}}"#).unwrap();
        assert_eq!(c.room.target_c, 21.5);
        assert_eq!(c.room.base_c, 20.0);
    }

    #[test]
    fn rejects_nonsense() {
        let mut c = Config::default();
        c.room.geometry.height_m = 0.0;
        assert!(c.validate().is_err());
        let mut c = Config::default();
        c.electricity.currency = "€".into();
        assert!(c.validate().is_err());
    }
}
