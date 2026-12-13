//! Connection helpers shared by the GUI shell and its tests.

use std::fs;
use std::path::PathBuf;

use ferrent_protocol::client::{AuthClient, connect as protocol_connect};
use ferrent_protocol::tls::fingerprint_from_pem;
use ferrent_protocol::v1::{
    AddTrackerRequest, ClearDeadDeliveriesRequest, CreateLabelRequest, CreateTorrentRequest,
    CreateUserRequest, DeleteLabelRequest, DeleteUserRequest, EventEntry, ForceAnnounceRequest,
    GetAutoAddStatusRequest, GetConfigRequest, GetDisksRequest, GetHookStatusRequest,
    GetNotificationStatusRequest, GetPieceMapRequest, GetRssStatusRequest, GetStatsRequest,
    GetStatusRequest, GetTorrentFilesRequest, GetTorrentMetainfoRequest, GetTorrentPeersRequest,
    GetTorrentTrackersRequest, GetWebSeedsRequest, ImportPreviewRequest, ImportStateRequest,
    ImportStateResponse, ImportTorrentEntry, Label, LabelEntry, ListAuditRequest,
    ListEventsRequest, ListLabelsRequest, ListTorrentsRequest, ListUsersRequest,
    PreviewRssFeedRequest, RecheckTorrentRequest, RefreshBlocklistRequest, RemoveTrackerRequest,
    RenameTorrentFileRequest, RenameTorrentRequest, RotateUserTokenRequest, RssPreviewItem,
    ScanAutoAddRequest, SendTestNotificationRequest, SetConfigRequest, SetFilePrioritiesRequest,
    SetPieceBoostRequest, SetSequentialRequest, SetSuperSeedingRequest, SetTorrentLabelRequest,
    SetUserPasswordRequest, SetUserRoleRequest, SetWebSeedsRequest, SortField,
    TestListenPortRequest, Torrent, TorrentFile, TorrentPeer, TorrentTracker, UpdateLabelRequest,
};

use crate::config::ServerProfile;
use crate::settings::{DiskRow, ZoneView};

/// Number of rows fetched per server-side page request.
pub const PAGE_SIZE: u32 = 100;

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub server: String,
    pub ca: PathBuf,
    pub token: String,
}

impl From<&ServerProfile> for ServerConfig {
    fn from(profile: &ServerProfile) -> Self {
        Self {
            server: profile.server.clone(),
            ca: profile.ca.clone(),
            token: profile.token.clone(),
        }
    }
}

/// Server-side list query.
#[derive(Debug, Clone)]
pub struct ListQuery {
    pub filter: String,
    pub state: Option<i32>,
    pub label: String,
    pub sort: SortField,
    pub descending: bool,
    pub offset: u32,
    pub limit: u32,
}

impl Default for ListQuery {
    fn default() -> Self {
        Self {
            filter: String::new(),
            state: None,
            label: String::new(),
            sort: SortField::Id,
            descending: false,
            offset: 0,
            limit: PAGE_SIZE,
        }
    }
}

/// One server-side page.
#[derive(Debug, Clone, Default)]
pub struct Page {
    pub torrents: Vec<Torrent>,
    pub total: u32,
}

