//! The engine contract.

use std::path::PathBuf;

use tokio::sync::broadcast;

use crate::{
    AddTorrent, EngineError, EngineEvent, EngineSettings, NetworkStatus, PieceMap, QueueDirection,
    TorrentFileInfo, TorrentId, TorrentLimits, TorrentPeerInfo, TorrentStatus, TorrentTrackerInfo,
};

/// Synchronous torrent engine contract.
///
/// Implementations own their worker thread (or use a blocking session) and must
/// not block an async runtime worker. The daemon talks to the engine from a
/// dedicated thread and forwards [`EngineEvent`]s to its state mirror.
pub trait TorrentEngine: Send + 'static {
    /// Adds a torrent and returns its engine-assigned id.
    fn add_torrent(&mut self, spec: AddTorrent) -> Result<TorrentId, EngineError>;

    /// Restores a torrent with a stable id (used by the daemon on startup).
    fn restore_torrent(
        &mut self,
        id: TorrentId,
        spec: AddTorrent,
        paused: bool,
    ) -> Result<(), EngineError>;

    /// Requests fastresume data for a torrent.
    fn request_resume_data(&mut self, id: TorrentId) -> Result<(), EngineError>;

    /// Takes previously requested fastresume data, if it is ready.
    fn take_resume_data(&mut self, id: TorrentId) -> Result<Option<Vec<u8>>, EngineError>;

    /// Returns the torrent's `.torrent` bytes once the metadata is known.
    ///
    /// A magnet starts without an info dict; the engine reports `Ok(None)` until
    /// the metadata arrives from the swarm.
    fn metainfo(&mut self, id: TorrentId) -> Result<Option<Vec<u8>>, EngineError> {
        let _ = id;
        Ok(None)
    }

    /// Pauses a torrent. Idempotent when it is already paused.
    fn pause(&mut self, id: TorrentId) -> Result<(), EngineError>;

    /// Resumes a torrent. Idempotent when it is already downloading.
    fn resume(&mut self, id: TorrentId) -> Result<(), EngineError>;

    /// Applies per-torrent rate and connection limits.
    fn set_torrent_limits(
        &mut self,
        id: TorrentId,
        limits: TorrentLimits,
    ) -> Result<(), EngineError>;

    /// Moves the payload to a new save path.
    ///
    /// Implementations set [`crate::TorrentState::Moving`] while the move is in
    /// progress and return to the previous state when it completes.
    fn move_storage(&mut self, id: TorrentId, path: PathBuf) -> Result<(), EngineError>;

    /// Pauses every torrent in `ids`; returns how many transitions succeeded.
    fn pause_many(&mut self, ids: &[TorrentId]) -> usize {
        ids.iter().filter(|&&id| self.pause(id).is_ok()).count()
    }

    /// Resumes every torrent in `ids`; returns how many transitions succeeded.
    fn resume_many(&mut self, ids: &[TorrentId]) -> usize {
        ids.iter().filter(|&&id| self.resume(id).is_ok()).count()
    }

    /// Removes a torrent and its engine state.
    ///
    /// With `delete_files` the torrent's payload is deleted from its save path.
    fn remove(&mut self, id: TorrentId, delete_files: bool) -> Result<(), EngineError>;

    /// Moves a torrent one slot up or down in the download queue.
    fn move_in_queue(
        &mut self,
        id: TorrentId,
        direction: QueueDirection,
    ) -> Result<(), EngineError>;

    /// Returns a snapshot of every torrent, sorted by id.
    fn list(&self) -> Vec<TorrentStatus>;

    /// Returns one torrent snapshot.
    fn status(&self, id: TorrentId) -> Result<TorrentStatus, EngineError>;

    /// Returns the file list of one torrent.
    fn files(&mut self, id: TorrentId) -> Result<Vec<TorrentFileInfo>, EngineError> {
        let _ = id;
        Ok(Vec::new())
    }

    /// Which pieces are on disk; `None` when the engine has no such torrent.
    fn piece_map(&mut self, id: TorrentId) -> Result<Option<PieceMap>, EngineError> {
        let _ = id;
        Ok(None)
    }

    /// Replaces the per-file priorities (0 skip, 1 low, 4 normal, 7 high).
    ///
    /// The slice holds one entry per file, in the order of [`Self::files`].
    fn set_file_priorities(
        &mut self,
        id: TorrentId,
        priorities: &[i32],
    ) -> Result<(), EngineError> {
        let _ = (id, priorities);
        Ok(())
    }

    /// Asks the engine to verify the existing data against the hashes.
    fn force_recheck(&mut self, id: TorrentId) -> Result<(), EngineError> {
        let _ = id;
        Ok(())
    }

    /// Renames one file inside a torrent (index from [`Self::files`]).
    fn rename_file(&mut self, id: TorrentId, index: usize, name: &str) -> Result<(), EngineError> {
        let _ = (id, index, name);
        Ok(())
    }

    /// Downloads the pieces in order, which makes streaming possible.
    fn set_sequential(&mut self, id: TorrentId, on: bool) -> Result<(), EngineError> {
        let _ = (id, on);
        Ok(())
    }

    /// Turns super-seeding on or off for one torrent.
    fn set_super_seeding(&mut self, id: TorrentId, on: bool) -> Result<(), EngineError> {
        let _ = (id, on);
        Ok(())
    }

    /// Boosts (or releases) the first and the last piece of a torrent.
    ///
    /// A magnet without metadata has no piece indexes yet; the engine reports
    /// the request as unsupported until the info dict arrives.
    fn set_piece_boost(
        &mut self,
        id: TorrentId,
        first: bool,
        last: bool,
    ) -> Result<(), EngineError> {
        let _ = (id, first, last);
        Ok(())
    }

    /// Adds one announce URL to a torrent.
    fn add_tracker(&mut self, id: TorrentId, url: &str) -> Result<(), EngineError> {
        let _ = (id, url);
        Ok(())
    }

    /// Removes one announce URL from a torrent.
    fn remove_tracker(&mut self, id: TorrentId, url: &str) -> Result<(), EngineError> {
        let _ = (id, url);
        Ok(())
    }

    /// The torrent's web seeds (HTTP mirrors declared in the metainfo).
    fn web_seeds(&mut self, id: TorrentId) -> Result<Vec<String>, EngineError> {
        let _ = id;
        Ok(Vec::new())
    }

    /// Replaces every web seed of a torrent.
    fn set_web_seeds(&mut self, id: TorrentId, urls: &[String]) -> Result<(), EngineError> {
        let _ = (id, urls);
        Ok(())
    }

    /// Installs an IP blocklist (inclusive `start..=end` ranges, IPv4).
    fn set_ip_filter(&mut self, ranges: &[(u32, u32)]) -> Result<(), EngineError> {
        let _ = ranges;
        Ok(())
    }

    /// Builds a .torrent for a path on the engine host.
    fn create_torrent(
        &mut self,
        spec: crate::CreateTorrentSpec,
    ) -> Result<crate::CreatedTorrent, EngineError> {
        let _ = spec;
        Err(EngineError::Rejected {
            reason: "torrent creation is not supported by this engine".to_owned(),
        })
    }

    /// Returns the connected peers of one torrent.
    fn peers(&mut self, id: TorrentId) -> Result<Vec<TorrentPeerInfo>, EngineError> {
        let _ = id;
        Ok(Vec::new())
    }

    /// Returns the trackers of one torrent.
    fn trackers(&mut self, id: TorrentId) -> Result<Vec<TorrentTrackerInfo>, EngineError> {
        let _ = id;
        Ok(Vec::new())
    }

    /// Announces to every tracker now instead of waiting for the interval.
    ///
    /// libtorrent parks a tracker that failed in a host-scoped backoff that
    /// only a session restart used to clear; this is the way out.
    fn force_announce(&mut self, id: TorrentId) -> Result<(), EngineError> {
        let _ = id;
        Ok(())
    }

    /// Session-level network facts: the bound listen port and whether an
    /// inbound peer connection has ever arrived.
    fn network_status(&self) -> NetworkStatus {
        NetworkStatus::default()
    }

    /// The DHT, PEX and LSD switches the session is actually running with.
    ///
    /// Engines that do not model them report the libtorrent defaults.
    fn discovery(&mut self) -> (bool, bool, bool) {
        (true, true, true)
    }

    /// Returns the current engine settings.
    fn settings(&self) -> EngineSettings;

    /// Replaces the engine settings.
    fn set_settings(&mut self, settings: EngineSettings);

    /// Subscribes to engine events.
    ///
    /// Delivery is best-effort: a subscriber that falls behind may lag rather
    /// than block the engine.
    fn subscribe(&self) -> broadcast::Receiver<EngineEvent>;
}
