//! Secrets in the OS credential store: the macOS Keychain, the Windows Credential Manager. `bitx login` saves the
//! bit.cloud token and this machine's signing key (device.rs) here instead of a file; reading the token falls back
//! to the store when the config has none (see `GlobalConfig::token`).
//!
//! Opt-in for now (`BITX_KEYCHAIN=1`): bitx's builds aren't signed yet, and macOS ties a keychain item's access to the
//! exact binary - every rebuild or update asked again, twice (the token and the device key) - while the legacy CLI's
//! plain-text token stays in its config anyway. On by default once release binaries are signed.
//!
//! Off - the secrets go to files in bitx's config dir - without the opt-in, on Linux (no store without D-Bus), in CI
//! (`CI` set: a token comes from `BIT_CLOUD_TOKEN` / `BIT_CONFIG_USER_TOKEN` there, and a test's private HOME must never see the user's own
//! secrets), with an isolated globals dir (`BIT_GLOBALS_DIR`), and with `BITX_NO_KEYCHAIN=1`.

use std::collections::HashMap;
use std::sync::Mutex;

use anyhow::Result;

#[cfg(any(target_os = "macos", windows))]
const SERVICE: &str = "bitx";
pub const TOKEN_ACCOUNT: &str = "bit.cloud token";
pub const DEVICE_KEY_ACCOUNT: &str = "bit.cloud device key";

/// values read once per process (a store read can cost milliseconds, and the token is asked for often)
static CACHE: Mutex<Option<HashMap<&'static str, Option<String>>>> = Mutex::new(None);

/// Whether secrets are kept in the OS store on this machine and in this process.
pub fn enabled() -> bool {
    cfg!(any(target_os = "macos", windows))
        && std::env::var_os("CI").is_none()
        && std::env::var_os("BIT_GLOBALS_DIR").is_none()
        && std::env::var("BITX_NO_KEYCHAIN").map_or(true, |v| v.is_empty() || v == "0")
        && std::env::var("BITX_KEYCHAIN").is_ok_and(|v| !v.is_empty() && v != "0")
}

/// A stored secret; None when there's none, the store is off, or it can't be read.
pub fn get(account: &'static str) -> Option<String> {
    if !enabled() {
        return None;
    }
    let mut cache = CACHE.lock().unwrap();
    let cache = cache.get_or_insert_with(HashMap::new);
    if let Some(v) = cache.get(account) {
        return v.clone();
    }
    let v = read(account).ok().flatten().filter(|v| !v.is_empty());
    cache.insert(account, v.clone());
    v
}

/// Saves a secret. Fails when the store is off or refuses.
pub fn set(account: &'static str, value: &str) -> Result<()> {
    anyhow::ensure!(enabled(), "the OS credential store isn't used here");
    write(account, value)?;
    CACHE
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .insert(account, Some(value.to_string()));
    Ok(())
}

/// Removes a secret; none stored is no error.
pub fn delete(account: &'static str) -> Result<()> {
    if !enabled() {
        return Ok(());
    }
    remove(account)?;
    CACHE
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .insert(account, None);
    Ok(())
}

pub fn token() -> Option<String> {
    get(TOKEN_ACCOUNT)
}

pub fn set_token(token: &str) -> Result<()> {
    set(TOKEN_ACCOUNT, token)
}

pub fn delete_token() -> Result<()> {
    delete(TOKEN_ACCOUNT)
}

#[cfg(any(target_os = "macos", windows))]
fn entry(account: &str) -> Result<keyring::Entry> {
    Ok(keyring::Entry::new(SERVICE, account)?)
}

#[cfg(any(target_os = "macos", windows))]
fn read(account: &str) -> Result<Option<String>> {
    match entry(account)?.get_password() {
        Ok(v) => Ok(Some(v)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[cfg(any(target_os = "macos", windows))]
fn write(account: &str, value: &str) -> Result<()> {
    Ok(entry(account)?.set_password(value)?)
}

#[cfg(any(target_os = "macos", windows))]
fn remove(account: &str) -> Result<()> {
    match entry(account)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn read(_account: &str) -> Result<Option<String>> {
    Ok(None)
}

#[cfg(not(any(target_os = "macos", windows)))]
fn write(_account: &str, _value: &str) -> Result<()> {
    anyhow::bail!("no OS credential store on this platform")
}

#[cfg(not(any(target_os = "macos", windows)))]
fn remove(_account: &str) -> Result<()> {
    Ok(())
}
