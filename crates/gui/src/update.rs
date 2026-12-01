//! The update check and its opt-in install.
//!
//! The website publishes `version.json` next to the download page; the GUI
//! reads it at most every few hours (cached), shows a badge when the published
//! version is ahead of the running binary, and — when the user clicks it —
//! installs the new build:
//!
//! * an AppImage updates itself: the image is downloaded, its SHA-256 checked
//!   and the file replaced in place;
//! * a `.deb` install asks polkit (`pkexec`) to run
//!   `apt-get install --only-upgrade ferrent ferrent-gui`;
//! * anything else opens the download page.
//!
//! Nothing happens without the click, and a failed check never disturbs the
//! daemon — it does not even talk to it.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Published by the website build from `src/data/site.ts`.
pub const VERSION_URL: &str = "https://ferrent-torrent.org/version.json";

/// How long a fetched document stays good; a click on "check" bypasses it.
const CACHE_TTL: Duration = Duration::from_secs(6 * 60 * 60);

/// The URL to read; `FERRENT_UPDATE_URL` makes the check testable against a
/// local file without touching the published site.
fn version_url() -> String {
    std::env::var("FERRENT_UPDATE_URL").unwrap_or_else(|_| VERSION_URL.to_owned())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// The released version, e.g. `1.1.0`.
    pub version: String,
    /// Where to read about it (the download page).
    pub download: String,
    /// The portable build, when the release has one.
    pub appimage: Option<String>,
    /// SHA-256 of the portable build, as the site publishes it.
    pub sha256: Option<String>,
}

/// How an update was installed, for the badge and the logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// `appimage`, `deb` or `page`.
    pub how: &'static str,
    pub detail: String,
}

/// The published release when it is newer than `current`; `None` when there
/// is nothing newer (or nothing could be read at all).
pub async fn check(current: &str) -> Option<Release> {
    let cache = cache_path();
    if let Some(path) = cache.as_deref()
        && let Some(cached) = read_cache(path)
        && cached.age < CACHE_TTL
    {
        return is_newer(&cached.release.version, current).then_some(cached.release);
    }
    let fetched = fetch().await;
    match fetched {
        Some(body) => {
            let release = parse(&body)?;
            if let Some(path) = cache.as_deref() {
                write_cache(path, &body);
            }
            is_newer(&release.version, current).then_some(release)
        }
        // A stale cache is better than no answer.
        None => cache
            .as_deref()
            .and_then(read_cache)
            .map(|cached| cached.release)
            .filter(|release| is_newer(&release.version, current)),
    }
}

async fn fetch() -> Option<String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .ok()?;
    let response = client.get(version_url()).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.text().await.ok()
}

fn parse(body: &str) -> Option<Release> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let version = value.get("version")?.as_str()?.trim().to_owned();
    if version.is_empty() {
        return None;
    }
    let text = |key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .filter(|field| !field.is_empty())
    };
    Some(Release {
        version,
        download: text("download")
            .unwrap_or_else(|| "https://ferrent-torrent.org/download/".to_owned()),
        appimage: text("appimage"),
        sha256: text("sha256"),
    })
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

// ---------------------------------------------------------------- the cache

fn cache_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))?;
    Some(base.join("ferrent").join("update.json"))
}

struct Cached {
    release: Release,
    age: Duration,
}

fn read_cache(path: &Path) -> Option<Cached> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let checked = value.get("checked_at")?.as_u64()?;
    Some(Cached {
        release: parse(&text)?,
        age: Duration::from_secs(now().saturating_sub(checked)),
    })
}

fn write_cache(path: &Path, body: &str) {
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(body) else {
        return;
    };
    let Some(map) = value.as_object_mut() else {
        return;
    };
    map.insert("checked_at".to_owned(), now().into());
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, value.to_string());
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or(0)
}

// -------------------------------------------------------------- the install

