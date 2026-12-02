//! A durable ring of runtime events, for after-the-fact tracing.
//!
//! The audit log answers "who did what"; this one answers "what happened
//! when": engine state transitions, completion moves, relocations, storage
//! errors, hook events. It is a ring of `eventlog:<seq>` records plus a
//! counter, so the newest [`CAP`] entries survive a restart.

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::store::{StateStore, StoreError};

const COUNTER: &str = "eventlog:seq";
const PREFIX: &str = "eventlog:";

/// How many entries the ring keeps.
pub const CAP: u64 = 5_000;

/// One traced event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub seq: u64,
    pub at_unix: i64,
    /// `state`, `added`, `finished`, `removed`, `error`, `disk_low`,
    /// `disk_ok`, `move`, `relocate`, `recheck`.
    pub kind: String,
    pub torrent_id: u64,
    /// Torrent name at the time of the event; empty when unknown.
    pub name: String,
    /// Previous state for a transition; empty when there is none.
    pub from: String,
    /// New state, move target or the action that triggered the entry.
    pub to: String,
    /// Free-form detail: save path, error message, target folder.
    pub detail: String,
}

impl Entry {
    #[must_use]
    pub fn at(kind: &str, torrent_id: u64, name: impl Into<String>) -> Self {
        Self {
            seq: 0,
            at_unix: now_unix(),
            kind: kind.to_owned(),
            torrent_id,
            name: name.into(),
            from: String::new(),
            to: String::new(),
            detail: String::new(),
        }
    }

    #[must_use]
    pub fn with_transition(mut self, from: &str, to: &str) -> Self {
        self.from = from.to_owned();
        self.to = to.to_owned();
        self
    }

    #[must_use]
    pub fn with_to(mut self, to: impl Into<String>) -> Self {
        self.to = to.into();
        self
    }

    #[must_use]
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }
}

