//! What went wrong, in a file: `hashheater.log` next to the history. Without
//! it the `tracing::` lines of a desktop app go nowhere.
//!
//! At most two files of `MAX_BYTES`: a full one becomes `hashheater.old.log`.
//! `HASHHEATER_LOG=debug` writes more (why a fleet link was refused).

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tracing::Level;

const MAX_BYTES: u64 = 1_000_000;

/// Write this process's log to `path` from now on. The first call counts.
pub fn start(path: &Path) {
    let level = std::env::var("HASHHEATER_LOG").ok().and_then(|l| l.parse().ok()).unwrap_or(Level::INFO);
    let file = match LogFile::open(path.to_path_buf(), MAX_BYTES) {
        Ok(f) => f,
        Err(e) => return eprintln!("no log file ({}): {e}", path.display()),
    };

    let log = tracing_subscriber::fmt().with_max_level(level).with_ansi(false).with_writer(Mutex::new(file)).finish();
    if tracing::subscriber::set_global_default(log).is_ok() {
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |p| {
            tracing::error!("{} broke: {p}", std::thread::current().name().unwrap_or("a thread"));
            before(p);
        }));
    }
}

struct LogFile {
    path: PathBuf,
    file: File,
    written: u64,
    max: u64,
}

impl LogFile {
    fn open(path: PathBuf, max: u64) -> io::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut options = OpenOptions::new();
        options.append(true).create(true);
        // It names machines and addresses: for this user only.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options.open(&path)?;
        let written = file.metadata()?.len();

        Ok(Self { path, file, written, max })
    }

    fn start_over(&mut self) -> io::Result<()> {
        std::fs::rename(&self.path, self.path.with_extension("old.log"))?;
        *self = Self::open(self.path.clone(), self.max)?;

        Ok(())
    }
}

impl Write for LogFile {
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        if self.written >= self.max {
            // Can't be renamed: wait for another full file before trying again.
            self.start_over().unwrap_or_else(|_| self.written = 0);
        }
        let n = self.file.write(line)?;
        self.written += n as u64;

        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_goes_on_after_a_restart_and_never_grows_past_two_files() {
        let dir = std::env::temp_dir().join(format!("hashheater-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("hashheater.log");
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();

        LogFile::open(path.clone(), 10).unwrap().write_all(b"one\n").unwrap();
        let mut log = LogFile::open(path.clone(), 10).unwrap();
        log.write_all(b"two two\n").unwrap();
        assert_eq!((read("hashheater.log").as_str(), read("hashheater.old.log").as_str()), ("one\ntwo two\n", ""));

        log.write_all(b"three\n").unwrap();
        assert_eq!(read("hashheater.log"), "three\n");
        assert_eq!(read("hashheater.old.log"), "one\ntwo two\n");

        for _ in 0..100 {
            log.write_all(b"again\n").unwrap();
        }
        assert!(read("hashheater.log").len() + read("hashheater.old.log").len() < 40);
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&path.metadata().unwrap().permissions()) & 0o777, 0o600);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