/// Installs `release` the way this binary was installed. Runs off the UI
/// thread; the caller decides when to call it (the badge click).
pub async fn install(release: &Release) -> Result<Installed, String> {
    if let Some(appimage) = std::env::var_os("APPIMAGE") {
        install_appimage(release, PathBuf::from(appimage)).await
    } else if cfg!(target_os = "linux") {
        tokio::task::spawn_blocking(upgrade_packages)
            .await
            .map_err(|error| error.to_string())?
    } else {
        open_download_page(&release.download);
        Ok(Installed {
            how: "page",
            detail: release.download.clone(),
        })
    }
}

async fn install_appimage(release: &Release, target: PathBuf) -> Result<Installed, String> {
    let url = release
        .appimage
        .clone()
        .ok_or_else(|| "the release publishes no AppImage".to_owned())?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(180))
        .build()
        .map_err(|error| error.to_string())?;
    let response = client
        .get(&url)
        .send()
        .await
        .map_err(|error| format!("download: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("download: HTTP {}", response.status()));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| format!("download: {error}"))?;
    if let Some(expected) = &release.sha256 {
        use sha2::Digest as _;
        let actual = hex(&sha2::Sha256::digest(&bytes));
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            return Err(format!("checksum mismatch: got {actual}"));
        }
    }
    // Write next to the running image and swap it in one rename, so a failed
    // download never leaves a broken binary behind.
    let staged = target.with_extension("AppImage.new");
    std::fs::write(&staged, &bytes).map_err(|error| format!("write: {error}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))
            .map_err(|error| format!("chmod: {error}"))?;
    }
    std::fs::rename(&staged, &target).map_err(|error| format!("replace: {error}"))?;
    Ok(Installed {
        how: "appimage",
        detail: target.display().to_string(),
    })
}

/// The `.deb` path: polkit asks for the password, apt does the rest.
fn upgrade_packages() -> Result<Installed, String> {
    let script = "apt-get update -qq && apt-get install -y --only-upgrade ferrent ferrent-gui";
    let output = std::process::Command::new("pkexec")
        .args(["sh", "-c", script])
        .output()
        .map_err(|error| format!("pkexec: {error}"))?;
    if output.status.success() {
        Ok(Installed {
            how: "deb",
            detail: "apt-get --only-upgrade".to_owned(),
        })
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        Err(if stderr.is_empty() {
            format!("pkexec exited with {}", output.status)
        } else {
            stderr
        })
    }
}

fn open_download_page(url: &str) {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(opener).arg(url).spawn();
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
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
        let release = parse(
            r#"{"version":"1.1.0","download":"https://example.test/d/",
                "appimage":"https://example.test/Ferrent-1.1.0.AppImage",
                "sha256":"ABCdef"}"#,
        )
        .expect("valid document");
        assert_eq!(release.version, "1.1.0");
        assert_eq!(release.download, "https://example.test/d/");
        assert_eq!(
            release.appimage.as_deref(),
            Some("https://example.test/Ferrent-1.1.0.AppImage")
        );
        assert_eq!(release.sha256.as_deref(), Some("ABCdef"));
        assert!(parse("not json").is_none());
        assert!(parse(r#"{"version":""}"#).is_none());
    }

    #[test]
    fn the_cache_round_trips_and_reports_its_age() {
        let dir =
            std::env::temp_dir().join(format!("ferrent-update-{}-{}", std::process::id(), now()));
        let path = dir.join("update.json");
        write_cache(
            &path,
            r#"{"version":"1.1.0","download":"https://example.test/d/"}"#,
        );
        let cached = read_cache(&path).expect("written cache is readable");
        assert_eq!(cached.release.version, "1.1.0");
        assert!(cached.age < Duration::from_secs(60), "freshly written");

        // A stale stamp makes the cache old without touching the file format.
        let text = std::fs::read_to_string(&path).expect("cache file");
        let mut value: serde_json::Value = serde_json::from_str(&text).expect("json");
        value["checked_at"] = (now().saturating_sub(60 * 60 * 24)).into();
        std::fs::write(&path, value.to_string()).expect("rewrite");
        let cached = read_cache(&path).expect("still readable");
        assert!(cached.age >= Duration::from_secs(23 * 60 * 60));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_checksum_is_hex() {
        assert_eq!(hex(&[0x00, 0xff, 0x1a]), "00ff1a");
    }
}
