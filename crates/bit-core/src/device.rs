//! Binding the bit.cloud token to the machine that logged in:
//!
//! - a machine id: a hash of the OS's own machine identifier, sent at login (`machineId`) and with every
//!   authenticated request (`X-Bit-Machine-Id`);
//! - a signing key: a P-256 key made at login and kept in the OS credential store (keychain.rs; a 0600 file where
//!   there's none). Its public key goes to bit.cloud at login (`devicePublicKey`); every authenticated request
//!   carries a signature over its method, path, a timestamp, a nonce and the token's hash. bit.cloud rejects a
//!   bound token whose request isn't signed by its key - a copied token alone is useless elsewhere.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::EncodePublicKey;
use sha2::{Digest, Sha256};

/// the signed string's first line: a new format gets a new version
const SIG_VERSION: &str = "bitx-sig-v1";
/// `deviceKeyAlg` at login: ECDSA P-256 with SHA-256
pub const KEY_ALG: &str = "ES256";

pub const HEADER_MACHINE_ID: &str = "X-Bit-Machine-Id";
pub const HEADER_TIMESTAMP: &str = "X-Bit-Sig-Timestamp";
pub const HEADER_NONCE: &str = "X-Bit-Sig-Nonce";
pub const HEADER_SIGNATURE: &str = "X-Bit-Signature";

// ---- machine id

/// This machine's id as bit.cloud sees it: hex sha256 of `bitx-machine-id:v1:` + the OS's machine identifier
/// (macOS IOPlatformUUID, Windows MachineGuid, Linux /etc/machine-id), lower-cased - the raw identifier never
/// leaves the machine. None when the OS doesn't tell. Read once per process.
pub fn machine_id() -> Option<String> {
    static ID: OnceLock<Option<String>> = OnceLock::new();
    ID.get_or_init(|| raw_machine_id().map(|raw| hash_machine_id(&raw)))
        .clone()
}

fn hash_machine_id(raw: &str) -> String {
    format!(
        "{:x}",
        Sha256::digest(format!("bitx-machine-id:v1:{}", raw.trim().to_lowercase()))
    )
}

#[cfg(target_os = "macos")]
fn raw_machine_id() -> Option<String> {
    // `"IOPlatformUUID" = "XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX"`
    let out = std::process::Command::new("/usr/sbin/ioreg")
        .args(["-rd1", "-c", "IOPlatformExpertDevice"])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().find(|l| l.contains("\"IOPlatformUUID\""))?;
    let value = line.split('=').nth(1)?.trim().trim_matches('"').to_string();
    (!value.is_empty()).then_some(value)
}

#[cfg(windows)]
fn raw_machine_id() -> Option<String> {
    // `    MachineGuid    REG_SZ    xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`
    let out = std::process::Command::new("reg")
        .args([
            "query",
            r"HKLM\SOFTWARE\Microsoft\Cryptography",
            "/v",
            "MachineGuid",
            "/reg:64",
        ])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().find(|l| l.contains("MachineGuid"))?;
    line.split_whitespace()
        .last()
        .map(String::from)
        .filter(|v| !v.is_empty())
}