/// Aggregate status shown by the server manager and the sidebar counters.
#[derive(Debug, Clone, Default)]
pub struct ServerStatus {
    pub torrent_count: u32,
    pub download_rate: u64,
    pub upload_rate: u64,
    pub free_space_bytes: u64,
    pub downloading: u32,
    pub seeding: u32,
    pub queued: u32,
    pub paused: u32,
    pub error: u32,
    pub checking: u32,
    pub moving: u32,
    pub active: u32,
    /// Installed IP blocklist ranges; `0` when none is loaded.
    pub blocklist_ranges: u32,
    /// Scheduler master switch and the level it currently enforces.
    pub scheduler_enabled: bool,
    pub scheduler_level: String,
    pub scheduler_next_unix: i64,
    /// Whether the daemon platform is tested for the Deluge import.
    pub import_enabled: bool,
    /// The incoming peer port the session really bound; `0` when not listening.
    pub listen_port: u32,
    /// Whether a peer has connected from the outside since the session started.
    pub has_incoming_connections: bool,
    /// Configured incoming port; `0` means the engine default.
    pub configured_listen_port: u32,
    /// "upnp" or "natpmp" when libtorrent mapped the port, empty otherwise.
    pub portmap_transport: String,
    /// The external port the router opened; `0` when no mapping succeeded.
    pub portmap_port: u32,
    /// The last mapping failure, empty after a successful mapping.
    pub portmap_error: String,
    /// Whether the config asked for UPnP/NAT-PMP at all.
    pub portmap_enabled: bool,
    /// Who the daemon sees behind this token.
    pub actor: String,
    /// "viewer", "operator" or "admin".
    pub role: String,
    /// Resident memory of the daemon process; seeding keeps file cache live.
    pub process_rss_bytes: u64,
    /// File-backed page cache charged to the daemon's cgroup.
    pub process_cache_bytes: u64,
}

/// Result of the daemon's connection self-test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortTest {
    pub listen_port: u32,
    pub listening: bool,
    pub incoming_seen: bool,
    pub configured_port: u32,
    pub detail: String,
}

/// Reads the CA certificate and returns its SHA-256 fingerprint.
pub fn fingerprint(config: &ServerConfig) -> Result<String, String> {
    let pem = fs::read_to_string(&config.ca)
        .map_err(|error| format!("cannot read CA {}: {error}", config.ca.display()))?;
    fingerprint_from_pem(&pem)
        .map_err(|error| format!("invalid CA {}: {error}", config.ca.display()))
}

/// Connects over TLS using the CA certificate as the pinned trust anchor.
pub async fn connect(config: &ServerConfig) -> Result<AuthClient, String> {
    let pem = fs::read_to_string(&config.ca)
        .map_err(|error| format!("cannot read CA {}: {error}", config.ca.display()))?;
    protocol_connect(&config.server, &pem, &config.token)
        .await
        .map_err(|error| error.to_string())
}

/// Fetches one filtered, sorted page from the daemon.
pub async fn list(client: &AuthClient, query: &ListQuery) -> Result<Page, String> {
    let mut client = client.clone();
    let response = client
        .list_torrents(ListTorrentsRequest {
            filter: query.filter.clone(),
            sort: query.sort as i32,
            descending: query.descending,
            offset: query.offset,
            limit: query.limit,
            state_filter: query.state.unwrap_or(0),
            label_filter: query.label.clone(),
        })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?;
    let response = response.into_inner();
    Ok(Page {
        torrents: response.torrents,
        total: response.total,
    })
}

/// Fetches aggregate status for the server manager.
pub async fn status(client: &AuthClient) -> Result<ServerStatus, String> {
    let mut client = client.clone();
    let response = client
        .get_status(GetStatusRequest {})
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(ServerStatus {
        torrent_count: response.torrent_count,
        download_rate: response.download_rate,
        upload_rate: response.upload_rate,
        free_space_bytes: response.free_space_bytes,
        downloading: response.downloading_count,
        seeding: response.seeding_count,
        queued: response.queued_count,
        paused: response.paused_count,
        error: response.error_count,
        checking: response.checking_count,
        moving: response.moving_count,
        active: response.active_count,
        blocklist_ranges: response.blocklist_ranges,
        scheduler_enabled: response.scheduler_enabled,
        scheduler_level: response.scheduler_level,
        scheduler_next_unix: response.scheduler_next_unix,
        import_enabled: response.import_enabled,
        listen_port: response.listen_port,
        has_incoming_connections: response.has_incoming_connections,
        configured_listen_port: response.configured_listen_port,
        portmap_transport: response.portmap_transport,
        portmap_port: response.portmap_port,
        portmap_error: response.portmap_error,
        portmap_enabled: response.portmap_enabled,
        actor: response.actor,
        role: response.role,
        process_rss_bytes: response.process_rss_bytes,
        process_cache_bytes: response.process_cache_bytes,
    })
}

