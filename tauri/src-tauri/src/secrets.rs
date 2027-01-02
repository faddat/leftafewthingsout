//! On-device credential store for BYO-LLM keys and tokens.
//!
//! Keys never leave the device and never reach the hub; here they also never sit in the
//! webview's localStorage. Backends, best-first:
//!
//! * macOS / iOS   — Keychain (`keyring` apple-native store)
//! * Windows       — Credential Manager (`windows-native`)
//! * Android       — Android Keystore-backed store (`android-native-keyring-store`)
//! * Linux         — Secret Service over D-Bus (`zbus-secret-service-keyring-store`);
//!                   inside a Flatpak without `--talk-name=org.freedesktop.secrets` this is
//!                   unavailable, so we fall back to an authenticated 0600 file in the app
//!                   data dir (machine/app-bound SHA-256 counter-mode XOR + HMAC-SHA256 tag).
//!
//! The fallback is reported as `"file"` with `secure: false` by [`backend`] so the UI can warn:
//! the file format provides obfuscation and tamper/relocation detection, not OS keychain/hardware
//! isolation. Legacy plaintext fallback files from earlier versions are still read on upgrade.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use rand::Rng;
use sha2::{Digest, Sha256};

pub const SERVICE: &str = "com.faddat.leftafewthingsout";
const RECORD_PREFIX: &str = "LAFTO-SEC-V1:";
const NONCE_LEN: usize = 16;
const MAC_LEN: usize = 32;

#[derive(Clone, Debug, serde::Serialize, PartialEq, Eq)]
pub struct SecretBackend {
    pub kind: &'static str,
    pub secure: bool,
    pub detail: String,
}

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("invalid secret key name (use a-z A-Z 0-9 . _ -, max 96 chars)")]
    BadName,
    #[error("secret record failed integrity verification")]
    Tampered,
    #[error("secret store unavailable: {0}")]
    Store(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

static BASE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Call once at startup with Tauri's `app_data_dir()` so the file fallback lives in the
/// app-private directory on every platform (incl. Android/iOS sandboxes).
pub fn init(base: PathBuf) {
    let _ = BASE_DIR.set(base);
}

fn validate_name(name: &str) -> Result<(), SecretError> {
    let ok = !name.is_empty()
        && name.len() <= 96
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(SecretError::BadName)
    }
}

fn fallback_dir() -> Result<PathBuf, SecretError> {
    let base = match BASE_DIR.get() {
        Some(b) => b.clone(),
        None => std::env::var_os("LAFTO_DATA_DIR")
            .map(PathBuf::from)
            .or_else(dirs::data_local_dir)
            .ok_or_else(|| SecretError::Store("no app data directory".into()))?,
    };
    let dir = base.join("secrets");
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(dir)
}

/// Filename is a hash so it never reveals which provider the secret is for.
fn fallback_path_in(dir: &Path, name: &str) -> PathBuf {
    let digest = Sha256::digest(name.as_bytes());
    dir.join(format!("{}.secret", hex::encode(digest)))
}

fn fallback_path(name: &str) -> Result<PathBuf, SecretError> {
    Ok(fallback_path_in(&fallback_dir()?, name))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Standard RFC 2104 HMAC-SHA256 using only `sha2::Sha256`.
fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK_LEN: usize = 64;
    let mut block_key = [0u8; BLOCK_LEN];
    if key.len() > BLOCK_LEN {
        let hashed = Sha256::digest(key);
        block_key[..32].copy_from_slice(&hashed);
    } else {
        block_key[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK_LEN];
    let mut opad = [0x5cu8; BLOCK_LEN];
    for i in 0..BLOCK_LEN {
        ipad[i] ^= block_key[i];
        opad[i] ^= block_key[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    outer.finalize().into()
}

/// Derive a deterministic machine/app-bound 32-byte master key for fallback file records.
fn machine_app_key(dir: &Path) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"lafto-secrets-v1-master\0");
    h.update(SERVICE.as_bytes());
    h.update(b"\0");
    h.update(std::env::consts::OS.as_bytes());
    h.update(b"\0");
    h.update(std::env::consts::ARCH.as_bytes());
    h.update(b"\0");
    let canonical_dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    h.update(canonical_dir.to_string_lossy().as_bytes());
    h.update(b"\0");
    for id_path in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
        if let Ok(id) = std::fs::read_to_string(id_path) {
            let trimmed = id.trim();
            if !trimmed.is_empty() {
                h.update(trimmed.as_bytes());
                break;
            }
        }
    }
    h.update(b"\0");
    for var in ["USER", "USERNAME", "HOSTNAME", "COMPUTERNAME"] {
        if let Some(val) = std::env::var_os(var) {
            h.update(var.as_bytes());
            h.update(b"=");
            h.update(val.to_string_lossy().as_bytes());
            h.update(b"\0");
        }
    }
    h.finalize().into()
}

