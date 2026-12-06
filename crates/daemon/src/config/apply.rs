//! Revisioned, atomic configuration snapshots.
//!
//! A `SetConfig` first parses and validates the whole document, then checks the
//! client's revision, and only then swaps the live snapshot. A failed parse or
//! a stale revision leaves the previous snapshot untouched.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use arc_swap::ArcSwap;

use super::ConfigError;
use super::schema::{FileConfig, ResolvedConfig};
use crate::secrets::{SecretKey, is_sealed, key_path};

/// Replaces a plaintext SMTP password with its sealed form.
///
/// The key file lives next to the configuration. A sealed value is left alone,
/// so the function is idempotent and the GUI can round-trip the document.
fn seal_secrets(path: &std::path::Path, text: &str) -> Result<String, ConfigError> {
    let mut doc: toml_edit::DocumentMut = text
        .parse()
        .map_err(|error| ConfigError::invalid(format!("config: {error}")))?;
    let Some(smtp) = doc
        .get_mut("notify")
        .and_then(toml_edit::Item::as_table_like_mut)
        .and_then(|notify| notify.get_mut("smtp"))
        .and_then(toml_edit::Item::as_table_like_mut)
    else {
        return Ok(text.to_owned());
    };
    let Some(password) = smtp.get_mut("password") else {
        return Ok(text.to_owned());
    };
    let plain = password.as_str().unwrap_or_default();
    if plain.is_empty() || is_sealed(plain) {
        return Ok(text.to_owned());
    }
    let key = SecretKey::load_or_create(&key_path(path)).map_err(ConfigError::invalid)?;
    let sealed = key.seal(plain).map_err(ConfigError::invalid)?;
    *password = toml_edit::value(sealed);
    Ok(doc.to_string())
}

#[derive(Debug)]
struct Snapshot {
    file: FileConfig,
    raw: String,
    revision: u64,
}

/// Holds the current configuration and its revision.
#[derive(Debug)]
pub struct ConfigStore {
    current: ArcSwap<Snapshot>,
    path: PathBuf,
    apply_lock: Mutex<()>,
}

impl Default for ConfigStore {
    fn default() -> Self {
        Self {
            current: ArcSwap::from_pointee(Snapshot {
                file: FileConfig::default(),
                raw: String::new(),
                revision: 0,
            }),
            path: PathBuf::new(),
            apply_lock: Mutex::new(()),
        }
    }
}

impl ConfigStore {
    /// Loads a configuration file, or the defaults when it does not exist.
    pub fn load(path: impl Into<PathBuf>) -> Result<Self, ConfigError> {
        let path = path.into();
        let mut raw = if path.is_file() {
            std::fs::read_to_string(&path).map_err(|source| ConfigError::Io {
                path: path.clone(),
                source,
            })?
        } else {
            String::new()
        };
        // A hand-edited plaintext password is sealed on the first start, so the
        // stored document never keeps it in the clear.
        match seal_secrets(&path, &raw) {
            Ok(sealed) if sealed != raw => match write_document(&path, &sealed) {
                Ok(()) => raw = sealed,
                Err(error) => eprintln!("config: cannot store the sealed secret: {error:?}"),
            },
            Ok(_) => {}
            Err(error) => eprintln!("config: cannot seal the secret: {error:?}"),
        }
        let file = FileConfig::parse(&raw).map_err(|error| error.with_path(&path))?;
        Ok(Self {
            current: ArcSwap::from_pointee(Snapshot {
                file,
                raw,
                revision: 0,
            }),
            path,
            apply_lock: Mutex::new(()),
        })
    }

    /// The configuration file path.
    #[must_use]
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// The current file configuration.
    #[must_use]
    pub fn file(&self) -> FileConfig {
        self.current.load().file.clone()
    }

    /// The raw TOML document, preserving comments and formatting.
    #[must_use]
    pub fn toml(&self) -> String {
        self.current.load().raw.clone()
    }