/// Runs the daemon's connection self-test.
pub async fn test_listen_port(client: &AuthClient) -> Result<PortTest, String> {
    let mut client = client.clone();
    let response = client
        .test_listen_port(TestListenPortRequest {})
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(PortTest {
        listen_port: response.listen_port,
        listening: response.listening,
        incoming_seen: response.incoming_seen,
        configured_port: response.configured_port,
        detail: response.detail,
    })
}

/// Asks the daemon to announce to every tracker now.
pub async fn force_announce(client: &AuthClient, id: u64) -> Result<(), String> {
    let mut client = client.clone();
    client
        .force_announce(ForceAnnounceRequest { id })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?;
    Ok(())
}

/// Connects and validates one profile; used by the server manager.
pub async fn probe(config: &ServerConfig) -> Result<ServerStatus, String> {
    let client = connect(config).await?;
    status(&client).await
}

/// Fetches the file list of one torrent.
pub async fn files(client: &AuthClient, id: u64) -> Result<Vec<TorrentFile>, String> {
    let mut client = client.clone();
    let response = client
        .get_torrent_files(GetTorrentFilesRequest { id })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(response.files)
}

/// Asks the daemon to re-check a torrent's data on disk.
pub async fn recheck_torrent(client: &AuthClient, id: u64) -> Result<(), String> {
    let mut client = client.clone();
    client
        .recheck_torrent(RecheckTorrentRequest { id })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?;
    Ok(())
}

/// The stored .torrent blob of one torrent, for a save dialog.
pub async fn torrent_metainfo(client: &AuthClient, id: u64) -> Result<(Vec<u8>, String), String> {
    let mut client = client.clone();
    let response = client
        .get_torrent_metainfo(GetTorrentMetainfoRequest { id })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok((response.metainfo, response.name))
}

/// Renames one file inside a torrent and returns the refreshed file list.
pub async fn rename_torrent_file(
    client: &AuthClient,
    id: u64,
    index: u32,
    name: &str,
) -> Result<Vec<TorrentFile>, String> {
    let mut client = client.clone();
    let response = client
        .rename_torrent_file(RenameTorrentFileRequest {
            id,
            index,
            name: name.to_owned(),
        })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(response.files)
}

/// Renames the torrent in the listing; returns the new name.
pub async fn rename_torrent(client: &AuthClient, id: u64, name: &str) -> Result<String, String> {
    let mut client = client.clone();
    let response = client
        .rename_torrent(RenameTorrentRequest {
            id,
            name: name.to_owned(),
        })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(response
        .torrent
        .map(|torrent| torrent.name)
        .unwrap_or_default())
}

/// Downloads the torrent's pieces in order (or back to rarest-first).
pub async fn set_sequential(client: &AuthClient, id: u64, on: bool) -> Result<(), String> {
    let mut client = client.clone();
    client
        .set_sequential(SetSequentialRequest { id, on })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?;
    Ok(())
}

/// Boosts or releases the first and the last piece of a torrent.
pub async fn set_piece_boost(
    client: &AuthClient,
    id: u64,
    first: bool,
    last: bool,
) -> Result<(), String> {
    let mut client = client.clone();
    client
        .set_piece_boost(SetPieceBoostRequest {
            id,
            first: Some(first),
            last: Some(last),
        })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?;
    Ok(())
}

/// Turns super-seeding on or off for one torrent.
pub async fn set_super_seeding(client: &AuthClient, id: u64, on: bool) -> Result<(), String> {
    let mut client = client.clone();
    client
        .set_super_seeding(SetSuperSeedingRequest { id, on })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?;
    Ok(())
}

/// Fetches the connected peers of one torrent.
pub async fn peers(client: &AuthClient, id: u64) -> Result<Vec<TorrentPeer>, String> {
    let mut client = client.clone();
    let response = client
        .get_torrent_peers(GetTorrentPeersRequest { id })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(response.peers)
}

