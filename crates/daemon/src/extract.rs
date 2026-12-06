//! Automatic extraction of finished archives.
//!
//! The extractor reacts to the engine's `Finished` event, unpacks the archives
//! that match the configured patterns next to the payload (or into a fixed
//! target) and logs one event per archive. It never touches the torrent: a bad
//! archive, a traversal attempt or a name collision leaves the payload alone.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use ferrent_engine::{EngineEvent, TorrentEngine, TorrentId};

use crate::config::ExtractConfig;
use crate::eventlog::Entry;
use crate::rpc::AppState;

/// One archive to unpack.
#[derive(Debug, Clone)]
pub struct Job {
    pub id: TorrentId,
    pub name: String,
    pub archive: PathBuf,
    pub target: PathBuf,
    pub keep_archive: bool,
}

/// What an extraction did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Outcome {
    pub files: usize,
    pub skipped: usize,
    pub removed: bool,
}

/// Case-insensitive glob matching on the file name.
///
/// Only `*` is special: archives are named by suffix, so a full glob engine
/// would be more surface than the feature needs. Anything after the last `/`
/// is the name that is matched.
#[must_use]
pub fn matches(name: &str, patterns: &[String]) -> bool {
    let name = name.rsplit('/').next().unwrap_or(name).to_ascii_lowercase();
    patterns.iter().any(|pattern| {
        let pattern = pattern.to_ascii_lowercase();
        match pattern.split_once('*') {
            Some((prefix, suffix)) => name.starts_with(prefix) && name.ends_with(suffix),
            None => name == pattern,
        }
    })
}

/// Accepts only plain relative components, so `..`, absolute paths and drive
/// prefixes can never escape the target directory.
fn safe_relative(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(name) => out.push(name),
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

fn create_parent(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    Ok(())
}

/// Unpacks the job's archive.
pub fn extract(job: &Job) -> Result<Outcome, String> {
    let name = job
        .archive
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mut outcome = if name.ends_with(".zip") {
        extract_zip(&job.archive, &job.target)?
    } else if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        extract_tar_gz(&job.archive, &job.target)?
    } else {
        return Err(format!("unsupported archive {}", job.archive.display()));
    };
    if !job.keep_archive {
        fs::remove_file(&job.archive)
            .map_err(|error| format!("{}: {error}", job.archive.display()))?;
        outcome.removed = true;
    }
    Ok(outcome)
}

fn extract_zip(archive: &Path, target: &Path) -> Result<Outcome, String> {
    let file = File::open(archive).map_err(|error| format!("{}: {error}", archive.display()))?;
    let mut zip =
        zip::ZipArchive::new(file).map_err(|error| format!("{}: {error}", archive.display()))?;
    let mut outcome = Outcome::default();
    for index in 0..zip.len() {
        let mut entry = zip
            .by_index(index)
            .map_err(|error| format!("{}: {error}", archive.display()))?;
        let Some(relative) = entry.enclosed_name().and_then(|name| safe_relative(&name)) else {
            // Traversal attempt or an absolute path: refuse the entry, the
            // rest of the archive still unpacks.
            outcome.skipped += 1;
            continue;
        };
        if entry.is_dir() {
            fs::create_dir_all(target.join(&relative))
                .map_err(|error| format!("{}: {error}", relative.display()))?;
            continue;
        }
        if entry
            .unix_mode()
            .is_some_and(|mode| mode & 0o170000 == 0o120000)
        {
            // A symlink can point outside the target.
            outcome.skipped += 1;
            continue;
        }
        let destination = target.join(&relative);
        if destination.exists() {
            outcome.skipped += 1;
            continue;
        }
        create_parent(&destination)?;
        let mut out = File::create(&destination)
            .map_err(|error| format!("{}: {error}", destination.display()))?;
        std::io::copy(&mut entry, &mut out)
            .map_err(|error| format!("{}: {error}", destination.display()))?;
        outcome.files += 1;
    }
    Ok(outcome)
}