    /// The current revision, echoed by `GetConfig` and required by `SetConfig`.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.current.load().revision
    }

    /// Resolves the current snapshot with the process environment.
    pub fn resolved(&self) -> Result<ResolvedConfig, ConfigError> {
        let env = std::env::vars().collect();
        self.current.load().file.resolve(&env)
    }

    /// Applies a complete document if the client's revision is current.
    ///
    /// Returns the new revision. The live snapshot is replaced only after the
    /// document parsed and validated.
    pub fn apply_toml(&self, text: &str, expected_revision: u64) -> Result<u64, ConfigError> {
        self.apply(text, expected_revision, true)
    }

    fn apply(&self, text: &str, expected_revision: u64, persist: bool) -> Result<u64, ConfigError> {
        let _guard = self
            .apply_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // A fresh password arrives in the clear; only the sealed form is stored
        // and kept in the snapshot.
        let text = seal_secrets(&self.path, text)?;
        let next = FileConfig::parse(&text).map_err(|error| error.with_path(&self.path))?;
        let current = self.current.load();
        if current.revision != expected_revision {
            return Err(ConfigError::RevisionConflict {
                expected: expected_revision,
                actual: current.revision,
            });
        }
        if persist {
            self.persist(&text)?;
        }
        let revision = current.revision + 1;
        drop(current);
        self.current.store(Arc::new(Snapshot {
            file: next,
            raw: text,
            revision,
        }));
        Ok(revision)
    }

    /// Writes the document atomically next to the configured path.
    ///
    /// The write happens before the in-memory swap, so a read-only config file
    /// or a full disk leaves the running snapshot unchanged.
    fn persist(&self, text: &str) -> Result<(), ConfigError> {
        write_document(&self.path, text)
    }

    /// Re-reads the file and applies it as a new revision.
    pub fn reload(&self, expected_revision: u64) -> Result<u64, ConfigError> {
        let text = if self.path.is_file() {
            std::fs::read_to_string(&self.path).map_err(|source| ConfigError::Io {
                path: self.path.clone(),
                source,
            })?
        } else {
            String::new()
        };
        self.apply(&text, expected_revision, false)
    }
}