/// Fetches the trackers of one torrent.
pub async fn trackers(client: &AuthClient, id: u64) -> Result<Vec<TorrentTracker>, String> {
    let mut client = client.clone();
    let response = client
        .get_torrent_trackers(GetTorrentTrackersRequest { id })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(response.trackers)
}

/// Adds one announce URL to a torrent.
pub async fn add_tracker(client: &AuthClient, id: u64, url: &str) -> Result<(), String> {
    let mut client = client.clone();
    client
        .add_tracker(AddTrackerRequest {
            id,
            url: url.to_owned(),
        })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?;
    Ok(())
}

/// Removes one announce URL from a torrent.
pub async fn remove_tracker(client: &AuthClient, id: u64, url: &str) -> Result<(), String> {
    let mut client = client.clone();
    client
        .remove_tracker(RemoveTrackerRequest {
            id,
            url: url.to_owned(),
        })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?;
    Ok(())
}

/// Session totals for the stats view.
#[derive(Debug, Clone, Default)]
pub struct StatsSnapshot {
    pub downloaded_bytes: u64,
    pub uploaded_bytes: u64,
    pub ratio: f32,
    pub torrent_count: u32,
    pub peers: u64,
    pub uptime_secs: i64,
    pub download_rate: u64,
    pub upload_rate: u64,
}

/// The daemon's durable event trace for one torrent, newest first.
pub async fn events(
    client: &AuthClient,
    torrent_id: u64,
    limit: u32,
) -> Result<Vec<EventEntry>, String> {
    let mut client = client.clone();
    let response = client
        .list_events(ListEventsRequest {
            limit,
            kind: String::new(),
            torrent_id,
        })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(response.events)
}

/// Fetches the session totals.
pub async fn stats(client: &AuthClient) -> Result<StatsSnapshot, String> {
    let mut client = client.clone();
    let response = client
        .get_stats(GetStatsRequest {})
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(StatsSnapshot {
        downloaded_bytes: response.downloaded_bytes,
        uploaded_bytes: response.uploaded_bytes,
        ratio: response.ratio,
        torrent_count: response.torrent_count,
        peers: response.peers,
        uptime_secs: response.uptime_secs,
        download_rate: response.download_rate,
        upload_rate: response.upload_rate,
    })
}

/// Reloads the daemon's IP blocklist and returns the installed range count.
pub async fn refresh_blocklist(client: &AuthClient) -> Result<u32, String> {
    let mut client = client.clone();
    let response = client
        .refresh_blocklist(RefreshBlocklistRequest {})
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(response.ranges)
}

/// Fetches the web seeds of one torrent.
pub async fn web_seeds(client: &AuthClient, id: u64) -> Result<Vec<String>, String> {
    let mut client = client.clone();
    let response = client
        .get_web_seeds(GetWebSeedsRequest { id })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(response.urls)
}

/// Replaces the web seed list and returns what the engine kept.
pub async fn set_web_seeds(
    client: &AuthClient,
    id: u64,
    urls: Vec<String>,
) -> Result<Vec<String>, String> {
    let mut client = client.clone();
    let response = client
        .set_web_seeds(SetWebSeedsRequest { id, urls })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(response.urls)
}

/// Replaces the per-file priorities and returns the refreshed file list.
pub async fn set_file_priorities(
    client: &AuthClient,
    id: u64,
    priorities: Vec<i32>,
) -> Result<Vec<TorrentFile>, String> {
    let mut client = client.clone();
    let response = client
        .set_file_priorities(SetFilePrioritiesRequest { id, priorities })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(response.files)
}

/// Per-feed state of the RSS watcher.
pub async fn rss_status(client: &AuthClient) -> Result<Vec<ferrent_protocol::v1::RssFeed>, String> {
    let mut client = client.clone();
    let response = client
        .get_rss_status(GetRssStatusRequest {})
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(response.feeds)
}

