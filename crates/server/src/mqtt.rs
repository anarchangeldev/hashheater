//! MQTT: this machine told to a broker in the home, so that Home Assistant
//! shows it as a device without anybody writing YAML.
//!
//! Off until a broker is set and turned on. The broker is another machine:
//! it gets what other machines may see (docs/privacy.md) and nothing else.
//! Where it is and how to log in are kept in a file of their own, not in
//! the settings, so nothing that serves the settings can tell them.
//!
//! The connection is not encrypted, so the broker has to be this machine
//! or one on the home network.

pub mod payload;
pub mod publish;

use hashheater_core::config::write_private;
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::watch;

/// The broker and whether to talk to it. The file it is kept in is for
/// this user only.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Setup {
    pub enabled: bool,
    pub host: Ipv4Addr,
    pub port: u16,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub password: String,
}

impl std::fmt::Debug for Setup {
    /// Never where the broker is or how to log in: this ends up in logs.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Setup {{ enabled: {}, broker: (hidden) }}", self.enabled)
    }
}

/// The longest user name or password taken, in letters.
const LONGEST: usize = 200;

impl Setup {
    /// Does it make sense, and is the broker where an unencrypted
    /// connection may go: this machine or the home network.
    pub fn check(&self) -> Result<(), String> {
        if !(self.host.is_loopback() || crate::fleet::usable(&IpAddr::V4(self.host))) {
            return Err("the broker has to be this machine (127.0.0.1) or one on the home network".into());
        }
        if self.port == 0 {
            return Err("the broker's port must be between 1 and 65535".into());
        }
        for (what, text) in [("user name", &self.user), ("password", &self.password)] {
            if text.chars().count() > LONGEST || text.chars().any(char::is_control) {
                return Err(format!("the {what} must be at most {LONGEST} letters, without line breaks"));
            }
        }
        if self.user.is_empty() && !self.password.is_empty() {
            return Err("a password needs a user name".into());
        }

        Ok(())
    }
}

/// How the connection to the broker is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Link {
    /// Not wanted: no broker, or turned off.
    #[default]
    Off,
    Connecting,
    Connected,
    Failed(Why),
}

/// Why there is no connection. Fixed sentences: what the client library
/// says can name the broker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Unreachable,
    Refused,
    Broke,
}

impl Why {
    pub fn sentence(self) -> &'static str {
        match self {
            Why::Unreachable => "the broker can't be reached",
            Why::Refused => "the broker refused the user name or password",
            Why::Broke => "the connection to the broker broke",
        }
    }
}

/// The broker setup and the state of the connection: the one place both
/// are read and changed. The routes change the setup, the publishing
/// thread follows it.
#[derive(Clone)]
pub struct Mqtt(Arc<Inner>);

struct Inner {
    /// `None`: kept in memory only (tests).
    path: Option<PathBuf>,
    setup: watch::Sender<Option<Setup>>,
    link: Mutex<Link>,
}

impl Default for Mqtt {
    fn default() -> Self {
        Self::load(None)
    }
}

impl Mqtt {
    /// From `path`. A file that makes no sense counts as no broker.
    pub fn load(path: Option<PathBuf>) -> Self {
        let setup = path.as_ref().and_then(|p| std::fs::read(p).ok()).and_then(|bytes| {
            let setup = serde_json::from_slice::<Setup>(&bytes).ok().filter(|s| s.check().is_ok());
            if setup.is_none() {
                tracing::warn!("the MQTT broker file made no sense; MQTT is off until a broker is set again");
            }

            setup
        });

        Self(Arc::new(Inner { path, setup: watch::Sender::new(setup), link: Default::default() }))
    }

    /// The setup as it is now.
    pub fn setup(&self) -> Option<Setup> {
        self.0.setup.borrow().clone()
    }

    /// The broker to talk to now, if any.
    pub fn wanted(&self) -> Option<Setup> {
        self.setup().filter(|s| s.enabled && s.check().is_ok())
    }

    /// Told about every change of the setup.
    pub fn changes(&self) -> watch::Receiver<Option<Setup>> {
        self.0.setup.subscribe()
    }

