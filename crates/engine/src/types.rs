//! Engine-agnostic value types.

use std::fmt;
use std::path::PathBuf;

/// Stable identifier assigned by the engine to a torrent.
pub type TorrentId = u64;

/// Lifecycle state of a torrent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TorrentState {
    Queued,
    Checking,
    Downloading,
    Seeding,
    Paused,
    /// The engine is moving the payload to a new save path.
    Moving,
    Error(String),
}

impl fmt::Display for TorrentState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Queued => f.write_str("queued"),
            Self::Checking => f.write_str("checking"),
            Self::Downloading => f.write_str("downloading"),
            Self::Seeding => f.write_str("seeding"),
            Self::Paused => f.write_str("paused"),
            Self::Moving => f.write_str("moving"),
            Self::Error(message) => write!(f, "error: {message}"),
        }
    }
}

/// Point-in-time snapshot of a torrent.
#[derive(Debug, Clone, PartialEq)]
pub struct TorrentStatus {
    pub id: TorrentId,
    /// v1 info hash as 40 lowercase hex characters.
    pub infohash: String,
    pub name: String,
    /// Directory the torrent's files are written to, as the engine resolved it.
    pub save_path: PathBuf,
    pub total_bytes: u64,
    pub state: TorrentState,
    /// Completion ratio in `0.0..=1.0`.
    pub progress: f32,
    pub download_rate: u64,
    pub upload_rate: u64,
    /// Payload bytes uploaded since the torrent was added (all-time).
    pub uploaded_bytes: u64,
    /// Payload bytes downloaded since the torrent was added (all-time).
    pub downloaded_bytes: u64,
    /// Connected seeds reported by the engine.
    pub seeds: u32,
    /// Connected peers reported by the engine.
    pub peers: u32,
    /// Estimated seconds to completion; zero when unknown.
    pub eta_seconds: u32,
    /// Position in the download queue; negative when the engine has none.
    pub queue_position: i32,
    /// Pieces are requested in order (streaming mode).
    pub sequential: bool,
    /// The torrent seeds without advertising itself as a full seed.
    pub super_seeding: bool,
    /// The first piece is boosted, so the head of the payload is usable early.
    pub first_piece: bool,
    /// The last piece is boosted (media tails, end-of-archive metadata).
    pub last_piece: bool,
    /// The engine is hashing existing data, even when the torrent is paused.
    ///
    /// A user pause does not abort a running check; `state` then stays
    /// `Paused`, so the fastresume saver needs this separate flag.
    pub checking: bool,
}

/// Direction of a queue move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueDirection {
    Up,
    Down,
}

/// Where a new torrent comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TorrentSource {
    /// Raw `.torrent` metainfo bytes.
    Metainfo(Vec<u8>),
    /// Magnet URI.
    Magnet(String),
}

/// Request to add a torrent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddTorrent {
    pub name: String,
    /// Known size in bytes, or `0` when the metadata is not available yet.
    pub total_bytes: u64,
    pub source: TorrentSource,
    pub save_path: PathBuf,
    /// Fastresume data returned by [`crate::TorrentEngine::take_resume_data`].
    pub resume_data: Option<Vec<u8>>,
}