/// Reads one client's torrent list without changing anything.
pub async fn import_preview(
    client: &AuthClient,
    source: &str,
    state_dir: &str,
    config_dir: &str,
) -> Result<(Vec<ImportTorrentEntry>, Vec<String>, Vec<String>, u32), String> {
    let mut client = client.clone();
    let response = client
        .import_preview(ImportPreviewRequest {
            source: source.to_owned(),
            state_dir: state_dir.to_owned(),
            config_dir: config_dir.to_owned(),
            options: std::collections::HashMap::new(),
        })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok((
        response.torrents,
        response.labels,
        response.warnings,
        response.present,
    ))
}

/// Adds the selected torrents from a client, paused. An empty selection
/// means every candidate; `labels_only` creates the declared labels and adds
/// no torrent.
pub async fn import_state(
    client: &AuthClient,
    source: &str,
    state_dir: &str,
    config_dir: &str,
    paused: bool,
    info_hashes: &[String],
    labels_only: bool,
) -> Result<ImportStateResponse, String> {
    let mut client = client.clone();
    let response = client
        .import_state(ImportStateRequest {
            source: source.to_owned(),
            state_dir: state_dir.to_owned(),
            config_dir: config_dir.to_owned(),
            paused,
            info_hashes: info_hashes.to_vec(),
            options: std::collections::HashMap::new(),
            labels_only,
        })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(response)
}

/// What the daemon would add from one feed with the given rules.
pub async fn rss_preview(
    client: &AuthClient,
    request: PreviewRssFeedRequest,
) -> Result<(u32, Vec<RssPreviewItem>), String> {
    let mut client = client.clone();
    let response = client
        .preview_rss_feed(request)
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok((response.total, response.items))
}

/// Builds a .torrent for a path on the daemon host.
pub async fn create_torrent(
    client: &AuthClient,
    path: String,
) -> Result<(Vec<u8>, String), String> {
    let mut client = client.clone();
    let response = client
        .create_torrent(CreateTorrentRequest {
            path,
            piece_length: 0,
            trackers: Vec::new(),
        })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok((response.metainfo, response.infohash))
}

/// The daemon configuration document and its revision.
#[derive(Debug, Clone, Default)]
pub struct ConfigSnapshot {
    pub toml: String,
    pub revision: u64,
    pub env_locked: Vec<String>,
}

/// Fetches the configuration document.
pub async fn config(client: &AuthClient) -> Result<ConfigSnapshot, String> {
    let mut client = client.clone();
    let response = client
        .get_config(GetConfigRequest {})
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(ConfigSnapshot {
        toml: response.toml,
        revision: response.revision,
        env_locked: response.env_locked,
    })
}

/// Replaces the configuration document; a stale revision is rejected.
pub async fn set_config(client: &AuthClient, toml: &str, revision: u64) -> Result<u64, String> {
    let mut client = client.clone();
    let response = client
        .set_config(SetConfigRequest {
            toml: toml.to_owned(),
            revision,
        })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(response.revision)
}

/// Lists the label definitions with their assignment counts.
pub async fn labels(client: &AuthClient) -> Result<Vec<LabelEntry>, String> {
    let mut client = client.clone();
    let response = client
        .list_labels(ListLabelsRequest {})
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(response.labels)
}

/// One recorded action, as the Users tab shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditRow {
    pub at_unix: i64,
    pub actor: String,
    pub action: String,
    pub target: String,
}

/// The most recent mutating actions.
pub async fn audit(client: &AuthClient, limit: u32) -> Result<Vec<AuditRow>, String> {
    let mut client = client.clone();
    let response = client
        .list_audit(ListAuditRequest { limit })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(response
        .entries
        .into_iter()
        .map(|entry| AuditRow {
            at_unix: entry.at_unix,
            actor: entry.actor,
            action: entry.action,
            target: entry.target,
        })
        .collect())
}

/// The configured users and their roles.
pub async fn users(client: &AuthClient) -> Result<Vec<crate::settings::UserRow>, String> {
    let mut client = client.clone();
    let response = client
        .list_users(ListUsersRequest {})
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(response.users.into_iter().map(Into::into).collect())
}