    /// Set the broker, or forget it with `None`. Checked, written, then live.
    pub fn set(&self, setup: Option<Setup>) -> Result<(), String> {
        if let Some(s) = &setup {
            s.check()?;
        }
        if let Some(path) = &self.0.path {
            let written = match &setup {
                Some(s) => write_private(path, &serde_json::to_vec_pretty(s).map_err(|e| e.to_string())?),
                None => match std::fs::remove_file(path) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                    _ => Ok(()),
                },
            };
            // The error names a path on this machine, and goes to this machine only.
            written.map_err(|e| format!("the broker could not be saved: {e}"))?;
        }
        self.0.setup.send_replace(setup);

        Ok(())
    }

    pub fn link(&self) -> Link {
        *self.0.link.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tell(&self, link: Link) {
        *self.0.link.lock().unwrap_or_else(PoisonError::into_inner) = link;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn broker(host: &str) -> Setup {
        Setup { enabled: true, host: host.parse().unwrap(), port: 1883, user: "heater".into(), password: "pw".into() }
    }

    fn temp_file(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hh-mqtt-{tag}-{}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();

        dir.join("mqtt-broker")
    }

    #[test]
    fn the_broker_is_this_machine_or_on_the_home_network() {
        for home in ["127.0.0.1", "192.168.1.5", "10.0.0.2", "172.16.4.4"] {
            assert_eq!(broker(home).check(), Ok(()), "{home}");
        }
        for away in ["8.8.8.8", "100.101.102.103", "169.254.1.1", "0.0.0.0", "172.32.0.1"] {
            assert!(broker(away).check().is_err(), "{away}");
        }
    }

    #[test]
    fn a_setup_that_makes_no_sense_is_refused() {
        let no_port = Setup { port: 0, ..broker("127.0.0.1") };
        let no_user = Setup { user: String::new(), ..broker("127.0.0.1") };
        let two_lines = Setup { password: "a\nb".into(), ..broker("127.0.0.1") };
        let long = Setup { user: "u".repeat(LONGEST + 1), ..broker("127.0.0.1") };
        let open = Setup { user: String::new(), password: String::new(), ..broker("127.0.0.1") };

        for bad in [no_port, no_user, two_lines, long] {
            assert!(bad.check().is_err(), "{bad:?}");
            assert!(Mqtt::default().set(Some(bad)).is_err());
        }
        assert_eq!(open.check(), Ok(()), "a broker without users is the owner's choice");
    }

    #[test]
    fn the_broker_is_kept_in_a_file_for_this_user_only() {
        let path = temp_file("kept");
        let mqtt = Mqtt::load(Some(path.clone()));
        assert_eq!(mqtt.setup(), None);

        mqtt.set(Some(broker("192.168.1.5"))).unwrap();

        assert_eq!(Mqtt::load(Some(path.clone())).wanted(), Some(broker("192.168.1.5")));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }

        mqtt.set(None).unwrap();

        assert!(!path.exists());
        assert_eq!(Mqtt::load(Some(path)).setup(), None);
        mqtt.set(None).expect("forgetting twice is fine");
    }

    #[test]
    fn a_file_changed_by_hand_never_sends_anything_away_from_home() {
        for (tag, text) in [
            ("away", r#"{"enabled":true,"host":"8.8.8.8","port":1883}"#),
            ("name", r#"{"enabled":true,"host":"broker.example.org","port":1883}"#),
            ("nonsense", "not json"),
        ] {
            let path = temp_file(tag);
            std::fs::write(&path, text).unwrap();

            assert_eq!(Mqtt::load(Some(path)).wanted(), None, "{tag}");
        }
    }

    #[test]
    fn turned_off_is_kept_but_not_wanted() {
        let mqtt = Mqtt::default();

        mqtt.set(Some(Setup { enabled: false, ..broker("127.0.0.1") })).unwrap();

        assert!(mqtt.setup().is_some());
        assert_eq!(mqtt.wanted(), None);
    }

    #[test]
    fn where_the_broker_is_and_how_to_log_in_never_show_in_debug() {
        let shown =
            format!("{:?}", Setup { user: "heater-user".into(), password: "pw-marker".into(), ..broker("10.9.8.7") });

        for hidden in ["10.9.8.7", "1883", "heater-user", "pw-marker"] {
            assert!(!shown.contains(hidden), "{shown}");
        }
    }
}