fn derive_record_keys(dir: &Path, name: &str) -> ([u8; 32], [u8; 32]) {
    let master = machine_app_key(dir);
    let mut enc_label = Vec::with_capacity(4 + name.len());
    enc_label.extend_from_slice(b"enc\0");
    enc_label.extend_from_slice(name.as_bytes());

    let mut mac_label = Vec::with_capacity(4 + name.len());
    mac_label.extend_from_slice(b"mac\0");
    mac_label.extend_from_slice(name.as_bytes());

    (hmac_sha256(&master, &enc_label), hmac_sha256(&master, &mac_label))
}

fn xor_keystream(enc_key: &[u8; 32], nonce: &[u8; NONCE_LEN], input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    for (ctr, chunk) in input.chunks(32).enumerate() {
        let mut h = Sha256::new();
        h.update(b"lafto-sec-v1-ks\0");
        h.update(enc_key);
        h.update(nonce);
        h.update((ctr as u32).to_be_bytes());
        let block = h.finalize();
        for (&b, &k) in chunk.iter().zip(block.iter()) {
            out.push(b ^ k);
        }
    }
    out
}

fn compute_record_mac(mac_key: &[u8; 32], name: &str, nonce: &[u8; NONCE_LEN], ciphertext: &[u8]) -> [u8; MAC_LEN] {
    let mut msg = Vec::with_capacity(RECORD_PREFIX.len() + 4 + name.len() + NONCE_LEN + 4 + ciphertext.len());
    msg.extend_from_slice(RECORD_PREFIX.as_bytes());
    msg.extend_from_slice(&(name.len() as u32).to_be_bytes());
    msg.extend_from_slice(name.as_bytes());
    msg.extend_from_slice(nonce);
    msg.extend_from_slice(&(ciphertext.len() as u32).to_be_bytes());
    msg.extend_from_slice(ciphertext);
    hmac_sha256(mac_key, &msg)
}

fn seal_record(dir: &Path, name: &str, plaintext: &str) -> String {
    let mut nonce = [0u8; NONCE_LEN];
    rand::rng().fill_bytes(&mut nonce);
    let (enc_key, mac_key) = derive_record_keys(dir, name);
    let ciphertext = xor_keystream(&enc_key, &nonce, plaintext.as_bytes());
    let tag = compute_record_mac(&mac_key, name, &nonce, &ciphertext);
    format!("{RECORD_PREFIX}{}:{}:{}", hex::encode(nonce), hex::encode(&ciphertext), hex::encode(tag))
}

fn open_record(dir: &Path, name: &str, stored: &str) -> Result<String, SecretError> {
    let Some(body) = stored.strip_prefix(RECORD_PREFIX) else {
        // Backwards compatibility: read legacy unprefixed plaintext fallback files on upgrade.
        return Ok(stored.to_string());
    };
    let parts: Vec<&str> = body.trim_end_matches(['\r', '\n']).split(':').collect();
    if parts.len() != 3 {
        return Err(SecretError::Tampered);
    }
    let nonce_vec = hex::decode(parts[0]).map_err(|_| SecretError::Tampered)?;
    let ciphertext = hex::decode(parts[1]).map_err(|_| SecretError::Tampered)?;
    let tag_vec = hex::decode(parts[2]).map_err(|_| SecretError::Tampered)?;
    let nonce: [u8; NONCE_LEN] = nonce_vec.try_into().map_err(|_| SecretError::Tampered)?;
    let tag: [u8; MAC_LEN] = tag_vec.try_into().map_err(|_| SecretError::Tampered)?;

    let (enc_key, mac_key) = derive_record_keys(dir, name);
    let expected_tag = compute_record_mac(&mac_key, name, &nonce, &ciphertext);
    if !constant_time_eq(&expected_tag, &tag) {
        return Err(SecretError::Tampered);
    }
    let plaintext = xor_keystream(&enc_key, &nonce, &ciphertext);
    String::from_utf8(plaintext).map_err(|_| SecretError::Tampered)
}

fn write_private_file(path: &Path, content: &[u8]) -> Result<(), SecretError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(content)?;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)?;
        f.write_all(content)?;
    }
    Ok(())
}

fn file_set_in(dir: &Path, name: &str, value: &str) -> Result<(), SecretError> {
    let path = fallback_path_in(dir, name);
    let sealed = seal_record(dir, name, value);
    write_private_file(&path, sealed.as_bytes())
}