/// Creates a user; the returned token is the only time it is visible.
pub async fn create_user(
    client: &AuthClient,
    name: &str,
    role: &str,
    password: &str,
) -> Result<String, String> {
    let mut client = client.clone();
    let response = client
        .create_user(CreateUserRequest {
            name: name.to_owned(),
            role: role.to_owned(),
            password: password.to_owned(),
        })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(response.token)
}

/// Sets a user's web-login password.
pub async fn set_user_password(
    client: &AuthClient,
    name: &str,
    password: &str,
) -> Result<(), String> {
    let mut client = client.clone();
    client
        .set_user_password(SetUserPasswordRequest {
            name: name.to_owned(),
            password: password.to_owned(),
        })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?;
    Ok(())
}

/// Changes a user's role.
pub async fn set_user_role(client: &AuthClient, name: &str, role: &str) -> Result<(), String> {
    let mut client = client.clone();
    client
        .set_user_role(SetUserRoleRequest {
            name: name.to_owned(),
            role: role.to_owned(),
        })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?;
    Ok(())
}

/// Issues a new token for a user; the previous one stops working.
pub async fn rotate_user_token(client: &AuthClient, name: &str) -> Result<String, String> {
    let mut client = client.clone();
    let response = client
        .rotate_user_token(RotateUserTokenRequest {
            name: name.to_owned(),
        })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(response.token)
}

/// Deletes a user.
pub async fn delete_user(client: &AuthClient, name: &str) -> Result<(), String> {
    let mut client = client.clone();
    client
        .delete_user(DeleteUserRequest {
            name: name.to_owned(),
        })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?;
    Ok(())
}

/// Creates or updates one label definition.
pub async fn save_label(
    client: &AuthClient,
    label: Label,
    create: bool,
    old_name: &str,
) -> Result<Label, String> {
    let mut client = client.clone();
    let response = if create {
        client
            .create_label(CreateLabelRequest { label: Some(label) })
            .await
    } else {
        client
            .update_label(UpdateLabelRequest {
                label: Some(label),
                old_name: old_name.to_owned(),
            })
            .await
    };
    Ok(response
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner()
        .label
        .unwrap_or_default())
}

/// Deletes a label and its assignments; returns the cleared assignment count.
pub async fn delete_label(client: &AuthClient, name: &str) -> Result<u32, String> {
    let mut client = client.clone();
    let response = client
        .delete_label(DeleteLabelRequest {
            name: name.to_owned(),
        })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(response.cleared_assignments)
}

/// Assigns a label to one torrent; an empty name clears it.
pub async fn assign_label(client: &AuthClient, id: u64, label: &str) -> Result<String, String> {
    let mut client = client.clone();
    let response = client
        .set_torrent_label(SetTorrentLabelRequest {
            id,
            label: label.to_owned(),
        })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(response.label)
}

/// Fetches the AutoAdd watch directories with their runtime counters.
pub async fn auto_add_status(
    client: &AuthClient,
) -> Result<Vec<crate::settings::AutoAddStatusRow>, String> {
    let mut client = client.clone();
    let response = client
        .get_auto_add_status(GetAutoAddStatusRequest {})
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(response
        .dirs
        .into_iter()
        .map(|dir| crate::settings::AutoAddStatusRow {
            path: dir.path,
            enabled: dir.enabled,
            label: dir.label,
            move_to: dir.move_to,
            pending: dir.pending,
            added: dir.added,
            duplicates: dir.duplicates,
            invalid: dir.invalid,
            deferred: dir.deferred,
            last_error: dir.last_error,
            last_scan_unix: dir.last_scan_unix,
        })
        .collect())
}

/// Totals of one manual AutoAdd scan.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanTotals {
    pub added: u32,
    pub duplicates: u32,
    pub failed: u32,
    pub invalid: u32,
    pub deferred: u32,
}