/// Appends one entry, trimming the oldest beyond [`CAP`].
pub fn record(store: &mut dyn StateStore, mut entry: Entry) -> Result<Entry, StoreError> {
    let seq = next_seq(store)?;
    entry.seq = seq;
    entry.at_unix = now_unix();
    let value = serde_json::to_vec(&entry)
        .map_err(|error| StoreError::Backend(format!("cannot encode the event: {error}")))?;
    store.put(&format!("{PREFIX}{seq:012}"), &value)?;
    store.put(COUNTER, seq.to_string().as_bytes())?;
    if seq > CAP {
        store.delete(&format!("{PREFIX}{:012}", seq - CAP))?;
    }
    Ok(entry)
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

/// The newest `limit` entries of one kind, newest first.
#[must_use]
pub fn list_kind(store: &dyn StateStore, kind: &str, limit: usize) -> Vec<Entry> {
    let kind = kind.trim();
    list(store, usize::MAX)
        .into_iter()
        .filter(|entry| kind.is_empty() || entry.kind.eq_ignore_ascii_case(kind))
        .take(limit)
        .collect()
}

/// The newest `limit` entries of one torrent, newest first.
#[must_use]
pub fn list_torrent(store: &dyn StateStore, torrent_id: u64, limit: usize) -> Vec<Entry> {
    list(store, usize::MAX)
        .into_iter()
        .filter(|entry| entry.torrent_id == torrent_id)
        .take(limit)
        .collect()
}

fn next_seq(store: &dyn StateStore) -> Result<u64, StoreError> {
    let current = store
        .get(COUNTER)?
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(|text| text.parse::<u64>().ok())
        .unwrap_or(0);
    Ok(current + 1)
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

impl crate::rpc::AppState {
    /// Appends one traced event. `flush` commits it now; bulk transitions
    /// ride the periodic commit instead.
    pub fn log_event(&self, entry: Entry, flush: bool) {
        let mut store = self.store.lock().expect("state store mutex poisoned");
        if let Err(error) = record(&mut **store, entry) {
            eprintln!("event log: {error}");
            return;
        }
        if flush {
            if let Err(error) = store.flush() {
                eprintln!("event log flush: {error}");
            }
        }
    }

    /// Commits the buffered trace entries.
    pub fn flush_events(&self) {
        let mut store = self.store.lock().expect("state store mutex poisoned");
        if let Err(error) = store.flush() {
            eprintln!("event log flush: {error}");
        }
    }
}

/// Records engine state transitions; other events are logged at their
/// source (hook events, moves, relocations).
pub fn spawn_event_log(
    app: std::sync::Arc<crate::rpc::AppState>,
    mut events: tokio::sync::broadcast::Receiver<ferrent_engine::EngineEvent>,
) -> tokio::task::JoinHandle<()> {
    use std::collections::HashMap;
    use std::time::Duration;

    use ferrent_engine::{EngineEvent, TorrentState};
    use tokio::sync::broadcast::error::RecvError;

    tokio::spawn(async move {
        let mut known: HashMap<u64, (String, TorrentState)> = HashMap::new();
        let mut ticker = tokio::time::interval(Duration::from_secs(2));
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    Ok(EngineEvent::Added(status)) => {
                        known.insert(status.id, (status.name, status.state));
                    }
                    Ok(EngineEvent::StateChanged { id, state }) => {
                        let previous = known.get(&id).map(|(_, held)| held.clone());
                        let name = known
                            .get(&id)
                            .map(|(name, _)| name.clone())
                            .or_else(|| app.mirror.get(id).map(|status| status.name))
                            .unwrap_or_default();
                        if previous.as_ref() != Some(&state) {
                            app.log_event(
                                Entry::at("state", id, name.clone()).with_transition(
                                    &previous.map(|state| state.to_string()).unwrap_or_default(),
                                    &state.to_string(),
                                ),
                                false,
                            );
                        }
                        known.insert(id, (name, state));
                    }
                    Ok(EngineEvent::Removed { id }) => {
                        known.remove(&id);
                    }
                    Ok(_) => {}
                    Err(RecvError::Lagged(skipped)) => {
                        eprintln!("event log lagged by {skipped} events");
                    }
                    Err(RecvError::Closed) => break,
                },
                _ = ticker.tick() => app.flush_events(),
            }
        }
        app.flush_events();
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemoryStore;

    fn entry(kind: &str, id: u64) -> Entry {
        Entry::at(kind, id, format!("torrent-{id}"))
    }

    #[test]
    fn entries_come_back_newest_first() {
        let mut store = MemoryStore::new();
        record(&mut store, entry("added", 1)).expect("record");
        record(&mut store, entry("state", 1)).expect("record");

        let all = list(&store, 10);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].kind, "state");
        assert_eq!(all[1].kind, "added");
        assert_eq!(all[0].seq, 2);
    }

    #[test]
    fn the_ring_drops_the_oldest_beyond_the_cap() {
        let mut store = MemoryStore::new();
        for index in 0..(CAP + 3) {
            record(&mut store, entry("state", index)).expect("record");
        }
        let all = list(&store, usize::MAX);
        assert_eq!(all.len(), usize::try_from(CAP).expect("cap fits"));
        assert_eq!(all[0].torrent_id, CAP + 2);
        assert_eq!(all[all.len() - 1].torrent_id, 3, "the first three are gone");
    }

    #[test]
    fn kinds_and_torrents_can_be_filtered() {
        let mut store = MemoryStore::new();
        record(&mut store, entry("added", 1)).expect("record");
        record(&mut store, entry("state", 1)).expect("record");
        record(&mut store, entry("state", 2)).expect("record");

        assert_eq!(list_kind(&store, "state", 10).len(), 2);
        assert_eq!(list_kind(&store, "state", 1)[0].torrent_id, 2);
        assert_eq!(list_torrent(&store, 1, 10).len(), 2);
        assert_eq!(list_torrent(&store, 2, 10).len(), 1);
    }

    #[test]
    fn a_transition_keeps_both_sides() {
        let entry = Entry::at("state", 7, "probe").with_transition("downloading", "seeding");
        assert_eq!(entry.from, "downloading");
        assert_eq!(entry.to, "seeding");
    }
}
