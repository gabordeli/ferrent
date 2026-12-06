//! Encryption at rest for the notification credentials.
//!
//! The SMTP password is sealed with AES-256-GCM under a key file next to the
//! configuration. The sealed value is what the config, the snapshot and the
//! outbox hold; the plaintext only exists inside the SMTP handshake.

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;

/// Marks a sealed value in the configuration.
pub const SEALED_PREFIX: &str = "enc:";
/// AES-256 key length.
const KEY_BYTES: usize = 32;
/// GCM nonce length.
const NONCE_BYTES: usize = 12;

/// The key file that belongs to a configuration file.
#[must_use]
pub fn key_path(config_path: &Path) -> PathBuf {
    config_path.with_file_name("secret.key")
}

/// Whether the value was produced by [`seal`].
#[must_use]
pub fn is_sealed(value: &str) -> bool {
    value.starts_with(SEALED_PREFIX)
}

fn random_bytes<const N: usize>() -> Result<[u8; N], String> {
    let mut buffer = [0u8; N];
    getrandom::fill(&mut buffer).map_err(|error| format!("random: {error}"))?;
    Ok(buffer)
}

/// The daemon's sealing key.
#[derive(Clone)]
pub struct SecretKey {
    key: Key<Aes256Gcm>,
}

impl std::fmt::Debug for SecretKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SecretKey(<redacted>)")
    }
}

impl SecretKey {
    /// Reads the key; a missing or malformed file is an error here, because a
    /// new key would silently strand every sealed value.
    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes = fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
        if bytes.len() != KEY_BYTES {
            return Err(format!(
                "{}: the key must be {KEY_BYTES} bytes",
                path.display()
            ));
        }
        let key = Key::<Aes256Gcm>::try_from(bytes.as_slice())
            .map_err(|_| format!("{}: the key must be {KEY_BYTES} bytes", path.display()))?;
        Ok(Self { key })
    }

    /// Reads the key or creates it with `0600`.
    pub fn load_or_create(path: &Path) -> Result<Self, String> {
        match Self::load(path) {
            Ok(key) => Ok(key),
            Err(error) if path.exists() => Err(error),
            Err(_) => {
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|error| format!("{}: {error}", parent.display()))?;
                }
                let bytes = random_bytes::<KEY_BYTES>()?;
                let key = Key::<Aes256Gcm>::try_from(bytes.as_slice())
                    .map_err(|_| "cannot build the key".to_owned())?;
                let mut file = fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(path)
                    .map_err(|error| format!("{}: {error}", path.display()))?;
                file.write_all(key.as_slice())
                    .map_err(|error| format!("{}: {error}", path.display()))?;
                file.sync_all()
                    .map_err(|error| format!("{}: {error}", path.display()))?;
                Ok(Self { key })
            }
        }
    }

    /// Seals a plaintext value.
    pub fn seal(&self, plain: &str) -> Result<String, String> {
        let cipher = Aes256Gcm::new(&self.key);
        let nonce_bytes = random_bytes::<NONCE_BYTES>()?;
        let nonce = Nonce::try_from(nonce_bytes.as_slice())
            .map_err(|_| "cannot build the nonce".to_owned())?;
        let sealed = cipher
            .encrypt(&nonce, plain.as_bytes())
            .map_err(|_| "cannot seal the value".to_owned())?;
        let mut raw = nonce.to_vec();
        raw.extend_from_slice(&sealed);
        Ok(format!("{SEALED_PREFIX}{}", BASE64.encode(raw)))
    }

    /// Opens a sealed value; an unsealed one passes through unchanged, so a
    /// hand-written config keeps working.
    pub fn open(&self, value: &str) -> Result<String, String> {
        let Some(encoded) = value.strip_prefix(SEALED_PREFIX) else {
            return Ok(value.to_owned());
        };
        let raw = BASE64
            .decode(encoded)
            .map_err(|error| format!("sealed value: {error}"))?;
        if raw.len() <= NONCE_BYTES {
            return Err("sealed value is too short".to_owned());
        }
        let (nonce, ciphertext) = raw.split_at(NONCE_BYTES);
        let nonce = Nonce::try_from(nonce).map_err(|_| "sealed value is too short".to_owned())?;
        let plain = Aes256Gcm::new(&self.key)
            .decrypt(&nonce, ciphertext)
            .map_err(|_| "cannot open the sealed value (wrong key?)".to_owned())?;
        String::from_utf8(plain).map_err(|error| format!("sealed value: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("ferrent-secret-{tag}-{nanos}"));
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn a_sealed_value_round_trips_and_hides_the_plaintext() {
        let dir = temp_dir("roundtrip");
        let path = key_path(&dir.join("config.toml"));
        let key = SecretKey::load_or_create(&path).expect("key");
        let sealed = key.seal("hunter2").expect("seal");
        assert!(is_sealed(&sealed));
        assert!(!sealed.contains("hunter2"));
        assert_eq!(key.open(&sealed).expect("open"), "hunter2");
        // An unsealed value passes through: hand-edited configs keep working.
        assert_eq!(key.open("plain").expect("plain"), "plain");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_tampered_value_is_refused() {
        let dir = temp_dir("tamper");
        let key = SecretKey::load_or_create(&key_path(&dir.join("config.toml"))).expect("key");
        let mut sealed = key.seal("secret").expect("seal");
        sealed.push('A');
        assert!(key.open(&sealed).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_key_is_private_and_stable() {
        let dir = temp_dir("key");
        let path = key_path(&dir.join("config.toml"));
        let first = SecretKey::load_or_create(&path).expect("create");
        let sealed = first.seal("value").expect("seal");
        let second = SecretKey::load_or_create(&path).expect("reload");
        assert_eq!(second.open(&sealed).expect("open"), "value");
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = fs::remove_dir_all(&dir);
    }
}
