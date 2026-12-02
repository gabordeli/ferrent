//! Add-path resolution: explicit path, then the label's disk, then the
//! session download directory.
//!
//! A label owns its disk through a library zone or, for imported labels, its
//! own move-completed target; the add lands in the staging folder of that
//! filesystem so the completion move is a rename.

use std::path::{Path, PathBuf};

use crate::config::{LowAction, ResolvedConfig};

use super::disk_stat;

/// Where an add writes its payload.
///
/// An explicit path always wins; a label without one goes to the staging
/// folder of the label's filesystem; everything else uses the session
/// download directory.
pub fn download_path(
    config: &ResolvedConfig,
    explicit: &str,
    label: &str,
    label_move_path: Option<&Path>,
) -> Result<PathBuf, String> {
    let explicit = explicit.trim();
    if !explicit.is_empty() {
        return Ok(crate::rpc::resolve_save_path(
            &config.download_dir,
            explicit,
        ));
    }
    let label = label.trim();
    if let Some(temp) = config
        .session
        .temp_dir
        .as_deref()
        .map(str::trim)
        .filter(|temp| !temp.is_empty())
    {
        // The payload lands in the incomplete folder first; the completion
        // move puts it into the label's zone (or the download directory).
        return Ok(PathBuf::from(temp));
    }
    if label.is_empty() {
        return Ok(config.download_dir.clone());
    }
    // The label owns its disk: a configured zone first, then the label's own
    // move target (Deluge imports carry one), then the session directory.
    let Some(library) = super::zones::library_path(&config.diskguard.zone, label, label_move_path)
    else {
        return Ok(config.download_dir.clone());
    };
    super::zones::resolve_staging_at(&config.diskguard.zone, label, &library)
        .map_err(|error| error.to_string())
}

/// Result of the free-space gate of an add.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpaceGate {
    Ok,
    /// The add may proceed, but the caller should tell the user.
    Low(String),
    /// The add must not start.
    Reject(String),
}

