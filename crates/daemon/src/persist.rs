//! Persisted torrent records on top of [`StateStore`].
//!
//! Keys: `torrent:<id>:{name,save_path,metainfo,fastresume}`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use ferrent_engine::{AddTorrent, TorrentId, TorrentSource};

use crate::store::{StateStore, StoreError, StoreOp};

const PREFIX: &str = "torrent:";
const NAME: &str = "name";
const SAVE_PATH: &str = "save_path";
const METAINFO: &str = "metainfo";
const FAST_RESUME: &str = "fastresume";
const PAUSED: &str = "paused";
const LABEL: &str = "label";
/// Only present after a rename; the add-time name stays in [`NAME`].
const DISPLAY_NAME: &str = "display_name";
/// Unreadable records are moved here instead of being deleted.
const QUARANTINE_PREFIX: &str = "quarantine:";
/// Single record holding the download queue order (ids, little endian u64).
const QUEUE_ORDER: &str = "queue:order";

/// Persists the download queue order.
pub fn save_queue_order(store: &mut dyn StateStore, ids: &[TorrentId]) -> Result<(), StoreError> {
    let mut value = Vec::with_capacity(ids.len() * 8);
    for id in ids {
        value.extend_from_slice(&id.to_le_bytes());
    }
    store.batch(vec![StoreOp::Put {
        key: QUEUE_ORDER.to_owned(),
        value,
    }])
}

/// Loads the persisted download queue order.
pub fn load_queue_order(store: &dyn StateStore) -> Result<Vec<TorrentId>, StoreError> {
    let Some(bytes) = store.get(QUEUE_ORDER)? else {
        return Ok(Vec::new());
    };
    Ok(bytes
        .chunks_exact(8)
        .filter_map(|chunk| <[u8; 8]>::try_from(chunk).ok())
        .map(u64::from_le_bytes)
        .collect())
}

/// One torrent record persisted across daemon restarts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedTorrent {
    pub id: TorrentId,
    pub name: String,
    pub save_path: PathBuf,
    pub metainfo: Vec<u8>,
    pub resume_data: Option<Vec<u8>>,
    /// Manual pause survives a daemon restart; scheduler/guard reasons do not.
    pub paused_by_user: bool,
    /// Label assignment; `None` means unlabelled.
    pub label: Option<String>,
}

impl PersistedTorrent {
    /// Converts the record into an engine add request.
    #[must_use]
    pub fn into_add_torrent(self) -> AddTorrent {
        let source = match self.magnet_uri() {
            Some(uri) => TorrentSource::Magnet(uri),
            None => TorrentSource::Metainfo(self.metainfo),
        };
        AddTorrent {
            name: self.name,
            total_bytes: 0,
            source,
            save_path: self.save_path,
            resume_data: self.resume_data,
        }
    }

    /// The magnet URI the torrent was added from, while no metadata arrived.
    ///
    /// A magnet add stores its URI in the metainfo slot: the swarm may not have
    /// handed over the info dict before the daemon stops, and the URI is what
    /// lets the restore pick the download up again.
    #[must_use]
    pub fn magnet_uri(&self) -> Option<String> {
        self.metainfo
            .starts_with(b"magnet:")
            .then(|| String::from_utf8_lossy(&self.metainfo).into_owned())
    }
}

/// Replaces a torrent's stored metainfo; a magnet URI becomes the real blob.
pub fn save_metainfo(
    store: &mut dyn StateStore,
    id: TorrentId,
    metainfo: &[u8],
) -> Result<(), StoreError> {
    store.batch(vec![StoreOp::Put {
        key: key(id, METAINFO),
        value: metainfo.to_vec(),
    }])
}

/// The stored metainfo of one torrent, if the record exists.
pub fn load_metainfo(store: &dyn StateStore, id: TorrentId) -> Result<Option<Vec<u8>>, StoreError> {
    store.get(&key(id, METAINFO))
}

/// Saves one torrent record.
pub fn save_torrent(
    store: &mut dyn StateStore,
    torrent: &PersistedTorrent,
) -> Result<(), StoreError> {
    save_torrents(store, std::slice::from_ref(torrent))
}

