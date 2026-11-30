//! "A newer release exists", without a package manager.
//!
//! The website publishes `version.json` next to the download page; the GUI
//! fetches it once after connecting and shows a badge when the published
//! version is ahead of the running binary. The check is read-only and never
//! installs anything — the user updates through APT or the AppImage, as
//! before.

use std::time::Duration;

/// Published by the website build from `src/data/site.ts`.
pub const VERSION_URL: &str = "https://ferrent-torrent.org/version.json";

/// The URL to read; `FERRENT_UPDATE_URL` makes the check testable against a
/// local file without touching the published site.
fn version_url() -> String {
    std::env::var("FERRENT_UPDATE_URL").unwrap_or_else(|_| VERSION_URL.to_owned())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// The released version, e.g. `1.0.1`.
    pub version: String,
    /// Where to read about it (the download page).
    pub download: String,
}

/// The published release when it is newer than `current`; `None` when the
/// check fails, which is not worth a notice on its own.
pub async fn check(current: &str) -> Option<Release> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .ok()?;
    let body = client
        .get(version_url())
        .send()
        .await
        .ok()?
        .text()
        .await
        .ok()?;
    let release = parse(&body)?;
    is_newer(&release.version, current).then_some(release)
}

fn parse(body: &str) -> Option<Release> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let version = value.get("version")?.as_str()?.trim().to_owned();
    if version.is_empty() {
        return None;
    }
    let download = value
        .get("download")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("https://ferrent-torrent.org/download/")
        .to_owned();
    Some(Release { version, download })
}

/// Numeric component comparison; a release beats a pre-release of the same
/// version (`1.0.0` > `1.0.0-rc4`), which is the order Debian uses too.
fn is_newer(candidate: &str, current: &str) -> bool {
    let numbers = |version: &str| -> Vec<u64> {
        version
            .split(['-', '+'])
            .next()
            .unwrap_or(version)
            .split('.')
            .map(|part| part.trim().parse().unwrap_or(0))
            .collect()
    };
    let published = numbers(candidate);
    let running = numbers(current);
    for index in 0..published.len().max(running.len()) {
        let left = published.get(index).copied().unwrap_or(0);
        let right = running.get(index).copied().unwrap_or(0);
        if left != right {
            return left > right;
        }
    }
    // Same core version: a plain release beats a pre-release of it.
    current.contains('-') && !candidate.contains('-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_published_release_is_newer_than_the_running_binary() {
        assert!(is_newer("1.0.0", "1.0.0-rc4"));
        assert!(!is_newer("1.0.0-rc4", "1.0.0"));
        assert!(is_newer("1.0.1", "1.0.0"));
        assert!(is_newer("1.1.0", "1.0.9"));
        assert!(is_newer("2.0", "1.9.9"));
        assert!(!is_newer("1.0.0", "1.0.0"));
        assert!(!is_newer("1.0.0", "1.0.1"));
    }

    #[test]
    fn the_version_json_is_read() {
        let release = parse(r#"{"version":"1.0.1","download":"https://example.test/d/"}"#)
            .expect("valid document");
        assert_eq!(release.version, "1.0.1");
        assert_eq!(release.download, "https://example.test/d/");
        assert!(parse("not json").is_none());
        assert!(parse(r#"{"version":""}"#).is_none());
    }
}