fn file_get_in(dir: &Path, name: &str) -> Result<Option<String>, SecretError> {
    match std::fs::read_to_string(fallback_path_in(dir, name)) {
        Ok(raw) => open_record(dir, name, &raw).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn file_set(name: &str, value: &str) -> Result<(), SecretError> {
    let dir = fallback_dir()?;
    file_set_in(&dir, name, value)
}

fn file_get(name: &str) -> Result<Option<String>, SecretError> {
    let dir = fallback_dir()?;
    file_get_in(&dir, name)
}

fn file_delete(name: &str) -> Result<(), SecretError> {
    match std::fs::remove_file(fallback_path(name)?) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn entry(name: &str) -> Result<keyring::Entry, SecretError> {
    keyring::Entry::new(SERVICE, name).map_err(|e| SecretError::Store(e.to_string()))
}

fn file_backend(e: impl std::fmt::Display) -> SecretBackend {
    SecretBackend {
        kind: "file",
        secure: false,
        detail: format!("OS secure store unavailable ({e}); using an authenticated 0600 app-private file (not keychain-protected)"),
    }
}

pub fn set(name: &str, value: &str) -> Result<SecretBackend, SecretError> {
    validate_name(name)?;
    match entry(name)?.set_password(value) {
        Ok(()) => Ok(SecretBackend { kind: "keyring", secure: true, detail: "OS secure store".into() }),
        Err(e) => {
            file_set(name, value)?;
            Ok(file_backend(e))
        }
    }
}

pub fn get(name: &str) -> Result<Option<String>, SecretError> {
    validate_name(name)?;
    match entry(name)?.get_password() {
        Ok(v) => Ok(Some(v)),
        Err(keyring::Error::NoEntry) => file_get(name),
        Err(_) => file_get(name),
    }
}

pub fn delete(name: &str) -> Result<(), SecretError> {
    validate_name(name)?;
    match entry(name)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => {}
        Err(e) => return Err(SecretError::Store(e.to_string())),
    }
    file_delete(name)
}

/// Backend that will be used on this device, probed without leaving a secret behind.
pub fn backend() -> SecretBackend {
    let probe = format!("lafto-probe-{}", std::process::id());
    match entry(&probe) {
        Ok(e) => match e.set_password("probe") {
            Ok(()) => {
                let _ = e.delete_credential();
                SecretBackend { kind: "keyring", secure: true, detail: "OS secure store".into() }
            }
            Err(e) => file_backend(e),
        },
        Err(e) => file_backend(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn names_are_validated() {
        assert!(validate_name("openai:acc-1").is_err());
        assert!(validate_name("openai.acc_1-x").is_ok());
        assert!(validate_name("").is_err());
        assert!(validate_name("../etc/passwd").is_err());
        assert!(set("", "x").is_err());
    }

    #[test]
    fn hmac_sha256_matches_rfc_4231_vector() {
        let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            hex::encode(mac),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn file_fallback_round_trips_in_a_private_file() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("LAFTO_DATA_DIR", dir.path());
        file_set("unit.test", "sk-secret-value").unwrap();
        assert_eq!(file_get("unit.test").unwrap().as_deref(), Some("sk-secret-value"));
        let secrets_dir = dir.path().join("secrets");
        let entries: Vec<_> = std::fs::read_dir(&secrets_dir).unwrap().collect();
        assert_eq!(entries.len(), 1);
        let raw_on_disk = std::fs::read_to_string(entries[0].as_ref().unwrap().path()).unwrap();
        assert!(raw_on_disk.starts_with(RECORD_PREFIX));
        assert!(!raw_on_disk.contains("sk-secret-value"), "secret must not sit in plaintext on disk");
        file_delete("unit.test").unwrap();
        assert_eq!(file_get("unit.test").unwrap(), None);
        std::env::remove_var("LAFTO_DATA_DIR");
    }

    #[test]
    fn fallback_round_trips_multi_block_and_empty_secrets_with_fresh_nonces() {
        let dir = tempfile::tempdir().unwrap();
        let secrets_dir = dir.path().join("secrets");
        std::fs::create_dir_all(&secrets_dir).unwrap();

        let long_secret = "sk-or-v1-".to_string() + &"0123456789abcdef".repeat(10);
        file_set_in(&secrets_dir, "long.key", &long_secret).unwrap();
        let first_raw = std::fs::read_to_string(fallback_path_in(&secrets_dir, "long.key")).unwrap();
        assert_eq!(file_get_in(&secrets_dir, "long.key").unwrap().as_deref(), Some(long_secret.as_str()));

        // Re-writing the same secret uses a fresh nonce so the stored ciphertext changes.
        file_set_in(&secrets_dir, "long.key", &long_secret).unwrap();
        let second_raw = std::fs::read_to_string(fallback_path_in(&secrets_dir, "long.key")).unwrap();
        assert_ne!(first_raw, second_raw);
        assert_eq!(file_get_in(&secrets_dir, "long.key").unwrap().as_deref(), Some(long_secret.as_str()));

        // Empty value round-trips cleanly.
        file_set_in(&secrets_dir, "empty.key", "").unwrap();
        assert_eq!(file_get_in(&secrets_dir, "empty.key").unwrap().as_deref(), Some(""));
    }

    #[test]
    fn fallback_detects_tampering_truncation_and_record_swaps() {
        let dir = tempfile::tempdir().unwrap();
        let secrets_dir = dir.path().join("secrets");
        std::fs::create_dir_all(&secrets_dir).unwrap();

        file_set_in(&secrets_dir, "provider.a", "sk-secret-alpha").unwrap();
        let path_a = fallback_path_in(&secrets_dir, "provider.a");
        let original = std::fs::read_to_string(&path_a).unwrap();
        let parts: Vec<&str> = original.strip_prefix(RECORD_PREFIX).unwrap().split(':').collect();
        assert_eq!(parts.len(), 3);

        // 1. Flip a bit in the ciphertext.
        let mut ct = hex::decode(parts[1]).unwrap();
        ct[0] ^= 0x01;
        let bad_ct = format!("{RECORD_PREFIX}{}:{}:{}", parts[0], hex::encode(&ct), parts[2]);
        std::fs::write(&path_a, bad_ct).unwrap();
        assert!(matches!(file_get_in(&secrets_dir, "provider.a"), Err(SecretError::Tampered)));

        // 2. Flip a bit in the nonce.
        let mut nonce = hex::decode(parts[0]).unwrap();
        nonce[0] ^= 0x80;
        let bad_nonce = format!("{RECORD_PREFIX}{}:{}:{}", hex::encode(&nonce), parts[1], parts[2]);
        std::fs::write(&path_a, bad_nonce).unwrap();
        assert!(matches!(file_get_in(&secrets_dir, "provider.a"), Err(SecretError::Tampered)));

        // 3. Flip a bit in the HMAC tag.
        let mut tag = hex::decode(parts[2]).unwrap();
        tag[31] ^= 0x01;
        let bad_tag = format!("{RECORD_PREFIX}{}:{}:{}", parts[0], parts[1], hex::encode(&tag));
        std::fs::write(&path_a, bad_tag).unwrap();
        assert!(matches!(file_get_in(&secrets_dir, "provider.a"), Err(SecretError::Tampered)));

        // 4. Truncated / malformed envelope.
        std::fs::write(&path_a, format!("{RECORD_PREFIX}{}", parts[0])).unwrap();
        assert!(matches!(file_get_in(&secrets_dir, "provider.a"), Err(SecretError::Tampered)));

        // 5. Swapping record A into record B's path fails because secret name is MAC-bound.
        let path_b = fallback_path_in(&secrets_dir, "provider.b");
        std::fs::write(&path_b, &original).unwrap();
        assert!(matches!(file_get_in(&secrets_dir, "provider.b"), Err(SecretError::Tampered)));

        // 6. Relocating record to another app data dir fails because directory is key-bound.
        let other_dir = tempfile::tempdir().unwrap();
        let other_secrets = other_dir.path().join("secrets");
        std::fs::create_dir_all(&other_secrets).unwrap();
        std::fs::write(fallback_path_in(&other_secrets, "provider.a"), &original).unwrap();
        assert!(matches!(file_get_in(&other_secrets, "provider.a"), Err(SecretError::Tampered)));
    }

    #[test]
    fn fallback_reads_legacy_plaintext_records_and_keeps_secure_false() {
        let dir = tempfile::tempdir().unwrap();
        let secrets_dir = dir.path().join("secrets");
        std::fs::create_dir_all(&secrets_dir).unwrap();

        let path = fallback_path_in(&secrets_dir, "legacy.key");
        std::fs::write(&path, "sk-legacy-plaintext-key").unwrap();
        assert_eq!(
            file_get_in(&secrets_dir, "legacy.key").unwrap().as_deref(),
            Some("sk-legacy-plaintext-key")
        );

        let backend = file_backend("keyring unavailable");
        assert_eq!(backend.kind, "file");
        assert!(!backend.secure);
    }
}
