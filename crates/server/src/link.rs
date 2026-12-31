//! An encrypted link between fleet machines that share a fleet password.
//!
//! Nothing here knows about rooms or HashHeater: it turns a password into a
//! pre-shared key and runs a Noise `NNpsk0` handshake (fresh keys each time,
//! so a recorded session can't be decrypted later), then encrypts messages.
//! The password is generated, never chosen: 16 base32 characters (80 bits),
//! shown as four groups, so no slow password-authenticated exchange is
//! needed. It's stretched with Argon2id into the pre-shared key. The file
//! keeps the password itself (the app can show it to add a machine), so it
//! is owner-only.

use anyhow::{anyhow, bail, Context};
use std::path::Path;

/// Noise protocol: no static keys, the PSK proves membership.
pub const PATTERN: &str = "Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s";
/// Noise's largest message.
pub const MAX_MSG: usize = 65_535;
const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789"; // no 0/O, 1/I
const SALT: &[u8; 16] = b"fleet-link-psk-1";

/// A fleet password, normalised: 16 characters of [`ALPHABET`].
#[derive(Clone, PartialEq, Eq)]
pub struct Password(String);

impl std::fmt::Debug for Password {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Password(…)")
    }
}

impl Password {
    pub fn generate() -> Self {
        use rand::Rng;
        let mut r = rand::rng();
        Self((0..16).map(|_| ALPHABET[r.random_range(0..32)] as char).collect())
    }

    /// Accept what a person types: any case, with spaces or dashes. The
    /// alphabet has no 0/O or 1/I, so those can't be mixed up.
    pub fn parse(s: &str) -> anyhow::Result<Self> {
        let p: String = s.chars().filter(|c| !c.is_whitespace() && *c != '-').map(|c| c.to_ascii_uppercase()).collect();
        if p.len() != 16 || !p.bytes().all(|b| ALPHABET.contains(&b)) {
            bail!("a fleet password is 16 letters and digits, like ABCD-EFGH-JKLM-NPQR");
        }
        Ok(Self(p))
    }