/// Scans one watch directory, or all of them when `path` is empty.
pub async fn scan_auto_add(client: &AuthClient, path: &str) -> Result<ScanTotals, String> {
    let mut client = client.clone();
    let response = client
        .scan_auto_add(ScanAutoAddRequest {
            path: path.to_owned(),
        })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(ScanTotals {
        added: response.added,
        duplicates: response.duplicates,
        failed: response.failed,
        invalid: response.invalid,
        deferred: response.deferred,
    })
}

/// The hook journal depth and the recent runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookStatus {
    pub pending: u32,
    pub runs: Vec<crate::settings::HookRunRow>,
}

/// Fetches the hook status and the most recent runs.
pub async fn hook_status(client: &AuthClient, limit: u32) -> Result<HookStatus, String> {
    let mut client = client.clone();
    let response = client
        .get_hook_status(GetHookStatusRequest { limit })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(HookStatus {
        pending: response.pending,
        runs: response
            .runs
            .into_iter()
            .map(|run| crate::settings::HookRunRow {
                event: run.event,
                torrent_name: run.torrent_name,
                command: run.command,
                succeeded: run.succeeded,
                exit_code: run.exit_code,
                timed_out: run.timed_out,
                duration_ms: run.duration_ms,
                stdout: run.stdout,
                stderr: run.stderr,
                at_unix: run.at_unix,
            })
            .collect(),
    })
}

/// Notification outbox counters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NotifyStatus {
    pub pending: u32,
    pub dead: u32,
    pub channels: u32,
    pub last_error: String,
}

/// Fetches the notification outbox counters.
pub async fn notification_status(client: &AuthClient) -> Result<NotifyStatus, String> {
    let mut client = client.clone();
    let response = client
        .get_notification_status(GetNotificationStatusRequest {})
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(NotifyStatus {
        pending: response.pending,
        dead: response.dead,
        channels: response.channels,
        last_error: response.last_error,
    })
}

/// Drops the dead letters; the status line stops naming the old failure.
pub async fn clear_dead_deliveries(client: &AuthClient) -> Result<u32, String> {
    let mut client = client.clone();
    client
        .clear_dead_deliveries(ClearDeadDeliveriesRequest {})
        .await
        .map(|response| response.into_inner().cleared)
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))
}

/// The storage payload: the filesystems with their zones, plus the daemon's
/// download directory (where an add lands without an explicit path or a zone).
#[derive(Clone, Debug, Default)]
pub struct StorageReply {
    pub disks: Vec<DiskRow>,
    pub download_dir: String,
}

/// The storage payload, flattened for the settings table.
pub async fn storage(client: &AuthClient) -> Result<StorageReply, String> {
    let mut client = client.clone();
    let response = client
        .get_disks(GetDisksRequest {})
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(StorageReply {
        download_dir: response.download_dir,
        disks: response
            .disks
            .into_iter()
            .map(|disk| DiskRow {
                mount: disk.mount,
                fs: disk.fs,
                free: disk.free_bytes,
                total: disk.total_bytes,
                torrents: disk.torrents,
                low: disk.low,
                zones: disk
                    .zones
                    .into_iter()
                    .map(|zone| ZoneView {
                        path: zone.path,
                        label: zone.label,
                        staging: zone.staging,
                        enabled: zone.enabled,
                    })
                    .collect(),
            })
            .collect(),
    })
}

/// Queues a test delivery to every enabled webhook.
pub async fn send_test_notification(client: &AuthClient) -> Result<u32, String> {
    let mut client = client.clone();
    let response = client
        .send_test_notification(SendTestNotificationRequest {})
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(response.queued)
}

/// The piece grid the details panel draws.
pub const PIECE_GRID_COLUMNS: u32 = 100;
pub const PIECE_GRID_ROWS: u32 = 24;