/// Saves several torrent records in one transaction.
pub fn save_torrents(
    store: &mut dyn StateStore,
    torrents: &[PersistedTorrent],
) -> Result<(), StoreError> {
    let mut ops = Vec::with_capacity(torrents.len() * 4);
    for torrent in torrents {
        ops.push(StoreOp::Put {
            key: key(torrent.id, NAME),
            value: torrent.name.as_bytes().to_vec(),
        });
        ops.push(StoreOp::Put {
            key: key(torrent.id, SAVE_PATH),
            value: torrent.save_path.to_string_lossy().as_bytes().to_vec(),
        });
        ops.push(StoreOp::Put {
            key: key(torrent.id, METAINFO),
            value: torrent.metainfo.clone(),
        });
        ops.push(StoreOp::Put {
            key: key(torrent.id, PAUSED),
            value: vec![u8::from(torrent.paused_by_user)],
        });
        ops.push(StoreOp::Put {
            key: key(torrent.id, LABEL),
            value: torrent.label.clone().unwrap_or_default().into_bytes(),
        });
        if let Some(data) = &torrent.resume_data {
            ops.push(StoreOp::Put {
                key: key(torrent.id, FAST_RESUME),
                value: data.clone(),
            });
        }
    }
    store.batch(ops)
}

/// Saves fastresume blobs for several torrents in one transaction.
pub fn save_fastresumes(
    store: &mut dyn StateStore,
    entries: &[(TorrentId, Vec<u8>)],
) -> Result<(), StoreError> {
    let ops = entries
        .iter()
        .map(|(id, data)| StoreOp::Put {
            key: key(*id, FAST_RESUME),
            value: data.clone(),
        })
        .collect();
    store.batch(ops)
}

/// Saves the manual pause flag for one torrent.
pub fn save_paused(
    store: &mut dyn StateStore,
    id: TorrentId,
    paused: bool,
) -> Result<(), StoreError> {
    store.batch(vec![StoreOp::Put {
        key: key(id, PAUSED),
        value: vec![u8::from(paused)],
    }])
}

/// Saves (or clears) the label assignment for one torrent.
pub fn save_torrent_label(
    store: &mut dyn StateStore,
    id: TorrentId,
    label: Option<&str>,
) -> Result<(), StoreError> {
    store.batch(vec![StoreOp::Put {
        key: key(id, LABEL),
        value: label.unwrap_or_default().as_bytes().to_vec(),
    }])
}

/// Updates only the stored save path of one torrent (label move on complete).
pub fn save_torrent_path(
    store: &mut dyn StateStore,
    id: TorrentId,
    path: &std::path::Path,
) -> Result<(), StoreError> {
    store.batch(vec![StoreOp::Put {
        key: key(id, SAVE_PATH),
        value: path.to_string_lossy().into_owned().into_bytes(),
    }])
}

/// Deletes all stored keys for one torrent.
pub fn remove_torrent(store: &mut dyn StateStore, id: TorrentId) -> Result<(), StoreError> {
    let ops = [
        NAME,
        SAVE_PATH,
        METAINFO,
        FAST_RESUME,
        PAUSED,
        LABEL,
        DISPLAY_NAME,
    ]
    .into_iter()
    .map(|field| StoreOp::Delete {
        key: key(id, field),
    })
    .collect();
    store.batch(ops)
}

/// Saves (or clears) the display name a rename set.
pub fn save_display_name(
    store: &mut dyn StateStore,
    id: TorrentId,
    name: Option<&str>,
) -> Result<(), StoreError> {
    let op = match name {
        Some(name) => StoreOp::Put {
            key: key(id, DISPLAY_NAME),
            value: name.as_bytes().to_vec(),
        },
        None => StoreOp::Delete {
            key: key(id, DISPLAY_NAME),
        },
    };
    store.batch(vec![op])
}

/// Loads the display names of the torrents that were renamed.
pub fn load_display_names(
    store: &dyn StateStore,
) -> Result<BTreeMap<TorrentId, String>, StoreError> {
    let mut out = BTreeMap::new();
    for (key, value) in store.list(PREFIX)? {
        let Some(rest) = key.strip_prefix(PREFIX) else {
            continue;
        };
        let Some((id, field)) = rest.split_once(':') else {
            continue;
        };
        if field != DISPLAY_NAME {
            continue;
        }
        let Ok(id) = id.parse::<TorrentId>() else {
            continue;
        };
        if let Ok(name) = String::from_utf8(value) {
            out.insert(id, name);
        }
    }
    Ok(out)
}