#[cfg(not(any(target_os = "macos", windows)))]
fn raw_machine_id() -> Option<String> {
    ["/etc/machine-id", "/var/lib/dbus/machine-id"]
        .iter()
        .find_map(|p| std::fs::read_to_string(p).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

// ---- the signing key

/// the key, read once per process (None inside: no key on this machine)
static KEY: Mutex<Option<Option<SigningKey>>> = Mutex::new(None);

/// Where the key lives without an OS credential store: bitx's config dir, readable by the user only.
fn key_file() -> PathBuf {
    crate::remote::GlobalConfig::config_dir().join("device-key")
}

/// This machine's signing key, if a login made one.
pub fn signing_key() -> Option<SigningKey> {
    let mut cached = KEY.lock().unwrap();
    if let Some(k) = &*cached {
        return k.clone();
    }
    let stored = if crate::keychain::enabled() {
        crate::keychain::get(crate::keychain::DEVICE_KEY_ACCOUNT)
    } else {
        std::fs::read_to_string(key_file()).ok()
    };
    let key = stored
        .and_then(|s| B64.decode(s.trim()).ok())
        .and_then(|b| SigningKey::from_slice(&b).ok());
    *cached = Some(key.clone());
    key
}

/// A new signing key for a login - in memory: `save_key` keeps it once the login succeeds (an abandoned login must
/// not replace the key the current token is bound to).
pub fn generate_key() -> SigningKey {
    SigningKey::random(&mut rand_core::OsRng)
}

/// Keeps a login's key as this machine's, replacing any old one: in the OS store, else the 0600 file.
pub fn save_key(key: &SigningKey) -> Result<()> {
    let encoded = B64.encode(key.to_bytes());
    if crate::keychain::enabled() {
        crate::keychain::set(crate::keychain::DEVICE_KEY_ACCOUNT, &encoded)
            .context("saving this machine's signing key")?;
    } else {
        write_private_file(&key_file(), &encoded)?;
    }
    *KEY.lock().unwrap() = Some(Some(key.clone()));
    Ok(())
}

/// Removes this machine's signing key (logout); none is no error.
pub fn delete_key() -> Result<()> {
    crate::keychain::delete(crate::keychain::DEVICE_KEY_ACCOUNT)?;
    match std::fs::remove_file(key_file()) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    *KEY.lock().unwrap() = Some(None);
    Ok(())
}

/// The public key bit.cloud binds the token to: base64url (no padding) of its SubjectPublicKeyInfo DER.
pub fn public_key(key: &SigningKey) -> Result<String> {
    let der = key
        .verifying_key()
        .to_public_key_der()
        .map_err(|e| anyhow::anyhow!("encoding the public key: {e}"))?;
    Ok(B64.encode(der.as_bytes()))
}

fn write_private_file(path: &std::path::Path, contents: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(contents.as_bytes())?;
    }
    #[cfg(not(unix))]
    std::fs::write(path, contents)?;
    Ok(())
}

// ---- signing requests

/// A bit.cloud request with the token: `Authorization: Bearer`, and the headers binding it to this machine.
pub fn authorize<T>(
    mut req: ureq::RequestBuilder<T>,
    method: &str,
    url: &str,
    token: &str,
) -> ureq::RequestBuilder<T> {
    req = req.header("Authorization", &format!("Bearer {token}"));
    for (name, value) in auth_headers(method, url, token) {
        req = req.header(name, &value);
    }
    req
}

/// The headers that bind an authenticated request to this machine: the machine id, and - when a login made a key -
/// the timestamp, nonce and signature. Empty when there's neither.
pub fn auth_headers(method: &str, url: &str, token: &str) -> Vec<(&'static str, String)> {
    let mut headers = Vec::new();
    if let Some(id) = machine_id() {
        headers.push((HEADER_MACHINE_ID, id));
    }
    if let Some(key) = signing_key() {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
            .to_string();
        let mut nonce = [0u8; 16];
        rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut nonce);
        let nonce = B64.encode(nonce);
        let signature: Signature =
            key.sign(signing_input(method, url, &timestamp, &nonce, token).as_bytes());
        headers.push((HEADER_TIMESTAMP, timestamp));
        headers.push((HEADER_NONCE, nonce));
        headers.push((HEADER_SIGNATURE, B64.encode(signature.to_bytes())));
    }
    headers
}

/// What's signed, one field per line:
/// `bitx-sig-v1`, the method (upper-case), the path and query (no scheme, host or fragment), the unix timestamp in
/// seconds, the nonce, and base64url(sha256(token)).
pub fn signing_input(method: &str, url: &str, timestamp: &str, nonce: &str, token: &str) -> String {
    let token_hash = B64.encode(Sha256::digest(token.as_bytes()));
    format!(
        "{SIG_VERSION}\n{}\n{}\n{timestamp}\n{nonce}\n{token_hash}",
        method.to_ascii_uppercase(),
        path_and_query(url)
    )
}

/// `https://host:1/a/b?c=d#e` → `/a/b?c=d`; a URL without a path → `/`.
fn path_and_query(url: &str) -> &str {
    let after_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
    let path = after_scheme.find('/').map_or("/", |i| &after_scheme[i..]);
    path.split('#').next().unwrap_or("/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::signature::Verifier;

    #[test]
    fn paths() {
        assert_eq!(
            path_and_query("https://api.v2.bit.cloud/graphql"),
            "/graphql"
        );
        assert_eq!(
            path_and_query("http://127.0.0.1:8080/a/b?c=d#frag"),
            "/a/b?c=d"
        );
        assert_eq!(path_and_query("https://bit.cloud"), "/");
    }

    #[test]
    fn signature_verifies_against_the_public_key() {
        let key = SigningKey::random(&mut rand_core::OsRng);
        let input = signing_input(
            "post",
            "https://api.v2.bit.cloud/graphql?x=1",
            "1700000000",
            "bm9uY2U",
            "tok",
        );
        assert_eq!(input.lines().nth(1), Some("POST"));
        assert_eq!(input.lines().nth(2), Some("/graphql?x=1"));
        let sig: Signature = key.sign(input.as_bytes());
        let decoded =
            Signature::from_slice(&B64.decode(B64.encode(sig.to_bytes())).unwrap()).unwrap();
        assert!(key
            .verifying_key()
            .verify(input.as_bytes(), &decoded)
            .is_ok());
        assert!(!public_key(&key).unwrap().is_empty());
    }

    #[test]
    fn machine_id_is_a_salted_hash() {
        assert_eq!(hash_machine_id(" ABC \n"), hash_machine_id("abc"));
        assert_eq!(hash_machine_id("abc").len(), 64);
    }
}
