//! The settings of this install: the one place they are read, changed and
//! saved.
//!
//! Every change goes through [`Settings::change`]: made on a copy under one
//! lock, checked, then live and written to disk. So two changes at once
//! can't lose each other, and nothing unchecked ever runs.

use crate::config::Config;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

#[derive(Debug)]
pub enum ChangeError {
    /// The change itself, or the settings it leads to, make no sense.
    Invalid(String),
    /// The change applies, but the file could not be written: it lasts
    /// until the app closes, or is written with the next change that can be.
    NotSaved(String),
}

impl std::fmt::Display for ChangeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ChangeError::Invalid(why) => f.write_str(why),
            ChangeError::NotSaved(why) => write!(f, "saving config failed: {why}"),
        }
    }
}

#[derive(Clone, Default)]
pub struct Settings {
    live: Arc<RwLock<Config>>,
    /// `None`: kept in memory only (simulated runs, tests).
    path: Option<PathBuf>,
    /// The file is behind what is live. Changed under the lock of `live` only.
    unsaved: Arc<AtomicBool>,
}

impl Settings {
    pub fn new(config: Config, path: Option<PathBuf>) -> Self {
        Self { live: Arc::new(RwLock::new(config)), path, unsaved: Default::default() }
    }

    /// From `path` (the defaults when there is no file yet), and the parts
    /// of the file that made no sense and are back at their defaults.
    pub fn load(path: Option<PathBuf>) -> anyhow::Result<(Self, Vec<&'static str>)> {
        let (config, reset) = match &path {
            Some(p) => Config::load_repaired(p)?,
            None => Default::default(),
        };

        Ok((Self::new(config, path), reset))
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// The settings as they are now.
    pub fn get(&self) -> Config {
        self.read(Config::clone)
    }

    /// Look at the settings without copying all of them.
    pub fn read<T>(&self, look: impl FnOnce(&Config) -> T) -> T {
        // A copy is swapped in whole, so a panic elsewhere leaves nothing half done.
        look(&self.live.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Change the settings. `edit` gets a copy of the current ones and may
    /// refuse; an unchanged copy is not written, unless the last try failed.
    pub fn change<T>(&self, edit: impl FnOnce(&mut Config) -> Result<T, String>) -> Result<T, ChangeError> {
        let mut live = self.live.write().unwrap_or_else(PoisonError::into_inner);
        let mut next = live.clone();
        let out = edit(&mut next).map_err(ChangeError::Invalid)?;
        if next == *live && !self.unsaved.load(Ordering::Relaxed) {
            return Ok(out);
        }

        next.validate().map_err(ChangeError::Invalid)?;
        *live = next;
        if let Some(path) = &self.path {
            let saved = live.save(path);
            self.unsaved.store(saved.is_err(), Ordering::Relaxed);
            saved.map_err(|e| ChangeError::NotSaved(e.to_string()))?;
        }

        Ok(out)
    }

    /// A change that has nothing to refuse.
    pub fn set(&self, edit: impl FnOnce(&mut Config)) -> Result<(), ChangeError> {
        self.change(|c| {
            edit(c);

            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hh-settings-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        dir
    }

    fn in_dir(dir: &Path) -> Settings {
        Settings::load(Some(dir.join("config.json"))).unwrap().0
    }

    #[test]
    fn a_change_is_saved_and_live() {
        let dir = temp_dir("saved");
        let s = in_dir(&dir);

        s.set(|c| c.room.target_c = 21.5).unwrap();

        assert_eq!(s.read(|c| c.room.target_c), 21.5);
        assert_eq!(in_dir(&dir).read(|c| c.room.target_c), 21.5);
    }

    #[test]
    fn nonsense_changes_nothing() {
        let dir = temp_dir("nonsense");
        let s = in_dir(&dir);

        let refused = s.set(|c| c.room.geometry.height_m = 0.0);
        let declined = s.change(|c| {
            c.room.target_c = 30.0;
            Err::<(), _>("no".to_string())
        });

        assert!(matches!(refused, Err(ChangeError::Invalid(_))));
        assert!(matches!(declined, Err(ChangeError::Invalid(why)) if why == "no"));
        assert_eq!(s.read(|c| (c.room.geometry.height_m, c.room.target_c)), (3.0, 23.0));
        assert!(!dir.join("config.json").exists());
    }

    #[test]
    fn what_cannot_be_saved_applies_and_says_so() {
        let dir = temp_dir("blocked");
        // A file where the folder should be.
        std::fs::write(dir.join("blocked"), "").unwrap();
        let s = Settings::new(Config::default(), Some(dir.join("blocked").join("config.json")));

        let result = s.set(|c| c.room.target_c = 21.5);

        assert!(matches!(result, Err(ChangeError::NotSaved(_))));
        assert_eq!(s.read(|c| c.room.target_c), 21.5);
    }

    #[test]
    fn saving_the_same_again_after_a_failure_writes_it() {
        let dir = temp_dir("again");
        let blocked = dir.join("blocked");
        std::fs::write(&blocked, "").unwrap();
        let s = Settings::new(Config::default(), Some(blocked.join("config.json")));
        let save = || s.set(|c| c.room.target_c = 21.5);

        assert!(matches!((save(), save()), (Err(ChangeError::NotSaved(_)), Err(ChangeError::NotSaved(_)))));
        std::fs::remove_file(&blocked).unwrap();
        save().unwrap();

        assert_eq!(in_dir(&blocked).read(|c| c.room.target_c), 21.5);
    }

    #[test]
    fn a_file_that_cannot_be_kept_aside_does_not_stop_the_start() {
        let dir = temp_dir("aside");
        std::fs::write(dir.join("config.json"), r#"{"room":{"target_c":99}}"#).unwrap();
        std::fs::create_dir(dir.join("config.unrepaired.json")).unwrap();

        let (_, reset) = Settings::load(Some(dir.join("config.json"))).unwrap();

        assert_eq!(reset, ["room"]);
    }

    #[test]
    #[cfg(unix)]
    fn the_file_kept_aside_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("private");
        std::fs::write(dir.join("config.json"), r#"{"room":{"target_c":99}}"#).unwrap();

        in_dir(&dir);

        let kept = std::fs::metadata(dir.join("config.unrepaired.json")).unwrap();
        assert_eq!(kept.permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn a_wrong_value_in_the_file_neither_blocks_nor_hides_later_changes() {
        let dir = temp_dir("repaired");
        let file = r#"{"room":{"target_c":99},"workload":{"intensity_pct":500}}"#;
        std::fs::write(dir.join("config.json"), file).unwrap();
        let (s, reset) = Settings::load(Some(dir.join("config.json"))).unwrap();
        assert_eq!(reset, ["heat load", "room"]);

        s.set(|c| c.room.target_c = 21.5).unwrap();
        let unsafe_guard = s.set(|c| c.workload.guard.cpu_stop_c = 150.0);
        let bad_currency = s.set(|c| c.electricity.currency = "crowns".into());

        assert!(matches!(unsafe_guard, Err(ChangeError::Invalid(_))));
        assert!(matches!(bad_currency, Err(ChangeError::Invalid(_))));
        assert_eq!(s.read(|c| (c.room.target_c, c.workload.guard.cpu_stop_c)), (21.5, 90.0));
        assert_eq!(s.get().validate(), Ok(()));
    }

    #[test]
    fn changes_at_once_all_count() {
        let s = Settings::default();

        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..200 {
                        s.set(|c| c.room.presence.people = c.room.presence.people.wrapping_add(1)).unwrap();
                    }
                });
            }
        });

        // 1600 wraps a u8 six times: 1600 - 6 * 256.
        assert_eq!(s.read(|c| c.room.presence.people), 64);
    }
}
