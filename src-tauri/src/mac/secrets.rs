//! The device token and the offline-queue key live in the macOS Keychain only.

use rand_free::random_key;
use std::path::Path;

const SERVICE: &str = "NiftyHubWorkforce";

fn entry(user: &str) -> keyring::Result<keyring::Entry> {
    keyring::Entry::new(SERVICE, user)
}

pub fn load_token() -> Option<String> {
    entry("device_token").ok()?.get_password().ok().filter(|t| !t.is_empty())
}

pub fn save_token(token: &str) -> anyhow::Result<()> {
    entry("device_token")?.set_password(token).map_err(|e| anyhow::anyhow!("could not save the device token to the Keychain: {e}"))
}

pub fn delete_token() {
    if let Ok(e) = entry("device_token") {
        let _ = e.delete_credential();
    }
}

pub fn delete_queue_key() {
    if let Ok(e) = entry("queue_key") {
        let _ = e.delete_credential();
    }
}

fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn from_hex(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Loads the queue key from the Keychain, or creates one. `fresh` means any existing queue can't
/// be decrypted and should be discarded. (`_path` is used on Windows only.)
pub fn load_or_create_key(_path: &Path) -> anyhow::Result<([u8; 32], bool)> {
    let e = entry("queue_key")?;
    if let Some(k) = e.get_password().ok().and_then(|s| from_hex(&s)) {
        return Ok((k, false));
    }
    let k = random_key();
    e.set_password(&to_hex(&k)).map_err(|err| anyhow::anyhow!("could not save the queue key to the Keychain: {err}"))?;
    Ok((k, true))
}

mod rand_free {
    pub fn random_key() -> [u8; 32] {
        agent_core::crypto::Cipher::random_key()
    }
}
