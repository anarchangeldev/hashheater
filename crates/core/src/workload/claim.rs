//! Only one HashHeater heats with a computer: the terminal version next to
//! the app, or a second `serve`, would start a second load that turning off
//! the first one doesn't stop.

use std::fs::{File, TryLockError};
use std::path::Path;

/// Held by the HashHeater that heats. The system gives it up when that one
/// ends, however it ends.
pub struct Claim {
    /// `None` if this folder can't tell (no folder, no locks there).
    _lock: Option<File>,
}

impl Claim {
    /// For this user's HashHeater. `None`: another one holds it.
    pub fn take() -> Option<Self> {
        match crate::config::data_dir() {
            Some(dir) => Self::take_in(&dir),
            None => Some(Self { _lock: None }),
        }
    }

    fn take_in(dir: &Path) -> Option<Self> {
        let _ = std::fs::create_dir_all(dir);
        let Ok(file) = File::create(dir.join("heating.lock")) else { return Some(Self { _lock: None }) };

        match file.try_lock() {
            Ok(()) => Some(Self { _lock: Some(file) }),
            Err(TryLockError::WouldBlock) => None,
            Err(TryLockError::Error(_)) => Some(Self { _lock: None }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_at_a_time() {
        let dir = std::env::temp_dir().join(format!("hh-claim-{}", std::process::id()));
        let first = Claim::take_in(&dir).expect("nobody heats yet");
        assert!(Claim::take_in(&dir).is_none(), "taken");

        drop(first);

        assert!(Claim::take_in(&dir).is_some(), "free again");
        let _ = std::fs::remove_dir_all(dir);
    }
}
