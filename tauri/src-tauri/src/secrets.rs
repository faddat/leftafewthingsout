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
//!                   unavailable, so we fall back to a 0600 file in the app data dir.
//!
//! The fallback is reported as `"file"` by [`backend`] so the UI can warn.

use std::path::PathBuf;
use std::sync::OnceLock;

use sha2::{Digest, Sha256};

pub const SERVICE: &str = "com.faddat.leftafewthingsout";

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
fn fallback_path(name: &str) -> Result<PathBuf, SecretError> {
    let digest = Sha256::digest(name.as_bytes());
    Ok(fallback_dir()?.join(format!("{}.secret", hex::encode(digest))))
}

fn file_set(name: &str, value: &str) -> Result<(), SecretError> {
    let path = fallback_path(name)?;
    std::fs::write(&path, value)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn file_get(name: &str) -> Result<Option<String>, SecretError> {
    match std::fs::read_to_string(fallback_path(name)?) {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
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
    SecretBackend { kind: "file", secure: false, detail: format!("OS secure store unavailable ({e}); using a 0600 app-private file") }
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

    #[test]
    fn names_are_validated() {
        assert!(validate_name("openai:acc-1").is_err());
        assert!(validate_name("openai.acc_1-x").is_ok());
        assert!(validate_name("").is_err());
        assert!(validate_name("../etc/passwd").is_err());
        assert!(set("", "x").is_err());
    }

    #[test]
    fn file_fallback_round_trips_in_a_private_file() {
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("LAFTO_DATA_DIR", dir.path());
        file_set("unit.test", "sk-secret-value").unwrap();
        assert_eq!(file_get("unit.test").unwrap().as_deref(), Some("sk-secret-value"));
        let stored = std::fs::read_dir(dir.path().join("secrets")).unwrap().count();
        assert_eq!(stored, 1);
        file_delete("unit.test").unwrap();
        assert_eq!(file_get("unit.test").unwrap(), None);
        std::env::remove_var("LAFTO_DATA_DIR");
    }
}