/// Writes the document atomically next to the configured path.
///
/// The write happens before the in-memory swap, so a read-only config file or
/// a full disk leaves the running snapshot unchanged.
fn write_document(path: &std::path::Path, text: &str) -> Result<(), ConfigError> {
    if path.as_os_str().is_empty() {
        return Ok(());
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    std::fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("config.toml");
    let temporary = parent.join(format!(".{name}.tmp.{}", std::process::id()));
    std::fs::write(&temporary, text).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path)
            .map(|metadata| metadata.permissions().mode())
            .unwrap_or(0o640);
        std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(mode)).map_err(
            |source| ConfigError::Io {
                path: path.to_path_buf(),
                source,
            },
        )?;
    }
    std::fs::rename(&temporary, path).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn store() -> ConfigStore {
        ConfigStore::default()
    }

    #[test]
    fn a_plaintext_smtp_password_is_sealed_on_apply() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("ferrent-seal-{nanos}"));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("config.toml");
        let store = ConfigStore::load(&path).expect("load");
        let revision = store
            .apply_toml(
                "[notify.smtp]\nenabled = true\nhost = \"h\"\nfrom = \"a@b.c\"\n\
                 to = [\"a@b.c\"]\npassword = 'plain-secret'\n",
                0,
            )
            .expect("apply");
        let raw = std::fs::read_to_string(&path).expect("config");
        assert!(raw.contains("enc:"), "{raw}");
        assert!(!raw.contains("plain-secret"), "{raw}");
        assert!(dir.join("secret.key").exists());
        // Applying the stored document again must not seal the sealed value.
        let sealed = store.toml();
        assert!(sealed.contains("enc:"));
        store.apply_toml(&sealed, revision).expect("reapply");
        assert_eq!(store.toml(), sealed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_bumps_revision_and_changes_values() {
        let store = store();
        assert_eq!(store.revision(), 0);

        let revision = store
            .apply_toml("bind = \"0.0.0.0:6000\"\n", 0)
            .expect("apply");

        assert_eq!(revision, 1);
        assert_eq!(store.revision(), 1);
        assert_eq!(store.file().bind.as_deref(), Some("0.0.0.0:6000"));
    }

    #[test]
    fn raw_toml_is_preserved() {
        let store = store();
        let text = "# keep this comment\nbind = \"0.0.0.0:6000\"\n";
        store.apply_toml(text, 0).expect("apply");
        assert_eq!(store.toml(), text);
    }

    #[test]
    fn stale_revision_is_rejected_without_a_swap() {
        let store = store();
        store
            .apply_toml("bind = \"0.0.0.0:6000\"\n", 0)
            .expect("apply");

        let error = store
            .apply_toml("bind = \"0.0.0.0:7000\"\n", 0)
            .expect_err("stale revision");

        assert!(matches!(
            error,
            ConfigError::RevisionConflict {
                expected: 0,
                actual: 1
            }
        ));
        assert_eq!(store.file().bind.as_deref(), Some("0.0.0.0:6000"));
        assert_eq!(store.revision(), 1);
    }

    #[test]
    fn failed_apply_keeps_the_previous_snapshot() {
        let store = store();
        store
            .apply_toml("bind = \"0.0.0.0:6000\"\n", 0)
            .expect("apply");

        store
            .apply_toml("[session]\nnope = 1\n", 1)
            .expect_err("invalid config");

        assert_eq!(store.revision(), 1);
        assert_eq!(store.file().bind.as_deref(), Some("0.0.0.0:6000"));
    }

    #[test]
    fn apply_persists_and_survives_reload() {
        let path = std::env::temp_dir().join(format!(
            "ferrent-config-persist-{}-{}.toml",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::write(&path, "bind = \"0.0.0.0:6100\"\n").expect("write");

        let store = ConfigStore::load(&path).expect("load");
        let text = "# persisted\nbind = \"0.0.0.0:6300\"\n";
        store.apply_toml(text, 0).expect("apply");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), text);

        let reloaded = ConfigStore::load(&path).expect("reload");
        assert_eq!(reloaded.file().bind.as_deref(), Some("0.0.0.0:6300"));
        assert_eq!(reloaded.revision(), 0);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn failed_apply_does_not_touch_the_file() {
        let path = std::env::temp_dir().join(format!(
            "ferrent-config-keep-{}-{}.toml",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let text = "bind = \"0.0.0.0:6100\"\n";
        std::fs::write(&path, text).expect("write");
        let store = ConfigStore::load(&path).expect("load");

        store
            .apply_toml("[session]\nnope = 1\n", 0)
            .expect_err("invalid config");

        assert_eq!(std::fs::read_to_string(&path).expect("read"), text);
        assert_eq!(store.revision(), 0);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn concurrent_applies_serialize_on_revision() {
        let store = Arc::new(ConfigStore::default());
        let first = {
            let store = Arc::clone(&store);
            std::thread::spawn(move || store.apply_toml("bind = \"0.0.0.0:6000\"\n", 0))
        };
        let second = {
            let store = Arc::clone(&store);
            std::thread::spawn(move || store.apply_toml("bind = \"0.0.0.0:7000\"\n", 0))
        };

        let results = [first.join().expect("first"), second.join().expect("second")];
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert!(
            results
                .iter()
                .any(|result| matches!(result, Err(ConfigError::RevisionConflict { .. })))
        );
        assert_eq!(store.revision(), 1);
    }

    #[test]
    fn reload_reads_the_file() {
        let path = std::env::temp_dir().join(format!(
            "ferrent-config-{}-{}.toml",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::write(&path, "bind = \"0.0.0.0:6100\"\n").expect("write");

        let store = ConfigStore::load(&path).expect("load");
        std::fs::write(&path, "bind = \"0.0.0.0:6200\"\n").expect("rewrite");
        store.reload(0).expect("reload");

        assert_eq!(store.file().bind.as_deref(), Some("0.0.0.0:6200"));
        assert_eq!(store.revision(), 1);
        let _ = std::fs::remove_file(&path);
    }
}
