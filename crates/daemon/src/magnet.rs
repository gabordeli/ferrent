//! Magnet metadata sweeper.
//!
//! A magnet add has no info dict at add time, so the store keeps the URI as a
//! placeholder. libtorrent fetches the metadata from the swarm; this task swaps
//! the URI for the real `.torrent` blob, which is what makes a restart restore
//! without the magnet and without a full recheck.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use ferrent_engine::{TorrentEngine, TorrentId};

use crate::persist;
use crate::rpc::AppState;
use crate::store::StateStore;

/// How often the sweeper looks for freshly arrived metadata.
const SWEEP_INTERVAL: Duration = Duration::from_secs(10);

/// Stores the metainfo of every pending torrent that has one; returns the ids
/// that are settled (stored now).
pub fn sweep(
    engine: &mut dyn TorrentEngine,
    store: &mut dyn StateStore,
    pending: &BTreeSet<TorrentId>,
) -> Vec<TorrentId> {
    let mut settled = Vec::new();
    for &id in pending {
        match engine.metainfo(id) {
            Ok(Some(metainfo)) => match persist::save_metainfo(store, id, &metainfo) {
                Ok(()) => settled.push(id),
                Err(error) => eprintln!("metainfo {id}: {error}"),
            },
            Ok(None) => {}
            Err(error) => eprintln!("metainfo {id}: {error}"),
        }
    }
    settled
}

/// Runs [`sweep`] until the daemon exits.
pub fn spawn(state: Arc<AppState>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(SWEEP_INTERVAL);
        loop {
            ticker.tick().await;
            let pending = match state.magnet_pending.lock() {
                Ok(set) => set.clone(),
                Err(error) => {
                    eprintln!("magnet set poisoned: {error}");
                    continue;
                }
            };
            if pending.is_empty() {
                continue;
            }
            let engine = Arc::clone(&state.engine);
            let store = Arc::clone(&state.store);
            let settled = tokio::task::spawn_blocking(move || {
                let mut engine = engine.lock().expect("engine mutex poisoned");
                let mut store = store.lock().expect("state store mutex poisoned");
                sweep(&mut **engine, &mut **store, &pending)
            })
            .await
            .unwrap_or_default();
            for id in settled {
                state.magnet_settled(id);
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use ferrent_engine::{
        AddTorrent, EngineError, EngineEvent, TorrentId, TorrentLimits, TorrentStatus,
    };

    use super::*;
    use crate::store::MemoryStore;

    /// An engine that has metadata for some ids and not for others.
    struct StubEngine {
        metainfo: BTreeMap<TorrentId, Vec<u8>>,
    }

    impl TorrentEngine for StubEngine {
        fn add_torrent(&mut self, _spec: AddTorrent) -> Result<TorrentId, EngineError> {
            unreachable!()
        }

        fn restore_torrent(
            &mut self,
            _id: TorrentId,
            _spec: AddTorrent,
            _paused: bool,
        ) -> Result<(), EngineError> {
            unreachable!()
        }

        fn request_resume_data(&mut self, _id: TorrentId) -> Result<(), EngineError> {
            unreachable!()
        }

        fn take_resume_data(&mut self, _id: TorrentId) -> Result<Option<Vec<u8>>, EngineError> {
            unreachable!()
        }

        fn metainfo(&mut self, id: TorrentId) -> Result<Option<Vec<u8>>, EngineError> {
            Ok(self.metainfo.get(&id).cloned())
        }

        fn pause(&mut self, _id: TorrentId) -> Result<(), EngineError> {
            unreachable!()
        }

        fn resume(&mut self, _id: TorrentId) -> Result<(), EngineError> {
            unreachable!()
        }

        fn set_torrent_limits(
            &mut self,
            _id: TorrentId,
            _limits: TorrentLimits,
        ) -> Result<(), EngineError> {
            unreachable!()
        }

        fn move_storage(
            &mut self,
            _id: TorrentId,
            _path: std::path::PathBuf,
        ) -> Result<(), EngineError> {
            unreachable!()
        }

        fn remove(&mut self, _id: TorrentId, _delete_files: bool) -> Result<(), EngineError> {
            unreachable!()
        }

        fn move_in_queue(
            &mut self,
            _id: TorrentId,
            _direction: ferrent_engine::QueueDirection,
        ) -> Result<(), EngineError> {
            unreachable!()
        }

        fn list(&self) -> Vec<TorrentStatus> {
            Vec::new()
        }

        fn status(&self, _id: TorrentId) -> Result<TorrentStatus, EngineError> {
            unreachable!()
        }

        fn subscribe(&self) -> tokio::sync::broadcast::Receiver<EngineEvent> {
            unreachable!()
        }

        fn settings(&self) -> ferrent_engine::EngineSettings {
            ferrent_engine::EngineSettings::default()
        }

        fn set_settings(&mut self, _settings: ferrent_engine::EngineSettings) {}
    }

    #[test]
    fn sweep_stores_ready_metainfo_and_keeps_waiting() {
        let mut engine = StubEngine {
            metainfo: BTreeMap::from([(7, b"real-metainfo".to_vec())]),
        };
        let mut store = MemoryStore::new();
        let pending = BTreeSet::from([7, 8]);
        let settled = sweep(&mut engine, &mut store, &pending);
        assert_eq!(settled, vec![7]);
        assert_eq!(
            store
                .get("torrent:7:metainfo")
                .expect("metainfo")
                .as_deref(),
            Some(b"real-metainfo".as_slice())
        );
        assert_eq!(store.get("torrent:8:metainfo").expect("metainfo"), None);
    }
}