    /// For showing: `ABCD-EFGH-JKLM-NPQR`.
    pub fn display(&self) -> String {
        self.0.as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap_or("")).collect::<Vec<_>>().join("-")
    }

    /// The 32-byte pre-shared key (Argon2id, 19 MiB, 2 passes).
    pub fn key(&self) -> anyhow::Result<[u8; 32]> {
        use argon2::{Algorithm, Argon2, Params, Version};
        let params = Params::new(19_456, 2, 1, Some(32)).map_err(|e| anyhow!("{e}"))?;
        let mut key = [0u8; 32];
        Argon2::new(Algorithm::default(), Version::default(), params)
            .hash_password_into(self.0.as_bytes(), SALT, &mut key)
            .map_err(|e| anyhow!("{e}"))?;
        Ok(key)
    }

    /// Read the password file (owner-only); `None` if there is none.
    pub fn load(path: &Path) -> anyhow::Result<Option<Self>> {
        match std::fs::read_to_string(path) {
            Ok(s) => Ok(Some(Self::parse(&s)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Save it, readable by this user only.
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tmp");
        // A leftover from a crash could have other permissions: start fresh.
        let _ = std::fs::remove_file(&tmp);
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
            f.write_all(self.0.as_bytes())?;
            f.sync_all()?;
        }
        #[cfg(not(unix))]
        {
            // The per-user config folder is private to the user on Windows.
            std::fs::write(&tmp, self.0.as_bytes())?;
        }
        std::fs::rename(&tmp, path).context("saving the fleet password")?;
        Ok(())
    }
}

/// An encrypted session after the handshake.
pub struct Session {
    t: snow::TransportState,
}

impl Session {
    pub fn seal(&mut self, plain: &[u8]) -> anyhow::Result<Vec<u8>> {
        if plain.len() + 16 > MAX_MSG {
            bail!("message too long for one frame");
        }
        let mut out = vec![0u8; plain.len() + 16];
        let n = self.t.write_message(plain, &mut out)?;
        out.truncate(n);
        Ok(out)
    }

    pub fn open(&mut self, sealed: &[u8]) -> anyhow::Result<Vec<u8>> {
        let mut out = vec![0u8; sealed.len()];
        let n = self.t.read_message(sealed, &mut out).map_err(|_| anyhow!("a message didn't decrypt"))?;
        out.truncate(n);
        Ok(out)
    }
}

/// Largest content of one Noise message (65 535 minus the 16-byte tag).
pub const MAX_PLAIN: usize = MAX_MSG - 16;
/// Largest message after reassembly.
pub const MAX_TOTAL: usize = 8 << 20;

impl Session {
    /// A message of any size (up to [`MAX_TOTAL`]) as sealed frames: each
    /// piece starts with 1 ("more follows") or 0 ("last").
    pub fn seal_message(&mut self, msg: &[u8]) -> anyhow::Result<Vec<Vec<u8>>> {
        if msg.len() > MAX_TOTAL {
            bail!("message over {MAX_TOTAL} bytes");
        }
        let chunk = MAX_PLAIN - 1;
        let pieces: Vec<&[u8]> = if msg.is_empty() { vec![&[][..]] } else { msg.chunks(chunk).collect() };
        let last = pieces.len() - 1;
        pieces
            .into_iter()
            .enumerate()
            .map(|(i, p)| {
                let mut plain = Vec::with_capacity(p.len() + 1);
                plain.push(u8::from(i != last));
                plain.extend_from_slice(p);
                self.seal(&plain)
            })
            .collect()
    }
}

/// Puts sealed frames back together into messages.
#[derive(Default)]
pub struct Inbox {
    buf: Vec<u8>,
}

impl Inbox {
    /// Open one frame; a whole message when its last piece arrives.
    pub fn push(&mut self, session: &mut Session, frame: &[u8]) -> anyhow::Result<Option<Vec<u8>>> {
        let plain = session.open(frame)?;
        let (&more, rest) = plain.split_first().ok_or_else(|| anyhow!("empty frame"))?;
        if self.buf.len() + rest.len() > MAX_TOTAL {
            self.buf.clear();
            bail!("message over {MAX_TOTAL} bytes");
        }
        self.buf.extend_from_slice(rest);
        Ok(match more {
            0 => Some(std::mem::take(&mut self.buf)),
            1 => None,
            _ => bail!("bad frame"),
        })
    }
}

fn builder<'a>(psk: &'a [u8; 32], prologue: &'a [u8]) -> anyhow::Result<snow::Builder<'a>> {
    Ok(snow::Builder::new(PATTERN.parse()?).psk(0, psk)?.prologue(prologue)?)
}

/// The dialling side: send [`Initiator::first`], then [`Initiator::finish`]
/// with the answer. `prologue` names the protocol and its version; both
/// sides must use the same, or the handshake fails.
pub struct Initiator {
    hs: snow::HandshakeState,
}

impl Initiator {
    pub fn start(psk: &[u8; 32], prologue: &[u8]) -> anyhow::Result<(Self, Vec<u8>)> {
        let mut hs = builder(psk, prologue)?.build_initiator()?;
        let mut buf = vec![0u8; 256];
        let n = hs.write_message(&[], &mut buf)?;
        buf.truncate(n);
        Ok((Self { hs }, buf))
    }

    pub fn finish(mut self, answer: &[u8]) -> anyhow::Result<Session> {
        let mut payload = vec![0u8; answer.len()];
        self.hs.read_message(answer, &mut payload).map_err(|_| anyhow!("wrong fleet password (or another version)"))?;
        Ok(Session { t: self.hs.into_transport_mode()? })
    }
}

/// The answering side: from the first message to a session and the answer.
pub fn respond(psk: &[u8; 32], prologue: &[u8], first: &[u8]) -> anyhow::Result<(Session, Vec<u8>)> {
    let mut hs = builder(psk, prologue)?.build_responder()?;
    let mut payload = vec![0u8; first.len()];
    hs.read_message(first, &mut payload).map_err(|_| anyhow!("wrong fleet password (or another version)"))?;
    let mut buf = vec![0u8; 256];
    let n = hs.write_message(&[], &mut buf)?;
    buf.truncate(n);
    Ok((Session { t: hs.into_transport_mode()? }, buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(a: &Password, b: &Password, pa: &[u8], pb: &[u8]) -> anyhow::Result<(Session, Session)> {
        let (ka, kb) = (a.key()?, b.key()?);
        let (init, first) = Initiator::start(&ka, pa)?;
        let (resp, answer) = respond(&kb, pb, &first)?;
        Ok((init.finish(&answer)?, resp))
    }

    #[test]
    fn passwords_are_generated_shown_and_read_back() {
        let p = Password::generate();
        let shown = p.display();
        assert_eq!(shown.len(), 19);
        assert_eq!(Password::parse(&shown.to_lowercase().replace('-', " ")).unwrap(), p);
        assert!(Password::parse("too-short").is_err());
        assert!(!format!("{p:?}").contains(&p.0), "never in logs");
    }

    #[test]
    fn same_password_talks_both_ways() {
        let p = Password::generate();
        let (mut a, mut b) = pair(&p, &p, b"v1", b"v1").unwrap();
        let m = a.seal(b"hello").unwrap();
        assert_ne!(&m[..], b"hello");
        assert_eq!(b.open(&m).unwrap(), b"hello");
        assert_eq!(a.open(&b.seal(b"back").unwrap()).unwrap(), b"back");
        // A replayed or tampered message is refused.
        assert!(b.open(&m).is_err());
    }

    #[test]
    fn big_messages_are_split_and_put_back_together() {
        let p = Password::generate();
        let (mut a, mut b) = pair(&p, &p, b"v1", b"v1").unwrap();
        let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let frames = a.seal_message(&big).unwrap();
        assert_eq!(frames.len(), 4);
        assert!(frames.iter().all(|f| f.len() <= MAX_MSG));
        let mut inbox = Inbox::default();
        let mut got = None;
        for f in &frames {
            got = inbox.push(&mut b, f).unwrap();
        }
        assert_eq!(got.unwrap(), big);
        // Small and empty messages are one frame.
        let f = a.seal_message(b"").unwrap();
        assert_eq!(inbox.push(&mut b, &f[0]).unwrap().unwrap(), b"");
        assert!(a.seal_message(&vec![0; MAX_TOTAL + 1]).is_err());
    }

    #[test]
    fn wrong_password_or_version_fails() {
        let (p, q) = (Password::generate(), Password::generate());
        assert!(pair(&p, &q, b"v1", b"v1").is_err());
        assert!(pair(&p, &p, b"v1", b"v2").is_err());
    }

    #[test]
    fn the_password_file_round_trips() {
        let dir = std::env::temp_dir().join(format!("hh-link-{}", rand::random::<u32>()));
        let path = dir.join("fleet-password");
        assert!(Password::load(&path).unwrap().is_none());
        let p = Password::generate();
        p.save(&path).unwrap();
        assert_eq!(Password::load(&path).unwrap(), Some(p));
        let _ = std::fs::remove_dir_all(dir);
    }
}