/// Engine-wide rate limits. A value of `0` means unlimited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineSettings {
    /// Download limit in bytes per second.
    pub download_rate_limit: u64,
    /// Upload limit in bytes per second.
    pub upload_rate_limit: u64,
    /// Treat newly added torrents as complete without an initial file check.
    pub seed_mode: bool,
    /// Maximum number of simultaneously downloading torrents; `0` uses the
    /// engine's 20 000 soak head-room.
    pub active_downloads: u32,
    /// Maximum number of simultaneously seeding torrents; `0` uses the engine's
    /// 20 000 soak head-room.
    pub active_seeds: u32,
    /// Maximum number of active torrents; `0` uses the engine's 20 000 soak
    /// head-room.
    pub active_limit: u32,
    /// libtorrent `listen_interfaces` (e.g. `0.0.0.0:6881`); empty leaves the
    /// engine default.
    pub listen_interfaces: String,
    /// libtorrent `outgoing_interfaces` (e.g. `wg0/10.8.0.2`); empty means
    /// "any".
    pub outgoing_interfaces: String,
    /// Trackers added to torrents whose metainfo has no announce URL.
    pub default_trackers: Vec<String>,
    /// Outbound proxy: `none`, `http`, `http_pw`, `socks5` or `socks5_pw`.
    /// An empty value keeps the engine default (no proxy).
    pub proxy_type: String,
    pub proxy_host: String,
    pub proxy_port: u16,
    pub proxy_username: String,
    pub proxy_password: String,
    /// Send peer connections through the proxy too.
    pub proxy_peer_connections: bool,
    /// Peer encryption: `enabled`, `forced` or `disabled`; empty = enabled.
    pub encryption: String,
    pub upnp: bool,
    pub natpmp: bool,
    /// Announce to the DHT swarm (libtorrent `enable_dht`).
    pub dht: bool,
    /// Peer exchange between connected clients (`disable_pex` inverted).
    pub pex: bool,
    /// Local service discovery (libtorrent `enable_lsd`).
    pub lsd: bool,
}

impl Default for EngineSettings {
    fn default() -> Self {
        Self {
            download_rate_limit: 0,
            upload_rate_limit: 0,
            seed_mode: false,
            active_downloads: 0,
            active_seeds: 0,
            active_limit: 0,
            listen_interfaces: String::new(),
            outgoing_interfaces: String::new(),
            default_trackers: Vec::new(),
            proxy_type: String::new(),
            proxy_host: String::new(),
            proxy_port: 0,
            proxy_username: String::new(),
            proxy_password: String::new(),
            proxy_peer_connections: false,
            encryption: String::new(),
            // libtorrent enables both by default; keep that unless configured.
            upnp: true,
            natpmp: true,
            dht: true,
            pex: true,
            lsd: true,
        }
    }
}

/// One torrent-creation request, resolved on the engine host.
#[derive(Debug, Clone, PartialEq)]
pub struct CreateTorrentSpec {
    /// File or directory to publish.
    pub path: std::path::PathBuf,
    /// Piece size in bytes; `0` picks a 256 KiB default.
    pub piece_length: u32,
    pub trackers: Vec<String>,
}

/// The resulting metainfo and its v1 info hash.
#[derive(Debug, Clone, PartialEq)]
pub struct CreatedTorrent {
    pub metainfo: Vec<u8>,
    pub infohash: String,
}

/// Per-torrent limits. A value of `0` means unlimited.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TorrentLimits {
    /// Download limit in bytes per second.
    pub download_rate_limit: u64,
    /// Upload limit in bytes per second.
    pub upload_rate_limit: u64,
    /// Maximum number of peer connections.
    pub connections_limit: u32,
    /// Maximum number of unchoked upload slots.
    pub upload_slots_limit: u32,
}

/// Delta emitted by the engine. Consumers apply these to their state mirror.
#[derive(Debug, Clone, PartialEq)]
pub enum EngineEvent {
    Added(TorrentStatus),
    StateChanged {
        id: TorrentId,
        state: TorrentState,
    },
    /// The torrent reached 100% and fired exactly once per engine lifetime.
    Finished {
        id: TorrentId,
    },
    Progress {
        id: TorrentId,
        /// The engine's current state. A paused flag change (for example the
        /// libtorrent queue pausing a seed) is only visible here, not in a
        /// state-change alert.
        state: TorrentState,
        progress: f32,
        download_rate: u64,
        upload_rate: u64,
        queue_position: i32,
        /// Connected seeds, as the engine sees them.
        seeds: i32,
        /// Connected peers (leechers), as the engine sees them.
        peers: i32,
        /// Payload size; `0` until a magnet's metadata arrives, so the
        /// mirror can learn it after the add asked with `0`.
        total_bytes: u64,
    },
    Removed {
        id: TorrentId,
    },
}