fn extract_tar_gz(archive: &Path, target: &Path) -> Result<Outcome, String> {
    let file = File::open(archive).map_err(|error| format!("{}: {error}", archive.display()))?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
    let entries = tar
        .entries()
        .map_err(|error| format!("{}: {error}", archive.display()))?;
    let mut outcome = Outcome::default();
    for entry in entries {
        let mut entry = entry.map_err(|error| format!("{}: {error}", archive.display()))?;
        let path = entry
            .path()
            .map_err(|error| format!("{}: {error}", archive.display()))?
            .to_path_buf();
        let Some(relative) = safe_relative(&path) else {
            outcome.skipped += 1;
            continue;
        };
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            fs::create_dir_all(target.join(&relative))
                .map_err(|error| format!("{}: {error}", relative.display()))?;
            continue;
        }
        if !kind.is_file() {
            // Links, devices and fifos can escape the target or hang a reader.
            outcome.skipped += 1;
            continue;
        }
        let destination = target.join(&relative);
        if destination.exists() {
            outcome.skipped += 1;
            continue;
        }
        create_parent(&destination)?;
        let mut out = File::create(&destination)
            .map_err(|error| format!("{}: {error}", destination.display()))?;
        let mut content = Vec::new();
        entry
            .read_to_end(&mut content)
            .map_err(|error| format!("{}: {error}", archive.display()))?;
        std::io::Write::write_all(&mut out, &content)
            .map_err(|error| format!("{}: {error}", destination.display()))?;
        outcome.files += 1;
    }
    Ok(outcome)
}

/// Runs the extractor for one finished torrent, if anything matches.
fn run_for_torrent(
    engine: &mut dyn TorrentEngine,
    id: TorrentId,
    config: &ExtractConfig,
) -> Vec<(String, Result<Outcome, String>)> {
    if !config.enabled {
        return Vec::new();
    }
    let Ok(status) = engine.status(id) else {
        return Vec::new();
    };
    let Ok(files) = engine.files(id) else {
        return Vec::new();
    };
    let target = if config.target.is_empty() {
        status.save_path.clone()
    } else {
        PathBuf::from(&config.target)
    };
    let mut results = Vec::new();
    for file in files {
        if !matches(&file.path, &config.patterns) {
            continue;
        }
        let job = Job {
            id,
            name: status.name.clone(),
            archive: status.save_path.join(&file.path),
            target: target.clone(),
            keep_archive: config.keep_archive,
        };
        results.push((job.archive.display().to_string(), extract(&job)));
    }
    results
}