/// Loads every complete torrent record, ordered by id.
///
/// Read-only: unreadable keys are dropped. The daemon uses
/// [`load_torrents_quarantining`] so the bad records survive for inspection.
pub fn load_torrents(store: &dyn StateStore) -> Result<Vec<PersistedTorrent>, StoreError> {
    let entries = store.list(PREFIX)?;
    Ok(assemble(&entries).0)
}

/// A record key that could not be restored, moved aside during startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuarantinedRecord {
    pub key: String,
    pub reason: String,
}

/// Loads the torrents and moves unreadable or incomplete records under
/// `quarantine:<original key>`, so one bad row cannot stop the daemon.
pub fn load_torrents_quarantining(
    store: &mut dyn StateStore,
) -> Result<(Vec<PersistedTorrent>, Vec<QuarantinedRecord>), StoreError> {
    let entries = store.list(PREFIX)?;
    let (torrents, incomplete, mut quarantined) = assemble_split(&entries);

    for id in incomplete {
        let prefix = key(id, "");
        for (stored, _) in &entries {
            if stored.starts_with(&prefix) {
                quarantined.push(QuarantinedRecord {
                    key: stored.clone(),
                    reason: format!("incomplete record for torrent {id}"),
                });
            }
        }
    }

    if !quarantined.is_empty() {
        let mut ops = Vec::with_capacity(quarantined.len() * 2);
        for record in &quarantined {
            if let Some((_, value)) = entries.iter().find(|(stored, _)| *stored == record.key) {
                ops.push(StoreOp::Put {
                    key: format!("{QUARANTINE_PREFIX}{}", record.key),
                    value: value.clone(),
                });
            }
            ops.push(StoreOp::Delete {
                key: record.key.clone(),
            });
        }
        store.batch(ops)?;
    }

    Ok((torrents, quarantined))
}

fn assemble(entries: &[(String, Vec<u8>)]) -> (Vec<PersistedTorrent>, Vec<QuarantinedRecord>) {
    let (torrents, _, quarantined) = assemble_split(entries);
    (torrents, quarantined)
}

fn assemble_split(
    entries: &[(String, Vec<u8>)],
) -> (
    Vec<PersistedTorrent>,
    Vec<TorrentId>,
    Vec<QuarantinedRecord>,
) {
    let mut records: BTreeMap<TorrentId, PartialRecord> = BTreeMap::new();
    let mut quarantined = Vec::new();

    for (stored, value) in entries {
        let Some(rest) = stored.strip_prefix(PREFIX) else {
            continue;
        };
        let Some((id, field)) = rest.split_once(':') else {
            quarantined.push(QuarantinedRecord {
                key: stored.clone(),
                reason: "malformed torrent key".to_owned(),
            });
            continue;
        };
        let Ok(id) = id.parse::<TorrentId>() else {
            quarantined.push(QuarantinedRecord {
                key: stored.clone(),
                reason: "malformed torrent id".to_owned(),
            });
            continue;
        };
        let record = records.entry(id).or_default();
        let text = |value: &[u8]| match String::from_utf8(value.to_vec()) {
            Ok(text) => Ok(text),
            Err(_) => Err(QuarantinedRecord {
                key: stored.clone(),
                reason: format!("invalid utf-8 in {field}"),
            }),
        };
        match field {
            NAME => match text(value) {
                Ok(name) => record.name = Some(name),
                Err(bad) => quarantined.push(bad),
            },
            SAVE_PATH => match text(value) {
                Ok(path) => record.save_path = Some(PathBuf::from(path)),
                Err(bad) => quarantined.push(bad),
            },
            METAINFO => record.metainfo = Some(value.clone()),
            FAST_RESUME => record.resume_data = Some(value.clone()),
            PAUSED => record.paused_by_user = value.first().is_some_and(|byte| *byte != 0),
            LABEL => {
                if value.is_empty() {
                    record.label = None;
                } else {
                    match text(value) {
                        Ok(label) => record.label = Some(label),
                        Err(bad) => quarantined.push(bad),
                    }
                }
            }
            _ => {}
        }
    }

    let mut out = Vec::new();
    let mut incomplete = Vec::new();
    for (id, record) in records {
        match (record.metainfo, record.save_path) {
            (Some(metainfo), Some(save_path)) => out.push(PersistedTorrent {
                id,
                name: record.name.unwrap_or_else(|| format!("torrent-{id}")),
                save_path,
                metainfo,
                resume_data: record.resume_data,
                paused_by_user: record.paused_by_user,
                label: record.label,
            }),
            _ => incomplete.push(id),
        }
    }
    (out, incomplete, quarantined)
}

