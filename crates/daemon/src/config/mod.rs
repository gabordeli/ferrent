//! Typed daemon configuration.
//!
//! [`ConfigStore`] holds a revisioned snapshot; [`ResolvedConfig`] applies the
//! process environment on top of the file. A failed parse or a stale revision
//! never replaces the live snapshot.

mod apply;
pub mod schema;

use std::fmt;
use std::path::PathBuf;

pub use apply::ConfigStore;
pub use schema::{
    DiskGuardConfig, ExtractConfig, FileConfig, LowAction, NotifyConfig, NotifySmtpConfig,
    QueueConfig, ResolvedConfig, RssConfig, RssFeedConfig, RssRuleConfig, SessionConfig,
    read_token_file,
};

/// A configuration read, parse, validation or revision error.
#[derive(Debug)]
pub enum ConfigError {
    /// The file could not be read.
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// The TOML document is malformed or has an unknown key. The path is
    /// filled in by [`ConfigError::with_path`] when the file is known.
    Parse {
        path: Option<PathBuf>,
        source: toml::de::Error,
    },
    /// A value failed validation.
    Invalid(String),
    /// The client sent a stale revision; the live snapshot is unchanged.
    RevisionConflict { expected: u64, actual: u64 },
}

impl ConfigError {
    /// Builds an [`ConfigError::Invalid`] from a message.
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }

    /// Wraps a parse error, keeping the file it came from.
    pub fn parse(source: toml::de::Error) -> Self {
        Self::Parse { path: None, source }
    }

    /// Names the file in the parse error, so a startup failure points at the
    /// document instead of only at a line number.
    #[must_use]
    pub fn with_path(self, path: &std::path::Path) -> Self {
        match self {
            Self::Parse { source, .. } => Self::Parse {
                path: Some(path.to_path_buf()),
                source,
            },
            other => other,
        }
    }

    /// The unknown-field hint for a parse error, when there is one.
    #[must_use]
    pub fn hint(&self) -> Option<String> {
        match self {
            Self::Parse { source, .. } => schema::misplaced_section_hint(&source.to_string()),
            _ => None,
        }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(f, "cannot read config {}: {source}", path.display())
            }
            Self::Parse {
                path: Some(path),
                source,
            } => {
                write!(f, "invalid config {}: {source}", path.display())?;
                match schema::misplaced_section_hint(&source.to_string()) {
                    Some(hint) => write!(f, "\n{hint}"),
                    None => Ok(()),
                }
            }
            Self::Parse { path: None, source } => {
                write!(f, "invalid config: {source}")?;
                match schema::misplaced_section_hint(&source.to_string()) {
                    Some(hint) => write!(f, "\n{hint}"),
                    None => Ok(()),
                }
            }
            Self::Invalid(message) => write!(f, "invalid config: {message}"),
            Self::RevisionConflict { expected, actual } => write!(
                f,
                "config revision {expected} is stale; current revision is {actual}"
            ),
        }
    }
}

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Parse { source, .. } => Some(source),
            Self::Invalid(_) | Self::RevisionConflict { .. } => None,
        }
    }
}