/// Listens for finished torrents and unpacks their archives.
pub fn spawn(state: Arc<AppState>) -> tokio::task::JoinHandle<()> {
    let mut events = match state.engine.lock() {
        Ok(engine) => (*engine).subscribe(),
        Err(error) => {
            eprintln!("extractor: engine mutex poisoned: {error}");
            return tokio::spawn(async {});
        }
    };
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(EngineEvent::Finished { id }) => {
                    let config = match state.config.resolved() {
                        Ok(resolved) if resolved.extract.enabled => resolved.extract,
                        _ => continue,
                    };
                    let engine = Arc::clone(&state.engine);
                    let ran = tokio::task::spawn_blocking(move || {
                        let mut engine = engine.lock().expect("engine mutex poisoned");
                        run_for_torrent(&mut **engine, id, &config)
                    })
                    .await
                    .unwrap_or_default();
                    for (archive, result) in ran {
                        let (detail, ok) = match &result {
                            Ok(outcome) => (
                                format!(
                                    "{archive}: {} file(s), {} skipped{}",
                                    outcome.files,
                                    outcome.skipped,
                                    if outcome.removed {
                                        ", archive removed"
                                    } else {
                                        ""
                                    }
                                ),
                                true,
                            ),
                            Err(error) => (error.clone(), false),
                        };
                        state.log_event(
                            Entry::at("extract", id, archive.clone()).with_detail(detail),
                            !ok,
                        );
                    }
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    eprintln!("extractor lagged {skipped} engine events");
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("ferrent-extract-{tag}-{nanos}"));
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn write_zip(dir: &Path, name: &str, files: &[(&str, &[u8])]) -> PathBuf {
        let path = dir.join(name);
        let mut zip = zip::ZipWriter::new(File::create(&path).expect("create zip"));
        let options = zip::write::SimpleFileOptions::default();
        for (entry, content) in files {
            zip.start_file(*entry, options).expect("entry");
            std::io::Write::write_all(&mut zip, content).expect("write entry");
        }
        zip.finish().expect("finish zip");
        path
    }

    #[test]
    fn patterns_are_case_insensitive_suffixes() {
        let patterns = vec!["*.zip".to_owned(), "*.tar.gz".to_owned()];
        assert!(matches("Movie.ZIP", &patterns));
        assert!(matches("dir/Movie.tar.gz", &patterns));
        assert!(!matches("movie.mkv", &patterns));
        assert!(!matches("movie.zip.part", &patterns));
    }

    #[test]
    fn zip_unpacks_nested_entries() {
        let dir = unique_dir("zip");
        let archive = write_zip(
            &dir,
            "payload.zip",
            &[("a.txt", b"one"), ("nested/b.txt", b"two")],
        );
        let job = Job {
            id: 1,
            name: "payload".to_owned(),
            archive: archive.clone(),
            target: dir.join("out"),
            keep_archive: true,
        };
        let outcome = extract(&job).expect("extract");
        assert_eq!(outcome.files, 2);
        assert_eq!(fs::read(dir.join("out/a.txt")).expect("a"), b"one");
        assert_eq!(fs::read(dir.join("out/nested/b.txt")).expect("b"), b"two");
        assert!(archive.exists(), "keep_archive keeps the blob");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zip_traversal_entries_are_refused() {
        let dir = unique_dir("traversal");
        let archive = write_zip(
            &dir,
            "evil.zip",
            &[("../evil.txt", b"no"), ("ok.txt", b"yes")],
        );
        let job = Job {
            id: 1,
            name: "evil".to_owned(),
            archive,
            target: dir.join("out"),
            keep_archive: true,
        };
        let outcome = extract(&job).expect("extract");
        assert_eq!(outcome.files, 1, "only the safe entry lands");
        assert!(!dir.join("evil.txt").exists(), "nothing escaped the target");
        assert_eq!(fs::read(dir.join("out/ok.txt")).expect("ok"), b"yes");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tar_gz_unpacks_and_skips_existing_files() {
        let dir = unique_dir("tar");
        let archive = dir.join("payload.tar.gz");
        {
            let encoder = flate2::write::GzEncoder::new(
                File::create(&archive).expect("create"),
                flate2::Compression::default(),
            );
            let mut tar = tar::Builder::new(encoder);
            for (name, content) in [("a.txt", b"one".to_vec()), ("b.txt", b"two".to_vec())] {
                let mut header = tar::Header::new_gnu();
                header.set_size(content.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                tar.append_data(&mut header, name, content.as_slice())
                    .expect("append");
            }
            tar.into_inner().expect("tar").finish().expect("gz");
        }
        let target = dir.join("out");
        fs::create_dir_all(&target).expect("target");
        fs::write(target.join("a.txt"), b"old").expect("seed");
        let job = Job {
            id: 2,
            name: "payload".to_owned(),
            archive: archive.clone(),
            target: target.clone(),
            keep_archive: false,
        };
        let outcome = extract(&job).expect("extract");
        assert_eq!(outcome.files, 1);
        assert_eq!(outcome.skipped, 1);
        assert!(outcome.removed);
        assert!(!archive.exists(), "keep_archive=false deletes the blob");
        assert_eq!(fs::read(target.join("b.txt")).expect("b"), b"two");
        assert_eq!(fs::read(target.join("a.txt")).expect("a"), b"old");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn extract_config_defaults_to_off() {
        let config = ExtractConfig::default();
        assert!(!config.enabled);
        assert!(config.keep_archive);
        assert!(matches("payload.zip", &config.patterns));
    }
}
