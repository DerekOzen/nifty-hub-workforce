//! AES-256-GCM for everything the offline store keeps. The key itself is protected with
//! Windows DPAPI by the app layer, so it can only be unwrapped by the same Windows user.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use rand::RngCore;

pub const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;

#[derive(Clone)]
pub struct Cipher(Aes256Gcm);

impl Cipher {
    pub fn new(key: &[u8; KEY_LEN]) -> Self {
        Self(Aes256Gcm::new(key.into()))
    }

    pub fn random_key() -> [u8; KEY_LEN] {
        let mut k = [0u8; KEY_LEN];
        rand::thread_rng().fill_bytes(&mut k);
        k
    }

    pub fn seal(&self, plain: &[u8]) -> Vec<u8> {
        let mut nonce = [0u8; NONCE_LEN];
        rand::thread_rng().fill_bytes(&mut nonce);
        let ct = self.0.encrypt(Nonce::from_slice(&nonce), plain).expect("AES-GCM encryption cannot fail");
        let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        out
    }

    pub fn open(&self, sealed: &[u8]) -> anyhow::Result<Vec<u8>> {
        if sealed.len() < NONCE_LEN + 16 {
            anyhow::bail!("sealed value too short");
        }
        let (n, ct) = sealed.split_at(NONCE_LEN);
        self.0.decrypt(Nonce::from_slice(n), ct).map_err(|_| anyhow::anyhow!("could not decrypt stored value"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn round_trip_and_tamper_detection() {
        let c = Cipher::new(&Cipher::random_key());
        let s = c.seal(b"hello");
        assert_eq!(c.open(&s).unwrap(), b"hello");
        let mut bad = s.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(c.open(&bad).is_err());
        let other = Cipher::new(&Cipher::random_key());
        assert!(other.open(&s).is_err());
    }
}
