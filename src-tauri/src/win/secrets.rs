//! The device token lives only in Windows Credential Manager. The offline-store key is wrapped
//! with DPAPI (current user), so the encrypted queue can't be read by another account or machine.

use anyhow::{bail, Context};
use std::path::Path;
use windows::core::w;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};

/// Credential Manager target name. Also used by the uninstaller (`cmdkey /delete:`).
pub const CREDENTIAL_TARGET: &str = "NiftyHubWorkforce/device_token";
const SERVICE: &str = "NiftyHubWorkforce";
const USER: &str = "device_token";
const ENTROPY: &[u8] = b"ai.niftyhub.workforce/queue-key/v1";

fn entry() -> keyring::Result<keyring::Entry> {
    keyring::Entry::new_with_target(CREDENTIAL_TARGET, SERVICE, USER)
}

pub fn load_token() -> Option<String> {
    entry().ok()?.get_password().ok().filter(|t| !t.is_empty())
}

pub fn save_token(token: &str) -> anyhow::Result<()> {
    entry()?.set_password(token).context("could not save the device token to Credential Manager")
}

pub fn delete_token() {
    if let Ok(e) = entry() {
        let _ = e.delete_credential();
    }
}

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 }
}

pub fn protect(data: &[u8]) -> anyhow::Result<Vec<u8>> {
    unsafe {
        let input = blob(data);
        let entropy = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB::default();
        CryptProtectData(&input, w!("Nifty Hub Workforce"), Some(&entropy), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)?;
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as *mut _)));
        Ok(v)
    }
}

pub fn unprotect(data: &[u8]) -> anyhow::Result<Vec<u8>> {
    unsafe {
        let input = blob(data);
        let entropy = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB::default();
        CryptUnprotectData(&input, None, Some(&entropy), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)?;
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as *mut _)));
        Ok(v)
    }
}

/// Loads the queue key, or creates one. Returns `(key, fresh)`; `fresh` means any existing queue
/// can't be decrypted and should be discarded.
pub fn load_or_create_key(path: &Path) -> anyhow::Result<([u8; 32], bool)> {
    if let Ok(sealed) = std::fs::read(path) {
        match unprotect(&sealed) {
            Ok(k) if k.len() == 32 => {
                let mut key = [0u8; 32];
                key.copy_from_slice(&k);
                return Ok((key, false));
            }
            _ => log::warn!("queue key could not be unwrapped; starting a new queue"),
        }
    }
    let key = agent_core::crypto::Cipher::random_key();
    let sealed = protect(&key)?;
    if sealed.is_empty() {
        bail!("DPAPI returned nothing");
    }
    std::fs::write(path, sealed)?;
    Ok((key, true))
}

/// The Windows queue key is a DPAPI-wrapped file in the data folder, removed with that folder.
pub fn delete_queue_key() {}