/// A piece map, aggregated to a fixed grid on arrival.
///
/// A million-piece torrent would be a million rectangle checks in every
/// frame; one pass at load time turns it into 2400 cells, so the canvas
/// costs the same for 10 pieces and for 10 million.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pieces {
    pub num_pieces: u32,
    pub piece_size: u32,
    /// Pieces on disk.
    pub have: u32,
    /// Row-major `PIECE_GRID_COLUMNS × PIECE_GRID_ROWS`, each cell 0..=4
    /// (quarters of the range present).
    pub grid: Vec<u8>,
}

impl Pieces {
    #[must_use]
    pub fn from_parts(num_pieces: u32, piece_size: u32, bits: &[u8]) -> Self {
        let cells = PIECE_GRID_COLUMNS * PIECE_GRID_ROWS;
        let per_cell = num_pieces.div_ceil(cells).max(1);
        let mut grid = vec![0u8; cells as usize];
        for cell in 0..cells {
            let start = cell * per_cell;
            if start >= num_pieces {
                break;
            }
            let end = (start + per_cell).min(num_pieces);
            let present = (start..end).filter(|piece| piece_bit(bits, *piece)).count() as u32;
            grid[cell as usize] = (present * 4 / (end - start).max(1)) as u8;
        }
        Self {
            num_pieces,
            piece_size,
            have: pieces_have(bits, num_pieces),
            grid,
        }
    }

    /// How many cells hold anything at all, for the "still empty" hint.
    #[must_use]
    pub fn filled_cells(&self) -> usize {
        self.grid.iter().filter(|cell| **cell > 0).count()
    }
}

fn piece_bit(bits: &[u8], piece: u32) -> bool {
    bits.get((piece / 8) as usize)
        .is_some_and(|byte| byte & (1u8 << (piece % 8)) != 0)
}

fn pieces_have(bits: &[u8], num_pieces: u32) -> u32 {
    let full = (num_pieces / 8) as usize;
    let mut have: u32 = bits.iter().take(full).map(|byte| byte.count_ones()).sum();
    let rest = num_pieces % 8;
    if rest > 0
        && let Some(byte) = bits.get(full)
    {
        have += (byte & ((1u8 << rest) - 1)).count_ones();
    }
    have
}

/// Fetches the piece map of one torrent.
pub async fn piece_map(client: &AuthClient, id: u64) -> Result<Pieces, String> {
    let mut client = client.clone();
    let response = client
        .get_piece_map(GetPieceMapRequest { id })
        .await
        .map_err(|error| format!("{:?}: {}", error.code(), error.message()))?
        .into_inner();
    Ok(Pieces::from_parts(
        response.num_pieces,
        response.piece_size,
        &response.bits,
    ))
}

#[cfg(test)]
mod piece_grid_tests {
    use super::*;

    #[test]
    fn the_grid_aggregates_the_piece_bits() {
        // 10 pieces, 0..=4 present: half the torrent.
        let mut bits = vec![0u8; 2];
        bits[0] = 0b0001_1111;
        let pieces = Pieces::from_parts(10, 16 * 1024, &bits);
        assert_eq!(pieces.num_pieces, 10);
        assert_eq!(pieces.have, 5);
        // 2400 cells for 10 pieces: one piece per cell, the first five full.
        assert_eq!(pieces.grid[..5], [4, 4, 4, 4, 4]);
        assert_eq!(pieces.grid[5], 0, "the sixth piece is missing");
        assert_eq!(pieces.filled_cells(), 5);
    }

    #[test]
    fn padding_bits_do_not_count_as_pieces() {
        // 3 pieces, all present; the rest of the byte is padding.
        let pieces = Pieces::from_parts(3, 1024, &[0xff]);
        assert_eq!(pieces.have, 3, "only the declared pieces count");
    }

    #[test]
    fn an_empty_map_is_all_zero() {
        let pieces = Pieces::from_parts(4096, 256 * 1024, &vec![0u8; 512]);
        assert_eq!(pieces.have, 0);
        assert_eq!(pieces.filled_cells(), 0);
        assert_eq!(
            pieces.grid.len(),
            (PIECE_GRID_COLUMNS * PIECE_GRID_ROWS) as usize
        );
    }
}