/// Errors returned by engine operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineError {
    AlreadyExists {
        id: TorrentId,
    },
    NotFound {
        id: TorrentId,
    },
    InvalidTransition {
        id: TorrentId,
        from: TorrentState,
        action: &'static str,
    },
    Rejected {
        reason: String,
    },
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyExists { id } => write!(f, "torrent {id} already exists"),
            Self::NotFound { id } => write!(f, "torrent {id} not found"),
            Self::InvalidTransition { id, from, action } => {
                write!(f, "cannot {action} torrent {id} while it is {from}")
            }
            Self::Rejected { reason } => f.write_str(reason),
        }
    }
}

impl std::error::Error for EngineError {}

/// One file inside a torrent.
#[derive(Debug, Clone, PartialEq)]
pub struct TorrentFileInfo {
    pub path: String,
    pub size: u64,
    pub progress: f32,
    pub priority: i32,
}

/// One connected peer.
#[derive(Debug, Clone, PartialEq)]
pub struct TorrentPeerInfo {
    pub endpoint: String,
    pub client: String,
    pub progress: f32,
    pub download_rate: u64,
    pub upload_rate: u64,
}

/// Session-level network facts behind the daemon's connection page.
///
/// These answer "is the incoming port usable?" without asking an external
/// service: the engine knows which port it really bound and whether a peer ever
/// connected from the outside.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetworkStatus {
    /// The port the session actually listens on; `0` when it is not listening.
    pub listen_port: u16,
    /// Whether any inbound peer connection arrived since the session started.
    ///
    /// A true value proves the port forward (and the firewall) let a stranger
    /// in; false is inconclusive on a quiet swarm.
    pub has_incoming_connections: bool,
    /// `upnp` or `natpmp` when libtorrent mapped the port; empty otherwise.
    pub portmap_transport: String,
    /// The external port the router opened; `0` when no mapping succeeded.
    pub portmap_port: u16,
    /// The last mapping failure, empty after a successful mapping.
    pub portmap_error: String,
}

/// Which pieces of a torrent are on disk.
///
/// One bit per piece, LSB first in each byte (the bridge packs it this way),
/// so a 1 M-piece torrent costs 128 KB on the wire.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PieceMap {
    pub num_pieces: u32,
    /// Bytes per piece; `0` while the metadata is not available.
    pub piece_size: u32,
    pub bits: Vec<u8>,
}

impl PieceMap {
    #[must_use]
    pub fn has(&self, piece: u32) -> bool {
        let byte = (piece / 8) as usize;
        self.bits
            .get(byte)
            .is_some_and(|byte| byte & (1u8 << (piece % 8)) != 0)
    }

    /// The number of pieces on disk, ignoring any padding in the last byte.
    #[must_use]
    pub fn have_count(&self) -> u32 {
        (0..self.num_pieces)
            .filter(|piece| self.has(*piece))
            .count() as u32
    }
}

/// One tracker announce entry.
#[derive(Debug, Clone, PartialEq)]
pub struct TorrentTrackerInfo {
    pub url: String,
    /// Machine-readable announce state: `working`, `updating`, `unverified` or
    /// `error`.
    pub status: String,
    pub seeds: u32,
    pub leechers: u32,
    /// The tracker's own message, or the announce error text.
    pub message: String,
    /// Seconds until the next announce (0 when unknown).
    pub next_announce: u32,
    /// Consecutive failed announce attempts.
    pub fails: u32,
}

#[cfg(test)]
mod piece_map_tests {
    use super::PieceMap;

    #[test]
    fn the_piece_bits_are_lsb_first() {
        // 10 pieces, 0/1/9 present: byte 0 = 0b0000_0011, byte 1 = 0b0000_0010.
        let map = PieceMap {
            num_pieces: 10,
            piece_size: 16 * 1024,
            bits: vec![0b0000_0011, 0b0000_0010],
        };
        assert!(map.has(0));
        assert!(map.has(1));
        assert!(!map.has(2));
        assert!(map.has(9));
        assert!(!map.has(10), "past the end is missing, not a panic");
        assert_eq!(map.have_count(), 3);
    }
}