/// Checks the resolved download path against the disk guard floors.
///
/// `total_bytes` is the payload size when known (zero for a magnet without
/// metadata); the optional preallocate gate needs it to refuse an add that
/// cannot fit.
pub fn space_gate(config: &ResolvedConfig, path: &Path, total_bytes: u64) -> SpaceGate {
    let minimum = config.diskguard.min_free_bytes;
    let preallocate = config.diskguard.require_space_for_torrent && total_bytes > 0;
    if minimum == 0 && !preallocate {
        return SpaceGate::Ok;
    }
    let free = disk_stat(path).map_or(0, |stat| stat.free);
    if preallocate {
        let needed = total_bytes.saturating_add(config.diskguard.margin_bytes);
        if free < needed {
            return SpaceGate::Reject(format!(
                "{} has {free} bytes free, {needed} required for the payload plus margin",
                path.display()
            ));
        }
    }
    if minimum == 0 || free >= minimum {
        return SpaceGate::Ok;
    }
    let message = format!(
        "{} has {free} bytes free, {minimum} required",
        path.display()
    );
    match config.diskguard.on_low {
        LowAction::Reject => SpaceGate::Reject(message),
        LowAction::Notify => SpaceGate::Low(message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::FileConfig;

    fn config(toml: &str) -> ResolvedConfig {
        let file = FileConfig::parse(toml).expect("config");
        file.resolve(&std::collections::BTreeMap::new())
            .expect("resolve")
    }

    fn zones(library: &str, staging: &str) -> String {
        format!(
            r#"
download_dir = "/data/downloads"

[[diskguard.zone]]
path = "{library}"
label = "Filmek"

[[diskguard.zone]]
path = "{staging}"
staging = true
"#
        )
    }

    #[test]
    fn an_explicit_path_wins_and_relative_paths_anchor_to_the_download_dir() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/dp");
        std::fs::create_dir_all(&base).expect("base");
        let library = base.join("Filmek");
        let staging = &base;
        std::fs::create_dir_all(&library).expect("library");
        let config = config(&zones(
            &library.display().to_string(),
            &staging.display().to_string(),
        ));
        assert_eq!(
            download_path(&config, "custom", "Filmek", None).expect("explicit"),
            PathBuf::from("/data/downloads/custom")
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_label_uses_the_staging_folder_of_its_disk() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/dp2");
        std::fs::create_dir_all(&base).expect("base");
        let library = base.join("Filmek");
        std::fs::create_dir_all(&library).expect("library");
        let config = config(&zones(
            &library.display().to_string(),
            &base.display().to_string(),
        ));
        assert_eq!(
            download_path(&config, "", "filmek", None).expect("staging"),
            base
        );
        assert_eq!(
            download_path(&config, "  ", "", None).expect("session"),
            PathBuf::from("/data/downloads")
        );
        assert_eq!(
            download_path(&config, "", "Nope", None).expect("label without a zone"),
            PathBuf::from("/data/downloads")
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_label_move_target_picks_the_staging_of_its_disk() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/dp3");
        std::fs::create_dir_all(&base).expect("base");
        let library = base.join("xxx_pic");
        std::fs::create_dir_all(&library).expect("library");
        let config = config(&format!(
            "download_dir = \"/data/downloads\"\n\n[[diskguard.zone]]\npath = \"{}\"\nstaging = true\n",
            base.display()
        ));
        assert_eq!(
            download_path(&config, "", "xxx_pic", Some(library.as_path())).expect("label disk"),
            base,
            "an imported label's move target decides the initial disk"
        );
        assert_eq!(
            download_path(&config, "", "xxx_pic", None).expect("no zone, no target"),
            PathBuf::from("/data/downloads")
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_temp_dir_receives_incomplete_payloads() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/dp-temp");
        let temp = base.join("incomplete");
        std::fs::create_dir_all(&temp).expect("temp dir");
        let config = config(&format!(
            "download_dir = \"/data/downloads\"\n\n[session]\ntemp_dir = \"{}\"\n",
            temp.display()
        ));
        assert_eq!(
            download_path(&config, "", "", None).expect("temp"),
            temp,
            "an unlabelled add goes to the incomplete folder"
        );
        assert_eq!(
            download_path(&config, "", "Filmek", None).expect("temp"),
            temp,
            "a labelled add starts in the incomplete folder too"
        );
        assert_eq!(
            download_path(&config, "/mnt/x", "Filmek", None).expect("explicit"),
            PathBuf::from("/mnt/x"),
            "an explicit path still wins"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_space_gate_rejects_or_warns() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"));
        let reject = config(&format!("[diskguard]\nmin_free_bytes = {}\n", u64::MAX / 2));
        assert!(matches!(space_gate(&reject, path, 0), SpaceGate::Reject(_)));

        let notify = config(&format!(
            "[diskguard]\nmin_free_bytes = {}\non_low = \"notify\"\n",
            u64::MAX / 2
        ));
        assert!(matches!(space_gate(&notify, path, 0), SpaceGate::Low(_)));

        let off = config("");
        assert_eq!(space_gate(&off, path, 0), SpaceGate::Ok);

        let roomy = config("[diskguard]\nmin_free_bytes = 1\n");
        assert_eq!(space_gate(&roomy, path, 0), SpaceGate::Ok);

        // The preallocate gate needs the payload size and ignores unknown ones.
        let payload =
            "[diskguard]\nrequire_space_for_torrent = true\nmargin_bytes = 0\n".to_owned();
        let gate = config(&payload);
        assert_eq!(space_gate(&gate, path, 0), SpaceGate::Ok, "unknown size");
        assert_eq!(space_gate(&gate, path, 1024), SpaceGate::Ok);
        let huge = u64::MAX / 2;
        match space_gate(&gate, path, huge) {
            SpaceGate::Reject(message) => assert!(message.contains("required")),
            other => panic!("expected a rejection, got {other:?}"),
        }
    }
}
