//! A small, persistent "who did what" log.
//!
//! The store is a generic key/value database, so the log is a ring of
//! `audit:<seq>` records plus a counter. Writes are rare (one per mutating
//! RPC), and the ring keeps the newest [`CAP`] entries.

use serde::{Deserialize, Serialize};

use crate::store::{StateStore, StoreError};

const COUNTER: &str = "audit:seq";
const PREFIX: &str = "audit:";

/// How many entries the ring keeps.
pub const CAP: u64 = 500;

/// One recorded action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub at_unix: i64,
    /// The user the daemon authenticated.
    pub actor: String,
    pub role: String,
    /// "add", "remove", "pause", "resume", "move", "relocate", "config",
    /// "label", "user".
    pub action: String,
    /// Torrent id, name or user name; empty when the action has no target.
    pub target: String,
}

/// Appends one entry, trimming the oldest beyond [`CAP`].
pub fn record(store: &mut dyn StateStore, entry: &Entry) -> Result<(), StoreError> {
    let seq = next_seq(store)?;
    let value = serde_json::to_vec(entry)
        .map_err(|error| StoreError::Backend(format!("cannot encode the audit entry: {error}")))?;
    store.put(&format!("{PREFIX}{seq:012}"), &value)?;
    store.put(COUNTER, seq.to_string().as_bytes())?;
    if seq > CAP {
        store.delete(&format!("{PREFIX}{:012}", seq - CAP))?;
    }
    store.flush()
}

/// The newest `limit` entries, newest first.
#[must_use]
pub fn list(store: &dyn StateStore, limit: usize) -> Vec<Entry> {
    store
        .list(PREFIX)
        .map(|rows| {
            rows.into_iter()
                .filter(|(key, _)| key != COUNTER)
                .filter_map(|(_, value)| serde_json::from_slice::<Entry>(&value).ok())
                .rev()
                .take(limit)
                .collect()
        })
        .unwrap_or_default()
}

fn next_seq(store: &dyn StateStore) -> Result<u64, StoreError> {
    let current = store
        .get(COUNTER)?
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(|text| text.parse::<u64>().ok())
        .unwrap_or(0);
    Ok(current + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemoryStore;

    fn entry(action: &str, target: &str) -> Entry {
        Entry {
            at_unix: 1_767_225_600,
            actor: "gabor".to_owned(),
            role: "operator".to_owned(),
            action: action.to_owned(),
            target: target.to_owned(),
        }
    }

    #[test]
    fn entries_come_back_newest_first() {
        let mut store = MemoryStore::new();
        record(&mut store, &entry("add", "first")).expect("record");
        record(&mut store, &entry("remove", "second")).expect("record");
        let rows = list(&store, 10);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].action, "remove");
        assert_eq!(rows[1].target, "first");
    }

    #[test]
    fn the_ring_drops_the_oldest_entry() {
        let mut store = MemoryStore::new();
        for index in 0..(CAP + 3) {
            record(&mut store, &entry("add", &index.to_string())).expect("record");
        }
        let rows = list(&store, 1000);
        assert_eq!(rows.len(), CAP as usize);
        assert_eq!(rows[0].target, (CAP + 2).to_string());
        assert!(rows.iter().all(|row| row.target != "0"));
    }
}
