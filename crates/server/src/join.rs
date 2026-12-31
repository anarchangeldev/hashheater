//! Join a fleet by approving it on a machine that's already in it, with no
//! password to type: both screens show the same 6 digits, the person
//! compares them and approves on the member, which then hands over the
//! fleet password, encrypted.
//!
//! Short authentication string with commit-then-reveal (as in Matrix's SAS
//! verification): the joiner commits to its key before it sees the
//! member's, so a machine in the middle can't search for keys that make
//! both screens show the same digits. Its chance is one in a million per
//! try, and the member allows one try per request.
//!
//! 1. joiner → member: commitment = H(joiner's key)
//! 2. member → joiner: member's key
//! 3. joiner → member: joiner's key (the member checks the commitment)
//! 4. both: X25519 → shared secret → 6 digits and a one-time key, which
//!    then opens a Noise session (see `link`) to carry the password.

use anyhow::{anyhow, ensure};
use curve25519_dalek::montgomery::MontgomeryPoint;
use sha2::{Digest, Sha256};

pub type Key = [u8; 32];

fn sha(parts: &[&[u8]]) -> Key {
    let mut h = Sha256::new();
    for p in parts {
        h.update((p.len() as u32).to_be_bytes());
        h.update(p);
    }
    h.finalize().into()
}

fn keypair() -> (Key, Key) {
    let sk: Key = rand::random();
    (sk, MontgomeryPoint::mul_base_clamped(sk).to_bytes())
}

/// What both sides end with: the digits to compare and the one-time key.
#[derive(Clone, PartialEq, Eq)]
pub struct Agreed {
    /// Six digits, e.g. "042317".
    pub digits: String,
    /// Pre-shared key for the session that carries the password.
    pub key: Key,
}

impl std::fmt::Debug for Agreed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Agreed({})", self.digits)
    }
}

fn agree(shared: MontgomeryPoint, joiner: &Key, member: &Key) -> anyhow::Result<Agreed> {
    let s = shared.to_bytes();
    // A low-order key gives an all-zero secret: refuse it.
    ensure!(s != [0u8; 32], "bad key");
    let d = sha(&[b"hashheater-join-digits-1", &s, joiner, member]);
    let n = u32::from_be_bytes([d[0], d[1], d[2], d[3]]) % 1_000_000;
    Ok(Agreed { digits: format!("{n:06}"), key: sha(&[b"hashheater-join-key-1", &s, joiner, member]) })
}

/// The joining machine's side.
pub struct Joiner {
    sk: Key,
    pk: Key,
}

impl Joiner {
    /// Step 1: start, and the commitment to send.
    pub fn start() -> (Self, Key) {
        let (sk, pk) = keypair();
        let commit = sha(&[b"hashheater-join-commit-1", &pk]);
        (Self { sk, pk }, commit)
    }

    /// Step 3: given the member's key, what to reveal and what was agreed.
    pub fn reveal(self, member_pk: &Key) -> anyhow::Result<(Key, Agreed)> {
        let shared = MontgomeryPoint(*member_pk).mul_clamped(self.sk);
        Ok((self.pk, agree(shared, &self.pk, member_pk)?))
    }
}

/// The member's side of one request.
pub struct Member {
    sk: Key,
    pk: Key,
    commit: Key,
}

impl Member {
    /// Step 2: given the joiner's commitment, this member's key to send.
    pub fn answer(commit: Key) -> (Self, Key) {
        let (sk, pk) = keypair();
        (Self { sk, pk, commit }, pk)
    }

    /// Step 4: the joiner's revealed key must match its commitment.
    pub fn finish(self, joiner_pk: &Key) -> anyhow::Result<Agreed> {
        if sha(&[b"hashheater-join-commit-1", joiner_pk]) != self.commit {
            return Err(anyhow!("the key doesn't match what was promised"));
        }
        let shared = MontgomeryPoint(*joiner_pk).mul_clamped(self.sk);
        agree(shared, joiner_pk, &self.pk)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_agree() {
        let (j, commit) = Joiner::start();
        let (m, m_pk) = Member::answer(commit);
        let (j_pk, on_joiner) = j.reveal(&m_pk).unwrap();
        let on_member = m.finish(&j_pk).unwrap();
        assert_eq!(on_joiner, on_member);
        assert_eq!(on_joiner.digits.len(), 6);
    }

    #[test]
    fn a_switched_key_is_caught() {
        let (_j, commit) = Joiner::start();
        let (m, _) = Member::answer(commit);
        let (_, other_pk) = keypair();
        assert!(m.finish(&other_pk).is_err(), "not the promised key");
    }

    #[test]
    fn a_machine_in_the_middle_sees_other_digits() {
        // It talks to both sides with its own keys; the digits differ
        // (except by a one-in-a-million chance).
        let (j, commit_j) = Joiner::start();
        let (mallory_j, commit_mallory) = Joiner::start();
        let (m, m_pk) = Member::answer(commit_mallory);
        let (mallory_m, mallory_pk_for_j) = Member::answer(commit_j);
        let (j_pk, on_joiner) = j.reveal(&mallory_pk_for_j).unwrap();
        let (mallory_pk, _) = mallory_j.reveal(&m_pk).unwrap();
        let on_member = m.finish(&mallory_pk).unwrap();
        let _ = mallory_m.finish(&j_pk).unwrap();
        assert_ne!(on_joiner.digits, on_member.digits);
        assert_ne!(on_joiner.key, on_member.key);
    }

    #[test]
    fn a_zero_key_is_refused() {
        let (j, _) = Joiner::start();
        assert!(j.reveal(&[0u8; 32]).is_err());
    }
}