#[derive(Default)]
struct PartialRecord {
    name: Option<String>,
    save_path: Option<PathBuf>,
    metainfo: Option<Vec<u8>>,
    resume_data: Option<Vec<u8>>,
    paused_by_user: bool,
    label: Option<String>,
}

fn key(id: TorrentId, field: &str) -> String {
    format!("{PREFIX}{id}:{field}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemoryStore;
    use crate::store::RedbStore;

    fn temp_db(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "ferrent-persist-{name}-{}.redb",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        path
    }

    fn record(id: TorrentId, name: &str) -> PersistedTorrent {
        PersistedTorrent {
            id,
            name: name.to_owned(),
            save_path: PathBuf::from("/data"),
            metainfo: vec![1, 2, 3],
            resume_data: None,
            paused_by_user: false,
            label: None,
        }
    }

    #[test]
    fn roundtrip_fastresume_and_remove() {
        let path = temp_db("roundtrip");
        let mut store = RedbStore::open(&path).expect("open");

        save_torrent(&mut store, &record(0, "zero")).expect("save 0");
        save_torrent(&mut store, &record(1, "one")).expect("save 1");

        let loaded = load_torrents(&store).expect("load");
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].name, "zero");
        assert_eq!(loaded[1].name, "one");
        assert!(loaded[0].resume_data.is_none());

        save_fastresumes(&mut store, &[(1, b"resume".to_vec())]).expect("save resume");
        save_paused(&mut store, 1, true).expect("save paused");
        save_torrent_label(&mut store, 1, Some("movies")).expect("save label");
        let loaded = load_torrents(&store).expect("load resume");
        assert_eq!(loaded[1].resume_data.as_deref(), Some(b"resume".as_slice()));
        assert!(loaded[1].paused_by_user);
        assert_eq!(loaded[1].label.as_deref(), Some("movies"));

        remove_torrent(&mut store, 0).expect("remove 0");
        let loaded = load_torrents(&store).expect("load after remove");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, 1);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn incomplete_records_are_skipped() {
        let path = temp_db("incomplete");
        let mut store = RedbStore::open(&path).expect("open");
        store
            .put("torrent:7:name", b"missing metainfo")
            .expect("put");
        store.flush().expect("flush");

        let loaded = load_torrents(&store).expect("load");
        assert!(loaded.is_empty());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn an_unreadable_field_is_quarantined_and_the_torrent_still_loads() {
        let mut store = MemoryStore::new();
        save_torrent(&mut store, &record(0, "good")).expect("save good");
        save_torrent(&mut store, &record(1, "bad")).expect("save bad");
        store
            .batch(vec![StoreOp::Put {
                key: key(0, NAME),
                value: vec![0xff, 0xfe],
            }])
            .expect("corrupt the name");

        let (loaded, quarantined) =
            load_torrents_quarantining(&mut store).expect("load quarantining");

        assert_eq!(loaded.len(), 2, "both torrents survive");
        assert_eq!(loaded[0].name, "torrent-0", "fallback name is used");
        assert_eq!(quarantined.len(), 1);
        assert_eq!(quarantined[0].key, key(0, NAME));
        assert!(quarantined[0].reason.contains("invalid utf-8"));
        assert_eq!(
            store
                .get(&format!("{QUARANTINE_PREFIX}{}", key(0, NAME)))
                .expect("get"),
            Some(vec![0xff, 0xfe])
        );
        assert!(store.get(&key(0, NAME)).expect("get").is_none());
    }

    #[test]
    fn a_malformed_key_is_quarantined_instead_of_failing_the_load() {
        let mut store = MemoryStore::new();
        save_torrent(&mut store, &record(3, "good")).expect("save good");
        store
            .batch(vec![StoreOp::Put {
                key: "torrent:not-an-id:name".to_owned(),
                value: b"junk".to_vec(),
            }])
            .expect("corrupt the key");

        let (loaded, quarantined) =
            load_torrents_quarantining(&mut store).expect("load quarantining");

        assert_eq!(loaded.len(), 1);
        assert_eq!(quarantined.len(), 1);
        assert_eq!(quarantined[0].key, "torrent:not-an-id:name");
        assert_eq!(quarantined[0].reason, "malformed torrent id");
        assert_eq!(
            store.get("quarantine:torrent:not-an-id:name").expect("get"),
            Some(b"junk".to_vec())
        );
    }

    #[test]
    fn an_incomplete_record_is_quarantined_as_a_whole() {
        let mut store = MemoryStore::new();
        save_torrent(&mut store, &record(4, "good")).expect("save good");
        store
            .batch(vec![
                StoreOp::Put {
                    key: key(9, NAME),
                    value: b"no save path".to_vec(),
                },
                StoreOp::Put {
                    key: key(9, METAINFO),
                    value: vec![1, 2, 3],
                },
            ])
            .expect("write an incomplete record");

        let (loaded, quarantined) =
            load_torrents_quarantining(&mut store).expect("load quarantining");

        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, 4);
        assert_eq!(quarantined.len(), 2, "both keys of the broken record move");
        assert!(
            quarantined
                .iter()
                .all(|record| record.reason.contains("incomplete record"))
        );
        assert!(store.list("torrent:9:").expect("list").is_empty());
        assert_eq!(store.list("quarantine:torrent:9:").expect("list").len(), 2);
    }

    #[test]
    fn quarantine_is_written_to_redb_before_the_daemon_serves() {
        let path = temp_db("quarantine-redb");
        {
            let mut store = RedbStore::open(&path).expect("open");
            save_torrent(&mut store, &record(0, "good")).expect("save 0");
            store.put(&key(1, SAVE_PATH), b"/data").expect("put path");
            store.put(&key(1, METAINFO), &[1, 2, 3]).expect("put meta");
            store.put(&key(1, NAME), &[0xff, 0xfe]).expect("put name");
            store.flush().expect("flush");

            let (loaded, quarantined) =
                load_torrents_quarantining(&mut store).expect("load quarantining");
            assert_eq!(loaded.len(), 2);
            assert_eq!(quarantined.len(), 1);
        }

        let store = RedbStore::open(&path).expect("reopen");
        assert!(store.get(&key(1, NAME)).expect("get").is_none());
        assert_eq!(
            store
                .get(&format!("{QUARANTINE_PREFIX}{}", key(1, NAME)))
                .expect("get"),
            Some(vec![0xff, 0xfe])
        );
        assert_eq!(load_torrents(&store).expect("second load").len(), 2);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn display_name_round_trips_and_goes_with_the_torrent() {
        let mut store = MemoryStore::new();
        save_torrent(&mut store, &record(3, "original")).expect("save");
        save_display_name(&mut store, 3, Some("renamed")).expect("save name");
        assert_eq!(
            load_display_names(&store)
                .expect("load names")
                .get(&3)
                .map(String::as_str),
            Some("renamed")
        );
        // The add-time name stays untouched; a restore reads it, the mirror
        // then applies the override.
        assert_eq!(
            load_torrents(&store).expect("load torrents")[0].name,
            "original"
        );

        remove_torrent(&mut store, 3).expect("remove");
        assert!(load_display_names(&store).expect("load after").is_empty());
    }

    #[test]
    fn magnet_uri_stays_the_source_until_metadata_arrives() {
        let mut magnet = record(7, "magnet");
        magnet.metainfo = b"magnet:?xt=urn:btih:abc".to_vec();
        assert_eq!(
            magnet.magnet_uri().as_deref(),
            Some("magnet:?xt=urn:btih:abc")
        );
        assert!(matches!(
            magnet.into_add_torrent().source,
            TorrentSource::Magnet(uri) if uri == "magnet:?xt=urn:btih:abc"
        ));

        assert_eq!(record(8, "file").magnet_uri(), None);
    }

    #[test]
    fn save_metainfo_replaces_the_placeholder() {
        let mut store = MemoryStore::new();
        save_metainfo(&mut store, 7, b"real-metainfo").expect("save");
        assert_eq!(
            store.get(&key(7, METAINFO)).expect("get"),
            Some(b"real-metainfo".to_vec())
        );
    }
}
