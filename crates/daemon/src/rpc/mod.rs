//! gRPC server: TLS transport, bearer-token auth, and the `Ferrent` service.

pub mod tls;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Seek as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_stream::wrappers::ReceiverStream;

use ferrent_engine::{
    AddTorrent, EngineError, EngineEvent, EngineSettings, TorrentEngine, TorrentId, TorrentLimits,
    TorrentSource, TorrentState as EngineState, TorrentStatus,
};
use ferrent_protocol::v1::ferrent_server::{Ferrent, FerrentServer};
use ferrent_protocol::v1::watch_response::Event as WatchEvent;
use ferrent_protocol::v1::{
    AddTorrentRequest, AddTorrentResponse, AddTrackerRequest, AddTrackerResponse, AuditEntry,
    AuthenticateRequest, AuthenticateResponse, AutoAddDirStatus, ClearDeadDeliveriesRequest,
    ClearDeadDeliveriesResponse, ConfigChanged, CreateLabelRequest, CreateTorrentRequest,
    CreateTorrentResponse, CreateUserRequest, CreateUserResponse, DeleteLabelRequest,
    DeleteLabelResponse, DeleteUserRequest, DeleteUserResponse, Disk as ProtoDisk,
    DiskZone as ProtoDiskZone, EventEntry, ForceAnnounceRequest, ForceAnnounceResponse,
    GetAutoAddStatusRequest, GetAutoAddStatusResponse, GetConfigRequest, GetConfigResponse,
    GetDisksRequest, GetDisksResponse, GetHookStatusRequest, GetHookStatusResponse,
    GetNotificationStatusRequest, GetNotificationStatusResponse, GetPieceMapRequest,
    GetPieceMapResponse, GetRssStatusRequest, GetRssStatusResponse, GetStatsRequest,
    GetStatsResponse, GetStatusRequest, GetStatusResponse, GetTorrentFilesRequest,
    GetTorrentFilesResponse, GetTorrentMetainfoRequest, GetTorrentMetainfoResponse,
    GetTorrentPeersRequest, GetTorrentPeersResponse, GetTorrentRequest, GetTorrentResponse,
    GetTorrentTrackersRequest, GetTorrentTrackersResponse, GetWebSeedsRequest, GetWebSeedsResponse,
    HookRun as ProtoHookRun, ImportOutcome, ImportPreviewRequest, ImportPreviewResponse,
    ImportStateRequest, ImportStateResponse, ImportTorrentEntry, Label as ProtoLabel, LabelEntry,
    LabelResponse, ListAuditRequest, ListAuditResponse, ListEventsRequest, ListEventsResponse,
    ListLabelsRequest, ListLabelsResponse, ListTorrentsRequest, ListTorrentsResponse,
    ListUsersRequest, ListUsersResponse, MoveTorrentRequest, MoveTorrentResponse,
    PauseTorrentRequest, PauseTorrentResponse, PreviewRssFeedRequest, PreviewRssFeedResponse,
    Progress, QueueDirection as ProtoQueueDirection, RecheckTorrentRequest, RecheckTorrentResponse,
    RefreshBlocklistRequest, RefreshBlocklistResponse, RelocateTorrentRequest,
    RelocateTorrentResponse, RemoveTorrentRequest, RemoveTorrentResponse, RemoveTrackerRequest,
    RemoveTrackerResponse, Removed, RenameTorrentFileRequest, RenameTorrentFileResponse,
    RenameTorrentRequest, RenameTorrentResponse, ResumeTorrentRequest, ResumeTorrentResponse,
    RevokeSessionRequest, RevokeSessionResponse, RotateUserTokenRequest, RotateUserTokenResponse,
    RssPreviewItem, ScanAutoAddRequest, ScanAutoAddResponse, SearchHit as ProtoSearchHit,
    SearchTorrentsRequest, SearchTorrentsResponse, SendTestNotificationRequest,
    SendTestNotificationResponse, SetConfigRequest, SetConfigResponse, SetFilePrioritiesRequest,
    SetFilePrioritiesResponse, SetPieceBoostRequest, SetPieceBoostResponse, SetSequentialRequest,
    SetSequentialResponse, SetSuperSeedingRequest, SetSuperSeedingResponse, SetTorrentLabelRequest,
    SetTorrentLabelResponse, SetTorrentLimitsRequest, SetTorrentLimitsResponse,
    SetUserPasswordRequest, SetUserPasswordResponse, SetUserRoleRequest, SetUserRoleResponse,
    SetWebSeedsRequest, SetWebSeedsResponse, SortField, StateChanged, StreamFileChunk,
    StreamFileRequest, TestListenPortRequest, TestListenPortResponse, Torrent, TorrentFile,
    TorrentFinished, TorrentPeer, TorrentState, TorrentTracker, UpdateLabelRequest, UserInfo,
    WatchRequest, WatchResponse,
};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio_stream::Stream;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::{BroadcastStream, TcpListenerStream};
use tonic::transport::{Identity, Server, ServerTlsConfig};
use tonic::{Request, Response, Status};

use crate::auth::{Actor, Auth, Role};
use crate::config::{ConfigError, ConfigStore};
use crate::control::{PauseReason, TorrentControl};
use crate::labels::{self, Label as DomainLabel, LabelState};
use crate::persist::{self, PersistedTorrent};
use crate::state::{StateMirror, TorrentQuery, TorrentSort, run_mirror, state_code};
use crate::store::StateStore;

pub use tls::{TlsMaterial, bind_subjects};

/// Snapshot of the mirror used by `GetStatus`.
#[derive(Debug, Default)]
pub struct AggregateStatus {
    pub torrent_count: u32,
    pub download_rate: u64,
    pub upload_rate: u64,
    pub free_space: u64,
    pub downloading: u32,
    pub seeding: u32,
    pub queued: u32,
    pub paused: u32,
    pub error: u32,
    pub checking: u32,
    pub moving: u32,
    pub active: u32,
}

/// Shared daemon state used by the RPC service.
/// Bytes per streamed chunk; keeps a 4 GiB file off the heap.
const STREAM_CHUNK: u64 = 256 * 1024;

pub struct AppState {
    pub engine: Arc<Mutex<Box<dyn TorrentEngine>>>,
    pub(crate) mirror: Arc<StateMirror>,
    pub(crate) watch: broadcast::Sender<EngineEvent>,
    pub config: ConfigStore,
    pub(crate) config_watch: broadcast::Sender<u64>,
    pub control: Arc<Mutex<TorrentControl>>,
    pub labels: Arc<Mutex<LabelState>>,
    pub store: Arc<Mutex<Box<dyn StateStore>>>,
    pub(crate) auth: Auth,
    pub(crate) data_dir: PathBuf,
    /// AutoAdd scanner counters, shared with `GetAutoAddStatus`.
    pub(crate) autoadd: Mutex<crate::autoadd::AutoAddStatus>,
    /// Scheduler runtime state, shared with `GetStatus`.
    pub(crate) scheduler: Mutex<crate::scheduler::SchedulerState>,
    /// Completion moves waiting for space or a target folder.
    pub(crate) moves: Mutex<BTreeMap<TorrentId, crate::diskguard::moves::PendingMove>>,
    /// Last disk guard payload, kept across a failed scan.
    pub(crate) disks: Mutex<Option<crate::diskguard::StorageReport>>,
    /// Disk guard threshold state per filesystem.
    pub(crate) disk_levels: Mutex<BTreeMap<PathBuf, crate::diskguard::guard::Level>>,
    /// Ratio/seed-time loop state.
    pub(crate) ratio: Mutex<crate::automation::ratio::RatioState>,
    /// Last ratio evaluation, for the status RPC and the dry run.
    pub ratio_status: Mutex<crate::automation::ratio::RatioStatus>,
    /// Installed IP blocklist summary, shared with `GetStatus`.
    pub(crate) blocklist: Mutex<BlocklistStatus>,
    /// Magnet adds whose info dict has not reached the store yet.
    pub(crate) magnet_pending: Mutex<BTreeSet<TorrentId>>,
    /// Unix seconds of the daemon start; session totals restart with it.
    pub(crate) started_unix: i64,
}

/// What the last blocklist load produced, for the status RPC.
#[derive(Debug, Clone, Default)]
pub struct BlocklistStatus {
    pub ranges: u32,
    pub refreshed_unix: i64,
    pub error: Option<String>,
}

impl AppState {
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        engine: Box<dyn TorrentEngine>,
        mirror: Arc<StateMirror>,
        watch: broadcast::Sender<EngineEvent>,
        store: Box<dyn StateStore>,
        config: ConfigStore,
        control: TorrentControl,
        labels: LabelState,
        token: impl Into<String>,
        data_dir: PathBuf,
    ) -> Self {
        let (config_watch, _) = broadcast::channel(16);
        Self {
            engine: Arc::new(Mutex::new(engine)),
            mirror,
            watch,
            config,
            config_watch,
            control: Arc::new(Mutex::new(control)),
            labels: Arc::new(Mutex::new(labels)),
            store: Arc::new(Mutex::new(store)),
            auth: Auth::new(token),
            data_dir,
            autoadd: Mutex::new(crate::autoadd::AutoAddStatus::default()),
            scheduler: Mutex::new(crate::scheduler::SchedulerState::default()),
            moves: Mutex::new(BTreeMap::new()),
            disks: Mutex::new(None),
            disk_levels: Mutex::new(BTreeMap::new()),
            ratio: Mutex::new(crate::automation::ratio::RatioState::default()),
            ratio_status: Mutex::new(crate::automation::ratio::RatioStatus::default()),
            blocklist: Mutex::new(BlocklistStatus::default()),
            magnet_pending: Mutex::new(BTreeSet::new()),
            started_unix: chrono::Utc::now().timestamp(),
        }
    }

    /// Installs the configured users; the token file's token stays the admin.
    pub fn set_users(&self, users: Vec<crate::auth::User>) {
        self.auth.replace_users(users);
    }

    /// Applies the renamed display names loaded from the store, before the
    /// mirror is seeded from the engine.
    pub fn apply_display_names(&self, names: BTreeMap<TorrentId, String>) {
        for (id, name) in names {
            self.mirror.set_name(id, &name);
        }
    }

    /// Remembers a magnet add until its metainfo reaches the store.
    pub fn track_magnet(&self, id: TorrentId) {
        self.magnet_pending
            .lock()
            .expect("magnet set poisoned")
            .insert(id);
    }

    /// Drops a magnet from the pending set once its metainfo is stored or the
    /// torrent is gone.
    pub fn magnet_settled(&self, id: TorrentId) {
        self.magnet_pending
            .lock()
            .expect("magnet set poisoned")
            .remove(&id);
    }

    /// Appends one audit entry; a store failure only logs.
    fn audit(&self, actor: &Actor, action: &str, target: impl Into<String>) {
        let entry = crate::audit::Entry {
            at_unix: chrono::Utc::now().timestamp(),
            actor: actor.name.clone(),
            role: actor.role.as_str().to_owned(),
            action: action.to_owned(),
            target: target.into(),
        };
        let mut store = self.store.lock().expect("store mutex poisoned");
        if let Err(error) = crate::audit::record(&mut **store, &entry) {
            eprintln!("audit: {error}");
        }
    }

    /// Applies a user change to the config document, persists it and refreshes
    /// the live directory. The whole document is validated before the write.
    fn change_user(
        &self,
        actor: &Actor,
        change: crate::users::Change<'_>,
    ) -> Result<Option<String>, Status> {
        let (action, target) = match change {
            crate::users::Change::Create { name, .. } => ("user add", name),
            crate::users::Change::Password { name, .. } => ("user password", name),
            crate::users::Change::Role { name, .. } => ("user role", name),
            crate::users::Change::Token { name } => ("user token", name),
            crate::users::Change::Delete { name } => ("user delete", name),
        };
        let (action, target) = (action.to_owned(), target.to_owned());
        let outcome =
            crate::users::apply(&self.config.toml(), change).map_err(Status::invalid_argument)?;
        let revision = self.config.revision();
        let revision = self
            .config
            .apply_toml(&outcome.text, revision)
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        self.set_users(self.config.file().auth.users());
        let _ = self.config_watch.send(revision);
        self.audit(actor, &action, target);
        Ok(outcome.token)
    }

    /// Applies one pause reason to many torrents.
    ///
    /// The scheduler and the disk guard use this; the engine only sees the
    /// torrents whose effective state changed.
    pub async fn set_pause_reason(
        &self,
        ids: &[TorrentId],
        reason: PauseReason,
        active: bool,
    ) -> Result<usize, Status> {
        let changed = {
            let mut control = self.control.lock().expect("pause control mutex poisoned");
            control.set_many(ids, reason, active)
        };
        // A resume must also repair a divergence where the engine is paused but
        // the pause authority is already clear (for example after the startup
        // sweep or an engine-side queue pause). Only the effectively paused
        // torrents are left alone, so another reason still wins.
        let targets = if active {
            changed.clone()
        } else {
            let control = self.control.lock().expect("pause control mutex poisoned");
            ids.iter()
                .copied()
                .filter(|id| !control.is_paused(*id))
                .collect::<Vec<_>>()
        };
        if targets.is_empty() {
            return Ok(0);
        }
        let engine = Arc::clone(&self.engine);
        let mirror_ids = targets.clone();
        let count = tokio::task::spawn_blocking(move || {
            let mut engine = engine.lock().expect("engine mutex poisoned");
            if active {
                engine.pause_many(&targets)
            } else {
                engine.resume_many(&targets)
            }
        })
        .await
        .map_err(|error| Status::internal(error.to_string()))?;
        self.refresh_mirror(mirror_ids).await?;
        Ok(count)
    }

    /// Copies the engine's current status for `ids` into the mirror. Pause,
    /// resume and the flag setters change the engine only; without this the
    /// table keeps the pre-change state.
    pub async fn refresh_mirror(&self, ids: Vec<TorrentId>) -> Result<(), Status> {
        let engine = Arc::clone(&self.engine);
        let statuses = tokio::task::spawn_blocking(move || {
            let engine = engine.lock().expect("engine mutex poisoned");
            ids.into_iter()
                .filter_map(|id| engine.status(id).ok())
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|error| Status::internal(error.to_string()))?;
        for status in statuses {
            // libtorrent does not always announce a flag-driven pause, so the
            // refresh is the only place that sees the transition.
            let previous = self.mirror.get(status.id).map(|torrent| torrent.state);
            self.mirror.apply(EngineEvent::Added(status.clone()));
            if let Some(previous) = previous {
                if previous != status.state {
                    self.log_event(
                        crate::eventlog::Entry::at("state", status.id, status.name.clone())
                            .with_transition(&previous.to_string(), &status.state.to_string()),
                        false,
                    );
                }
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn aggregate_status(&self) -> AggregateStatus {
        let torrents = self.mirror.query(&TorrentQuery::default());
        let mut status = AggregateStatus {
            torrent_count: torrents.len() as u32,
            free_space: crate::diskguard::disk_stat_nearest(&self.data_dir)
                .map_or(0, |stat| stat.free),
            ..AggregateStatus::default()
        };
        for torrent in &torrents {
            status.download_rate = status.download_rate.saturating_add(torrent.download_rate);
            status.upload_rate = status.upload_rate.saturating_add(torrent.upload_rate);
            if torrent.download_rate > 0 || torrent.upload_rate > 0 {
                status.active = status.active.saturating_add(1);
            }
            match state_code(&torrent.state) {
                1 => status.queued += 1,
                2 => status.checking += 1,
                3 => status.downloading += 1,
                4 => status.seeding += 1,
                5 => status.paused += 1,
                6 => status.error += 1,
                7 => status.moving += 1,
                _ => {}
            }
        }
        status
    }

    #[must_use]
    pub fn engine_handle(&self) -> Arc<Mutex<Box<dyn TorrentEngine>>> {
        Arc::clone(&self.engine)
    }

    #[must_use]
    pub fn store_handle(&self) -> Arc<Mutex<Box<dyn StateStore>>> {
        Arc::clone(&self.store)
    }

    #[must_use]
    pub fn mirror_handle(&self) -> Arc<StateMirror> {
        Arc::clone(&self.mirror)
    }
}

/// `Ferrent` service implementation.
#[derive(Clone)]
pub struct FerrentService {
    state: Arc<AppState>,
}

impl FerrentService {
    #[must_use]
    pub fn new(state: Arc<AppState>) -> Self {
        Self { state }
    }

    async fn with_engine<T, F>(&self, operation: F) -> Result<T, Status>
    where
        T: Send + 'static,
        F: FnOnce(&mut dyn TorrentEngine) -> Result<T, EngineError> + Send + 'static,
    {
        let engine = Arc::clone(&self.state.engine);
        tokio::task::spawn_blocking(move || {
            let mut engine = engine.lock().expect("engine mutex poisoned");
            operation(&mut **engine)
        })
        .await
        .map_err(|error| Status::internal(error.to_string()))?
        .map_err(engine_status)
    }

    async fn persist<F>(&self, operation: F) -> Result<(), Status>
    where
        F: FnOnce(&mut dyn StateStore) -> Result<(), crate::store::StoreError> + Send + 'static,
    {
        let store = Arc::clone(&self.state.store);
        tokio::task::spawn_blocking(move || {
            let mut store = store.lock().expect("state store mutex poisoned");
            operation(&mut **store)
        })
        .await
        .map_err(|error| Status::internal(error.to_string()))?
        .map_err(|error| Status::internal(format!("state store: {error}")))
    }

    async fn apply_limits(&self, id: TorrentId) -> Result<(), Status> {
        let limits = {
            let labels = self.state.labels.lock().expect("label state poisoned");
            labels.limits(id)
        };
        self.with_engine(move |engine| engine.set_torrent_limits(id, limits))
            .await
    }

    async fn apply_limits_many(&self, ids: &[TorrentId]) -> Result<(), Status> {
        if ids.is_empty() {
            return Ok(());
        }
        let limits: Vec<(TorrentId, TorrentLimits)> = {
            let labels = self.state.labels.lock().expect("label state poisoned");
            ids.iter().map(|id| (*id, labels.limits(*id))).collect()
        };
        let engine = Arc::clone(&self.state.engine);
        tokio::task::spawn_blocking(move || {
            let mut engine = engine.lock().expect("engine mutex poisoned");
            for (id, limits) in limits {
                let _ = engine.set_torrent_limits(id, limits);
            }
        })
        .await
        .map_err(|error| Status::internal(error.to_string()))
    }

    async fn apply_label_limits(&self, name: &str) -> Result<(), Status> {
        let ids: Vec<TorrentId> = {
            let labels = self.state.labels.lock().expect("label state poisoned");
            labels
                .assignments()
                .into_iter()
                .filter(|(_, label)| label == name)
                .map(|(id, _)| id)
                .collect()
        };
        self.apply_limits_many(&ids).await
    }

    async fn match_and_assign(
        &self,
        id: TorrentId,
        name: &str,
        trackers: &[String],
    ) -> Result<Option<String>, Status> {
        let matched = {
            let labels = self.state.labels.lock().expect("label state poisoned");
            labels.match_label(name, trackers)
        };
        let Some(label) = matched else {
            return Ok(None);
        };
        {
            let mut labels = self.state.labels.lock().expect("label state poisoned");
            labels
                .assign(id, Some(label.clone()))
                .map_err(Status::invalid_argument)?;
        }
        let persisted = label.clone();
        self.persist(move |store| persist::save_torrent_label(store, id, Some(persisted.as_str())))
            .await?;
        self.apply_limits(id).await?;
        Ok(Some(label))
    }

    /// Assigns an explicit label (already normalised) and its limits.
    async fn assign_label(&self, id: TorrentId, label: &str) -> Result<(), Status> {
        {
            let mut labels = self.state.labels.lock().expect("label state poisoned");
            labels
                .assign(id, Some(label.to_owned()))
                .map_err(Status::invalid_argument)?;
        }
        let persisted = label.to_owned();
        self.persist(move |store| persist::save_torrent_label(store, id, Some(persisted.as_str())))
            .await?;
        self.apply_limits(id).await
    }

    async fn apply_auto_labels(&self) -> Result<usize, Status> {
        let (has_matchers, assigned) = {
            let labels = self.state.labels.lock().expect("label state poisoned");
            (labels.has_matchers(), labels.assignments())
        };
        if !has_matchers {
            return Ok(0);
        }

        let candidates: Vec<(TorrentId, String)> = self
            .state
            .mirror
            .query(&TorrentQuery::default())
            .into_iter()
            .filter(|status| !assigned.contains_key(&status.id))
            .map(|status| (status.id, status.name))
            .collect();
        if candidates.is_empty() {
            return Ok(0);
        }

        let ids: Vec<TorrentId> = candidates.iter().map(|(id, _)| *id).collect();
        let engine = Arc::clone(&self.state.engine);
        let trackers: Vec<(TorrentId, Vec<String>)> = tokio::task::spawn_blocking(move || {
            let mut engine = engine.lock().expect("engine mutex poisoned");
            ids.into_iter()
                .map(|id| {
                    let urls = engine
                        .trackers(id)
                        .map(|items| items.into_iter().map(|tracker| tracker.url).collect())
                        .unwrap_or_default();
                    (id, urls)
                })
                .collect()
        })
        .await
        .map_err(|error| Status::internal(error.to_string()))?;
        let tracker_map: BTreeMap<TorrentId, Vec<String>> = trackers.into_iter().collect();

        let mut matched = Vec::new();
        {
            let mut labels = self.state.labels.lock().expect("label state poisoned");
            for (id, name) in candidates {
                let urls = tracker_map.get(&id).cloned().unwrap_or_default();
                if let Some(label) = labels.match_label(&name, &urls) {
                    labels
                        .assign(id, Some(label.clone()))
                        .expect("matched label exists");
                    matched.push((id, label));
                }
            }
        }
        for (id, label) in &matched {
            let persisted = label.clone();
            let id = *id;
            self.persist(move |store| {
                persist::save_torrent_label(store, id, Some(persisted.as_str()))
            })
            .await?;
        }
        let ids: Vec<TorrentId> = matched.iter().map(|(id, _)| *id).collect();
        self.apply_limits_many(&ids).await?;
        Ok(matched.len())
    }

    /// Pauses a torrent the import just added and records the user intent.
    async fn pause_imported(&self, id: TorrentId) -> Result<(), Status> {
        let paused = {
            let mut control = self
                .state
                .control
                .lock()
                .expect("pause control mutex poisoned");
            control.set_user(id, true);
            control.is_paused(id)
        };
        if paused {
            if let Err(error) = self
                .with_engine(move |engine| pause_settled(engine, id))
                .await
            {
                self.state
                    .control
                    .lock()
                    .expect("pause control mutex poisoned")
                    .set_user(id, false);
                return Err(error);
            }
        }
        self.persist(move |store| persist::save_paused(store, id, true))
            .await?;
        self.refresh_mirror(vec![id]).await?;
        Ok(())
    }

    async fn refresh_mirror(&self, ids: Vec<TorrentId>) -> Result<(), Status> {
        self.state.refresh_mirror(ids).await
    }
}

#[tonic::async_trait]
impl Ferrent for FerrentService {
    async fn add_torrent(
        &self,
        request: Request<AddTorrentRequest>,
    ) -> Result<Response<AddTorrentResponse>, Status> {
        let actor = self.state.auth.check_write(request.metadata())?;
        let mut request = request.into_inner();
        // An indexer hit names a .torrent URL; the daemon downloads it here so
        // the client keeps using the one add route.
        if request.metainfo.is_empty()
            && request.magnet.trim().is_empty()
            && !request.torrent_url.trim().is_empty()
        {
            let url = request.torrent_url.trim().to_owned();
            let bytes = tokio::task::spawn_blocking(move || crate::search::fetch_torrent(&url))
                .await
                .map_err(|error| Status::internal(error.to_string()))?
                .map_err(Status::invalid_argument)?;
            request.metainfo = bytes;
            request.torrent_url.clear();
        }
        let label = crate::labels::Label::normalize_name(&request.label);
        if !label.is_empty()
            && self
                .state
                .labels
                .lock()
                .expect("label state poisoned")
                .get(&label)
                .is_none()
        {
            return Err(Status::invalid_argument(format!(
                "label {label:?} is not defined"
            )));
        }
        let label_move_path = if label.is_empty() {
            None
        } else {
            self.state
                .labels
                .lock()
                .expect("label state poisoned")
                .get(&label)
                .and_then(|label| label.move_completed_path.clone())
                .filter(|path| !path.as_os_str().is_empty())
        };
        let config = self
            .state
            .config
            .resolved()
            .map_err(|error| Status::internal(error.to_string()))?;
        let save_path = crate::diskguard::paths::download_path(
            &config,
            &request.save_path,
            &label,
            label_move_path.as_deref(),
        )
        .map_err(Status::failed_precondition)?;
        // A fresh staging folder is normal (the first torrent of a disk), so
        // an add creates it. A failure is not fatal here: the engine tries
        // too, and a truly unusable path shows up as a storage error.
        if let Err(error) = std::fs::create_dir_all(&save_path) {
            eprintln!("create save path {}: {error}", save_path.display());
        }
        // The client knows the size only for magnets; a metainfo add gets it
        // from the info dictionary, which the preallocate gate needs.
        let summary = (!request.metainfo.is_empty())
            .then(|| crate::autoadd::Summary::parse(&request.metainfo).ok())
            .flatten();
        let total_bytes = request
            .total_bytes
            .max(summary.as_ref().map_or(0, |summary| summary.total_bytes));
        let compare_name = summary
            .as_ref()
            .map_or(request.name.as_str(), |summary| summary.name.as_str());
        // The engine compares info hashes only. The same release often
        // circulates as two torrents (different trackers or piece sizes), so
        // the same payload would be seeded twice from one folder. A complete
        // torrent with the same name, size and save path already covers the
        // file; return it instead of adding a second copy.
        if total_bytes > 0
            && let Some(existing) = self.state.mirror.all().into_iter().find(|status| {
                status.progress >= 1.0
                    && status.total_bytes == total_bytes
                    && status.name == compare_name
                    && status.save_path == save_path
            })
        {
            return Ok(Response::new(AddTorrentResponse {
                id: existing.id,
                duplicate: true,
            }));
        }
        let low = match crate::diskguard::paths::space_gate(&config, &save_path, total_bytes) {
            crate::diskguard::paths::SpaceGate::Ok => None,
            crate::diskguard::paths::SpaceGate::Low(message) => Some(message),
            crate::diskguard::paths::SpaceGate::Reject(message) => {
                return Err(Status::failed_precondition(message));
            }
        };
        let source = if request.metainfo.is_empty() && !request.magnet.is_empty() {
            TorrentSource::Magnet(request.magnet.clone())
        } else {
            TorrentSource::Metainfo(request.metainfo.clone())
        };
        // A blob from the source client makes libtorrent trust the existing
        // payload instead of hashing it again.
        let resume_data = (!request.resume_data.is_empty()).then(|| request.resume_data.clone());
        let spec = AddTorrent {
            name: request.name,
            total_bytes,
            source,
            save_path,
            resume_data: resume_data.clone(),
        };
        let name = spec.name.clone();
        let match_name = name.clone();
        let save_path = spec.save_path.clone();
        let is_magnet = matches!(spec.source, TorrentSource::Magnet(_));
        // A magnet has no info dict yet: the URI goes into the store so a
        // restart resumes the metadata download, and the sweeper swaps it for
        // the real blob once the swarm delivers it.
        let metainfo = match &spec.source {
            TorrentSource::Metainfo(bytes) => bytes.clone(),
            TorrentSource::Magnet(uri) => uri.clone().into_bytes(),
        };
        let engine = Arc::clone(&self.state.engine);
        let result = tokio::task::spawn_blocking(move || {
            let mut engine = engine.lock().expect("engine mutex poisoned");
            match engine.add_torrent(spec) {
                Ok(id) => {
                    let trackers = engine
                        .trackers(id)
                        .map(|items| items.into_iter().map(|tracker| tracker.url).collect())
                        .unwrap_or_default();
                    let infohash = engine
                        .status(id)
                        .map(|status| status.infohash)
                        .unwrap_or_default();
                    Ok((id, trackers, infohash))
                }
                Err(error) => Err(error),
            }
        })
        .await
        .map_err(|error| Status::internal(error.to_string()))?;
        let (id, trackers, infohash, duplicate) = match result {
            Ok((id, trackers, infohash)) => (id, trackers, infohash, false),
            Err(EngineError::AlreadyExists { id }) => (id, Vec::new(), String::new(), true),
            Err(error) => return Err(engine_status(error)),
        };
        if !duplicate {
            self.state.audit(&actor, "add", name.clone());
            let persisted = PersistedTorrent {
                id,
                name: name.clone(),
                save_path: save_path.clone(),
                metainfo,
                resume_data,
                paused_by_user: false,
                label: None,
            };
            self.persist(move |store| persist::save_torrent(store, &persisted))
                .await?;
            if is_magnet {
                self.state.track_magnet(id);
            }
            if label.is_empty() {
                self.match_and_assign(id, &match_name, &trackers).await?;
            } else {
                self.assign_label(id, &label).await?;
            }
            if let Some(message) = low {
                let event =
                    crate::events::NewEvent::new(crate::events::EventKind::Error, id, name.clone())
                        .with_error(Some(message));
                if let Err(error) = self.state.publish_event(event).await {
                    eprintln!("hook journal: {error}");
                }
            }
            let event = crate::hooks::added_event(id, &name, &save_path, &infohash);
            if let Err(error) = self.state.publish_event(event).await {
                eprintln!("hook journal: {error}");
            }
        }
        // Sequential mode is a per-torrent flag libtorrent keeps across
        // restarts through the resume data, so setting it once after the add
        // is enough (a duplicate keeps whatever it had).
        if request.sequential && !duplicate {
            self.with_engine(move |engine| engine.set_sequential(id, true))
                .await?;
        }
        // `[session] add_paused` covers every add path: a manual add, an RSS
        // item and AutoAdd all pass through here or mirror this rule.
        if config.session.add_paused && !duplicate {
            if let Err(error) = self.pause_imported(id).await {
                let event =
                    crate::events::NewEvent::new(crate::events::EventKind::Error, id, name.clone())
                        .with_error(Some(format!(
                            "pausing after add failed: {}",
                            error.message()
                        )));
                if let Err(error) = self.state.publish_event(event).await {
                    eprintln!("hook journal: {error}");
                }
            }
        }
        Ok(Response::new(AddTorrentResponse { id, duplicate }))
    }

    async fn import_preview(
        &self,
        request: Request<ImportPreviewRequest>,
    ) -> Result<Response<ImportPreviewResponse>, Status> {
        self.state.auth.check(request.metadata())?;
        let request = request.into_inner();
        let report = import_report(
            &request.source,
            &request.state_dir,
            &request.config_dir,
            &request.options,
        )?;
        let present: std::collections::BTreeSet<String> = {
            let engine = self.state.engine.lock().expect("engine mutex poisoned");
            engine
                .list()
                .into_iter()
                .map(|status| status.infohash.to_ascii_lowercase())
                .collect()
        };
        let mut present_count = 0u32;
        let mut torrents = Vec::with_capacity(report.torrents.len());
        for torrent in &report.torrents {
            let already_present = present.contains(&torrent.info_hash.to_ascii_lowercase());
            if already_present {
                present_count += 1;
            }
            torrents.push(ImportTorrentEntry {
                name: torrent.name.clone(),
                info_hash: torrent.info_hash.clone(),
                total_bytes: torrent.total_bytes,
                label: torrent.label.clone().unwrap_or_default(),
                already_present,
                save_path: torrent.save_path.clone().unwrap_or_default(),
                trackers: torrent.trackers.clone(),
            });
        }
        Ok(Response::new(ImportPreviewResponse {
            torrents,
            labels: report
                .plugins
                .labels
                .iter()
                .map(|label| label.name.clone())
                .collect(),
            warnings: report.warnings,
            present: present_count,
        }))
    }

    async fn import_state(
        &self,
        request: Request<ImportStateRequest>,
    ) -> Result<Response<ImportStateResponse>, Status> {
        self.state.auth.check_write(request.metadata())?;
        let metadata = request.metadata().clone();
        let request = request.into_inner();
        let report = import_report(
            &request.source,
            &request.state_dir,
            &request.config_dir,
            &request.options,
        )?;
        let mut warnings = report.warnings.clone();
        let mut outcomes = Vec::with_capacity(report.torrents.len());
        let mut added = 0u32;
        let mut skipped = 0u32;
        let mut failed = 0u32;
        // An empty selection imports everything, which keeps the old callers
        // working; the GUI sends exactly the rows the user ticked.
        let selected: std::collections::BTreeSet<String> = request
            .info_hashes
            .iter()
            .map(|hash| hash.to_ascii_lowercase())
            .collect();
        let mut matched: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();

        // A torrent can only be added under an existing label, so the
        // declared ones are created first. `create_label` upserts, so the
        // "created" count comes from what was there before the loop.
        let existing: std::collections::BTreeMap<String, ProtoLabel> = {
            let state = self.state.labels.lock().expect("label state poisoned");
            state
                .list()
                .into_iter()
                .map(|label| (label.name.clone(), label_to_proto(&label)))
                .collect()
        };
        let mut labels_created = 0u32;
        for label in &report.plugins.labels {
            // The source may declare a label without a move target; an
            // existing one in Ferrent is then kept instead of being cleared.
            let move_completed_path = label
                .move_completed_path
                .clone()
                .or_else(|| {
                    existing
                        .get(&label.name)
                        .map(|label| label.move_completed_path.clone())
                        .filter(|path| !path.is_empty())
                })
                .unwrap_or_default();
            let mut create = Request::new(CreateLabelRequest {
                label: Some(ProtoLabel {
                    name: label.name.clone(),
                    color: label.color.clone(),
                    move_completed_path,
                    ..ProtoLabel::default()
                }),
            });
            *create.metadata_mut() = metadata.clone();
            match self.create_label(create).await {
                Ok(_) if !existing.contains_key(&label.name) => labels_created += 1,
                Ok(_) => {}
                Err(error) if error.code() == tonic::Code::AlreadyExists => {}
                Err(error) => warnings.push(format!("label {}: {error}", label.name)),
            }
        }
        if request.labels_only {
            return Ok(Response::new(ImportStateResponse {
                outcomes: Vec::new(),
                added: 0,
                skipped: 0,
                failed: 0,
                warnings,
                labels_created,
            }));
        }

        let mut paused_ids: Vec<TorrentId> = Vec::new();
        for torrent in report.torrents {
            let hash = torrent.info_hash.to_ascii_lowercase();
            if !selected.is_empty() && !selected.contains(&hash) {
                continue;
            }
            matched.insert(hash);
            let outcome = |status: &str, detail: &str| ImportOutcome {
                name: torrent.name.clone(),
                info_hash: torrent.info_hash.clone(),
                status: status.to_owned(),
                detail: detail.to_owned(),
            };
            let metainfo = match std::fs::read(&torrent.path) {
                Ok(bytes) => bytes,
                Err(error) => {
                    failed += 1;
                    outcomes.push(outcome("error", &error.to_string()));
                    continue;
                }
            };
            let mut add = Request::new(AddTorrentRequest {
                name: torrent.name.clone(),
                metainfo,
                save_path: torrent.save_path.clone().unwrap_or_default(),
                total_bytes: torrent.total_bytes,
                label: torrent.label.clone().unwrap_or_default(),
                magnet: String::new(),
                sequential: false,
                resume_data: torrent.resume_data.clone().unwrap_or_default(),
                torrent_url: String::new(),
            });
            *add.metadata_mut() = metadata.clone();
            match self.add_torrent(add).await {
                Ok(response) => {
                    let response = response.into_inner();
                    if response.duplicate {
                        skipped += 1;
                        outcomes.push(outcome("skipped", "already present"));
                    } else {
                        if request.paused {
                            if let Err(error) = self.pause_imported(response.id).await {
                                failed += 1;
                                outcomes.push(outcome("error", &error.to_string()));
                                continue;
                            }
                            paused_ids.push(response.id);
                        }
                        added += 1;
                        outcomes.push(outcome("added", ""));
                    }
                }
                Err(error) => {
                    failed += 1;
                    outcomes.push(outcome("error", &error.to_string()));
                }
            }
        }
        // A complete torrent can be picked up by the session between the add
        // and the per-torrent pause, so sweep once more: an imported torrent
        // that keeps running without the user's word risks a tracker ban.
        for id in paused_ids {
            if let Err(error) = self
                .with_engine(move |engine| pause_settled(engine, id))
                .await
            {
                warnings.push(format!("torrent {id}: pause verification failed: {error}"));
            }
        }
        if !selected.is_empty() && matched.len() < selected.len() {
            warnings.push(format!(
                "{} selected torrents are not in the source",
                selected.len() - matched.len()
            ));
        }

        Ok(Response::new(ImportStateResponse {
            outcomes,
            added,
            skipped,
            failed,
            warnings,
            labels_created,
        }))
    }

    async fn pause_torrent(
        &self,
        request: Request<PauseTorrentRequest>,
    ) -> Result<Response<PauseTorrentResponse>, Status> {
        let actor = self.state.auth.check_write(request.metadata())?;
        let id = request.into_inner().id;
        let paused = {
            let mut control = self
                .state
                .control
                .lock()
                .expect("pause control mutex poisoned");
            control.set_user(id, true);
            control.is_paused(id)
        };
        if paused {
            // Always ask the engine: a pause lost to the add path's
            // `auto_managed` flag leaves the authority paused while the
            // torrent keeps running, and a repeat pause used to be a no-op.
            if let Err(error) = self
                .with_engine(move |engine| pause_settled(engine, id))
                .await
            {
                self.state
                    .control
                    .lock()
                    .expect("pause control mutex poisoned")
                    .set_user(id, false);
                return Err(error);
            }
        }
        self.persist(move |store| persist::save_paused(store, id, true))
            .await?;
        // The table is served from the mirror; the engine keeps the real state.
        self.refresh_mirror(vec![id]).await?;
        self.state.audit(&actor, "pause", id.to_string());
        Ok(Response::new(PauseTorrentResponse {}))
    }

    async fn resume_torrent(
        &self,
        request: Request<ResumeTorrentRequest>,
    ) -> Result<Response<ResumeTorrentResponse>, Status> {
        let actor = self.state.auth.check_write(request.metadata())?;
        let id = request.into_inner().id;
        let (changed, paused) = {
            let mut control = self
                .state
                .control
                .lock()
                .expect("pause control mutex poisoned");
            let changed = control.set_user(id, false);
            (changed, control.is_paused(id))
        };
        if changed && !paused {
            self.state.audit(&actor, "resume", id.to_string());
            self.with_engine(move |engine| engine.resume(id)).await?;
        }
        self.persist(move |store| persist::save_paused(store, id, false))
            .await?;
        // The table is served from the mirror; the engine keeps the real state.
        self.refresh_mirror(vec![id]).await?;
        Ok(Response::new(ResumeTorrentResponse {}))
    }

    async fn remove_torrent(
        &self,
        request: Request<RemoveTorrentRequest>,
    ) -> Result<Response<RemoveTorrentResponse>, Status> {
        let actor = self.state.auth.check_write(request.metadata())?;
        let request = request.into_inner();
        let id = request.id;
        let delete_files = request.delete_files;
        if let Some(status) = self.state.mirror.get(id) {
            let event = crate::events::NewEvent::new(
                crate::events::EventKind::Removed,
                id,
                status.name.clone(),
            )
            .with_path(status.save_path.display().to_string())
            .with_infohash(status.infohash.clone());
            if let Err(error) = self.state.publish_event(event).await {
                eprintln!("hook journal: {error}");
            }
        }
        self.with_engine(move |engine| engine.remove(id, delete_files))
            .await?;
        self.state
            .control
            .lock()
            .expect("pause control mutex poisoned")
            .clear(id);
        self.state.magnet_settled(id);
        self.state
            .labels
            .lock()
            .expect("label state poisoned")
            .remove_torrent(id);
        self.persist(move |store| persist::remove_torrent(store, id))
            .await?;
        self.state.audit(&actor, "remove", id.to_string());
        Ok(Response::new(RemoveTorrentResponse {}))
    }

    async fn move_torrent(
        &self,
        request: Request<MoveTorrentRequest>,
    ) -> Result<Response<MoveTorrentResponse>, Status> {
        self.state.auth.check_write(request.metadata())?;
        let request = request.into_inner();
        let id = request.id;
        let up = direction_from_proto(request.direction) == ferrent_engine::QueueDirection::Up;
        if !self.state.mirror.move_in_queue(id, up) {
            return Err(Status::not_found(format!("torrent {id}")));
        }
        Ok(Response::new(MoveTorrentResponse {}))
    }

    async fn relocate_torrent(
        &self,
        request: Request<RelocateTorrentRequest>,
    ) -> Result<Response<RelocateTorrentResponse>, Status> {
        self.state.auth.check_write(request.metadata())?;
        let request = request.into_inner();
        let id = request.id;
        let path = PathBuf::from(request.path.trim());
        if path.as_os_str().is_empty() {
            return Err(Status::invalid_argument("a save path is required"));
        }
        if !path.is_absolute() {
            return Err(Status::invalid_argument("the save path must be absolute"));
        }
        // The whole point is "the data is already there": a missing target would
        // silently start a fresh download into it.
        if !path.is_dir() {
            return Err(Status::invalid_argument(format!(
                "{} is not an existing directory",
                path.display()
            )));
        }
        let (name, from) = self.state.mirror.get(id).map_or_else(
            || (String::new(), String::new()),
            |torrent| {
                (
                    torrent.name,
                    torrent.save_path.to_string_lossy().into_owned(),
                )
            },
        );
        let target = path.clone();
        self.with_engine(move |engine| engine.move_storage(id, target))
            .await?;
        self.state.mirror.set_save_path(id, &path);
        let stored = path.clone();
        self.persist(move |store| persist::save_torrent_path(store, id, &stored))
            .await?;
        if !request.no_recheck {
            self.with_engine(move |engine| engine.force_recheck(id))
                .await?;
        }
        self.state.log_event(
            crate::eventlog::Entry::at("relocate", id, name)
                .with_transition(&from, &path.to_string_lossy())
                .with_detail(if request.no_recheck {
                    "no recheck"
                } else {
                    "recheck"
                }),
            true,
        );
        Ok(Response::new(RelocateTorrentResponse {
            save_path: path.to_string_lossy().into_owned(),
        }))
    }

    async fn list_labels(
        &self,
        request: Request<ListLabelsRequest>,
    ) -> Result<Response<ListLabelsResponse>, Status> {
        self.state.auth.check(request.metadata())?;
        let config = self
            .state
            .config
            .resolved()
            .map_err(|error| Status::internal(error.to_string()))?;
        let labels = {
            let state = self.state.labels.lock().expect("label state poisoned");
            let counts = state.counts();
            state
                .list()
                .into_iter()
                .map(|label| LabelEntry {
                    torrent_count: counts.get(&label.name).copied().unwrap_or(0),
                    download_path: crate::diskguard::paths::download_path(
                        &config,
                        "",
                        &label.name,
                        label.move_completed_path.as_deref(),
                    )
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                    label: Some(label_to_proto(&label)),
                })
                .collect()
        };
        Ok(Response::new(ListLabelsResponse { labels }))
    }

    async fn create_label(
        &self,
        request: Request<CreateLabelRequest>,
    ) -> Result<Response<LabelResponse>, Status> {
        self.state.auth.check_write(request.metadata())?;
        let label = label_from_proto(request.into_inner().label.unwrap_or_default())?;
        {
            let mut state = self.state.labels.lock().expect("label state poisoned");
            state
                .upsert(label.clone())
                .map_err(Status::invalid_argument)?;
        }
        let persisted = label.clone();
        self.persist(move |store| labels::save_label(store, &persisted))
            .await?;
        self.apply_auto_labels().await?;
        self.apply_label_limits(&label.name).await?;
        Ok(Response::new(LabelResponse {
            label: Some(label_to_proto(&label)),
        }))
    }

    async fn update_label(
        &self,
        request: Request<UpdateLabelRequest>,
    ) -> Result<Response<LabelResponse>, Status> {
        self.state.auth.check_write(request.metadata())?;
        let request = request.into_inner();
        let old_name = DomainLabel::normalize_name(&request.old_name);
        let label = label_from_proto(request.label.unwrap_or_default())?;
        let affected = {
            let mut state = self.state.labels.lock().expect("label state poisoned");
            if old_name.is_empty() || old_name == label.name {
                state
                    .upsert(label.clone())
                    .map_err(Status::invalid_argument)?;
                Vec::new()
            } else {
                state
                    .rename(&old_name, label.clone())
                    .map_err(Status::invalid_argument)?
            }
        };
        let persisted = label.clone();
        self.persist(move |store| labels::save_label(store, &persisted))
            .await?;
        if !old_name.is_empty() && old_name != label.name {
            let removed = old_name.clone();
            self.persist(move |store| labels::delete_label(store, &removed))
                .await?;
            for id in &affected {
                let id = *id;
                let name = label.name.clone();
                self.persist(move |store| persist::save_torrent_label(store, id, Some(&name)))
                    .await?;
            }
            self.apply_limits_many(&affected).await?;
        }
        self.apply_auto_labels().await?;
        self.apply_label_limits(&label.name).await?;
        Ok(Response::new(LabelResponse {
            label: Some(label_to_proto(&label)),
        }))
    }

    async fn delete_label(
        &self,
        request: Request<DeleteLabelRequest>,
    ) -> Result<Response<DeleteLabelResponse>, Status> {
        self.state.auth.check_write(request.metadata())?;
        let name = DomainLabel::normalize_name(&request.into_inner().name);
        let affected = {
            let mut state = self.state.labels.lock().expect("label state poisoned");
            state.remove(&name)
        };
        let persisted_name = name.clone();
        self.persist(move |store| labels::delete_label(store, &persisted_name))
            .await?;
        for id in &affected {
            let id = *id;
            self.persist(move |store| persist::save_torrent_label(store, id, None))
                .await?;
        }
        self.apply_limits_many(&affected).await?;
        Ok(Response::new(DeleteLabelResponse {
            removed: true,
            cleared_assignments: affected.len() as u32,
        }))
    }

    async fn set_torrent_label(
        &self,
        request: Request<SetTorrentLabelRequest>,
    ) -> Result<Response<SetTorrentLabelResponse>, Status> {
        self.state.auth.check_write(request.metadata())?;
        let request = request.into_inner();
        let id = request.id;
        let name = DomainLabel::normalize_name(&request.label);
        let label = (!name.is_empty()).then_some(name);
        {
            let mut state = self.state.labels.lock().expect("label state poisoned");
            state
                .assign(id, label.clone())
                .map_err(Status::invalid_argument)?;
        }
        let persisted = label.clone();
        self.persist(move |store| persist::save_torrent_label(store, id, persisted.as_deref()))
            .await?;
        self.apply_limits(id).await?;
        Ok(Response::new(SetTorrentLabelResponse {
            label: label.unwrap_or_default(),
        }))
    }

    async fn set_torrent_limits(
        &self,
        request: Request<SetTorrentLimitsRequest>,
    ) -> Result<Response<SetTorrentLimitsResponse>, Status> {
        self.state.auth.check_write(request.metadata())?;
        let request = request.into_inner();
        let limits = (!request.clear).then_some(TorrentLimits {
            download_rate_limit: request.download_rate_limit,
            upload_rate_limit: request.upload_rate_limit,
            connections_limit: request.connections_limit,
            upload_slots_limit: request.upload_slots_limit,
        });
        {
            let mut state = self.state.labels.lock().expect("label state poisoned");
            state.set_override(request.id, limits);
        }
        self.apply_limits(request.id).await?;
        Ok(Response::new(SetTorrentLimitsResponse {}))
    }

    async fn get_auto_add_status(
        &self,
        request: Request<GetAutoAddStatusRequest>,
    ) -> Result<Response<GetAutoAddStatusResponse>, Status> {
        self.state.auth.check(request.metadata())?;
        let config = self
            .state
            .config
            .resolved()
            .map_err(|error| Status::internal(error.to_string()))?;
        let runtime = self.state.autoadd_status();
        let dirs = config
            .autoadd
            .iter()
            .map(|watch| {
                let status = runtime
                    .iter()
                    .find(|(path, _)| *path == watch.path)
                    .map(|(_, status)| status);
                AutoAddDirStatus {
                    path: watch.path.display().to_string(),
                    enabled: watch.enabled,
                    label: watch.label.clone().unwrap_or_default(),
                    move_to: watch
                        .move_to
                        .as_ref()
                        .map(|path| path.display().to_string())
                        .unwrap_or_default(),
                    pending: status.map_or(0, |status| status.pending),
                    added: status.map_or(0, |status| status.added),
                    duplicates: status.map_or(0, |status| status.duplicates),
                    invalid: status.map_or(0, |status| status.invalid),
                    deferred: status.map_or(0, |status| status.deferred),
                    last_error: status
                        .and_then(|status| status.last_error.clone())
                        .unwrap_or_default(),
                    last_scan_unix: status
                        .and_then(|status| status.last_scan)
                        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                        .map_or(0, |elapsed| {
                            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
                        }),
                }
            })
            .collect();
        Ok(Response::new(GetAutoAddStatusResponse { dirs }))
    }

    async fn scan_auto_add(
        &self,
        request: Request<ScanAutoAddRequest>,
    ) -> Result<Response<ScanAutoAddResponse>, Status> {
        self.state.auth.check_write(request.metadata())?;
        let path = request.into_inner().path;
        let totals = if path.is_empty() {
            self.state.scan_now().await
        } else {
            let path = PathBuf::from(&path);
            let labels = self
                .state
                .config
                .resolved()
                .map_err(|error| Status::internal(error.to_string()))?
                .autoadd;
            if !labels.iter().any(|watch| watch.path == path) {
                return Err(Status::not_found(format!(
                    "watch directory {path:?} is not configured"
                )));
            }
            self.state
                .scan_watch_now(&path)
                .await
                .ok_or_else(|| Status::not_found("watch directory vanished"))?
        };
        Ok(Response::new(ScanAutoAddResponse {
            added: totals.added,
            duplicates: totals.duplicates,
            failed: totals.failed,
            invalid: totals.invalid,
            deferred: totals.deferred,
        }))
    }

    async fn get_hook_status(
        &self,
        request: Request<GetHookStatusRequest>,
    ) -> Result<Response<GetHookStatusResponse>, Status> {
        self.state.auth.check(request.metadata())?;
        let limit = match request.into_inner().limit {
            0 => 20,
            limit => usize::try_from(limit).unwrap_or(20).min(200),
        };
        let store = Arc::clone(&self.state.store);
        let (pending, runs) = tokio::task::spawn_blocking(move || {
            let store = store.lock().expect("state store mutex poisoned");
            let pending = crate::events::pending_len(&**store).unwrap_or(0);
            let runs = crate::events::recent_runs(&**store, limit).unwrap_or_default();
            (pending, runs)
        })
        .await
        .map_err(|error| Status::internal(error.to_string()))?;
        let runs = runs
            .into_iter()
            .map(|run| {
                let succeeded = run.succeeded();
                ProtoHookRun {
                    event: run.event.as_str().to_owned(),
                    torrent_id: run.torrent_id,
                    torrent_name: run.torrent_name,
                    command: run.command,
                    succeeded,
                    exit_code: run.exit_code.unwrap_or(0),
                    timed_out: run.timed_out,
                    duration_ms: run.duration_ms,
                    stdout: run.stdout,
                    stderr: run.stderr,
                    at_unix: run.at_unix,
                }
            })
            .collect();
        Ok(Response::new(GetHookStatusResponse {
            pending: u32::try_from(pending).unwrap_or(u32::MAX),
            runs,
        }))
    }

    async fn rename_torrent(
        &self,
        request: Request<RenameTorrentRequest>,
    ) -> Result<Response<RenameTorrentResponse>, Status> {
        let actor = self.state.auth.check_write(request.metadata())?;
        let request = request.into_inner();
        let name = request.name.trim().to_owned();
        if name.is_empty() || name.chars().count() > 512 || name.chars().any(char::is_control) {
            return Err(Status::invalid_argument(
                "the new name must be non-empty, at most 512 characters and free of control characters",
            ));
        }
        let id = request.id;
        if !self.state.mirror.set_name(id, &name) {
            return Err(Status::not_found(format!("torrent {id} not found")));
        }
        let stored = name.clone();
        self.persist(move |store| persist::save_display_name(store, id, Some(&stored)))
            .await?;
        self.state.audit(&actor, "rename", format!("{id}: {name}"));
        let status = self
            .state
            .mirror
            .get(id)
            .ok_or_else(|| Status::not_found(format!("torrent {id} not found")))?;
        let mut torrent = to_proto_torrent(status);
        torrent.pause_reasons = self
            .state
            .control
            .lock()
            .expect("pause control mutex poisoned")
            .reasons(id)
            .bits();
        torrent.label = self
            .state
            .labels
            .lock()
            .expect("label state poisoned")
            .label(id)
            .unwrap_or_default()
            .to_owned();
        Ok(Response::new(RenameTorrentResponse {
            torrent: Some(torrent),
        }))
    }

    async fn get_torrent(
        &self,
        request: Request<GetTorrentRequest>,
    ) -> Result<Response<GetTorrentResponse>, Status> {
        self.state.auth.check(request.metadata())?;
        let id = request.into_inner().id;
        let status = self
            .state
            .mirror
            .get(id)
            .ok_or_else(|| Status::not_found(format!("torrent {id} not found")))?;
        let mut torrent = to_proto_torrent(status);
        torrent.pause_reasons = self
            .state
            .control
            .lock()
            .expect("pause control mutex poisoned")
            .reasons(id)
            .bits();
        torrent.label = self
            .state
            .labels
            .lock()
            .expect("label state poisoned")
            .label(id)
            .unwrap_or_default()
            .to_owned();
        Ok(Response::new(GetTorrentResponse {
            torrent: Some(torrent),
        }))
    }

    async fn get_torrent_metainfo(
        &self,
        request: Request<GetTorrentMetainfoRequest>,
    ) -> Result<Response<GetTorrentMetainfoResponse>, Status> {
        self.state.auth.check(request.metadata())?;
        let id = request.into_inner().id;
        let (metainfo, name) = {
            let store = self.state.store.lock().expect("store mutex poisoned");
            let metainfo = crate::persist::load_metainfo(&**store, id)
                .map_err(|error| Status::internal(error.to_string()))?;
            let name = crate::persist::load_display_names(&**store)
                .map_err(|error| Status::internal(error.to_string()))?
                .get(&id)
                .cloned()
                .unwrap_or_default();
            (metainfo, name)
        };
        let metainfo =
            metainfo.ok_or_else(|| Status::not_found(format!("torrent {id} is not stored")))?;
        // A magnet keeps its URI in this slot until the metadata arrives; the
        // client can save the real blob only after that.
        if metainfo.starts_with(b"magnet:") {
            return Err(Status::failed_precondition(
                "the metadata has not arrived yet; try again once the swarm delivers it",
            ));
        }
        Ok(Response::new(GetTorrentMetainfoResponse { metainfo, name }))
    }

    async fn list_torrents(
        &self,
        request: Request<ListTorrentsRequest>,
    ) -> Result<Response<ListTorrentsResponse>, Status> {
        self.state.auth.check(request.metadata())?;
        let request = request.into_inner();
        let query = TorrentQuery {
            filter: (!request.filter.is_empty()).then_some(request.filter),
            state: (request.state_filter != 0).then_some(request.state_filter),
            label: (!request.label_filter.is_empty()).then_some(request.label_filter),
            sort: sort_from_proto(request.sort),
            descending: request.descending,
            offset: request.offset as usize,
            limit: request.limit as usize,
        };
        let labels = self
            .state
            .labels
            .lock()
            .expect("label state poisoned")
            .assignments();
        let (torrents, total) = self.state.mirror.query_page_with_labels(&query, &labels);
        let reasons = self
            .state
            .control
            .lock()
            .expect("pause control mutex poisoned")
            .snapshot();
        Ok(Response::new(ListTorrentsResponse {
            torrents: torrents
                .into_iter()
                .map(|status| {
                    let id = status.id;
                    let mut torrent = to_proto_torrent(status);
                    torrent.pause_reasons = reasons.get(&id).copied().unwrap_or_default().bits();
                    torrent.label = labels.get(&id).cloned().unwrap_or_default();
                    torrent
                })
                .collect(),
            total: total as u32,
        }))
    }

    async fn get_torrent_files(
        &self,
        request: Request<GetTorrentFilesRequest>,
    ) -> Result<Response<GetTorrentFilesResponse>, Status> {
        self.state.auth.check(request.metadata())?;
        let id = request.into_inner().id;
        let files = self.with_engine(move |engine| engine.files(id)).await?;
        Ok(Response::new(GetTorrentFilesResponse {
            files: files
                .into_iter()
                .map(|file| TorrentFile {
                    path: file.path,
                    size: file.size,
                    progress: file.progress,
                    priority: file.priority,
                })
                .collect(),
        }))
    }

    async fn get_piece_map(
        &self,
        request: Request<GetPieceMapRequest>,
    ) -> Result<Response<GetPieceMapResponse>, Status> {
        self.state.auth.check(request.metadata())?;
        let id = request.into_inner().id;
        let map = self
            .with_engine(move |engine| engine.piece_map(id))
            .await?
            .ok_or_else(|| Status::not_found(format!("torrent {id} not found")))?;
        Ok(Response::new(GetPieceMapResponse {
            num_pieces: map.num_pieces,
            piece_size: map.piece_size,
            bits: map.bits,
        }))
    }

    async fn set_file_priorities(
        &self,
        request: Request<SetFilePrioritiesRequest>,
    ) -> Result<Response<SetFilePrioritiesResponse>, Status> {
        self.state.auth.check_write(request.metadata())?;
        let request = request.into_inner();
        let id = request.id;
        let priorities = request.priorities;
        let files = self
            .with_engine(move |engine| {
                let current = engine.files(id)?;
                if current.len() != priorities.len() {
                    return Err(EngineError::Rejected {
                        reason: format!(
                            "torrent {id} has {} files, got {} priorities",
                            current.len(),
                            priorities.len()
                        ),
                    });
                }
                engine.set_file_priorities(id, &priorities)?;
                // libtorrent applies priorities asynchronously, so an immediate
                // read may still show the old values; report what we asked for.
                let files = engine.files(id)?;
                let files: Vec<ferrent_engine::TorrentFileInfo> = files
                    .into_iter()
                    .zip(priorities)
                    .map(|(mut file, priority)| {
                        file.priority = priority.clamp(0, 7);
                        file
                    })
                    .collect();
                Ok(files)
            })
            .await?;
        Ok(Response::new(SetFilePrioritiesResponse {
            files: files
                .into_iter()
                .map(|file| TorrentFile {
                    path: file.path,
                    size: file.size,
                    progress: file.progress,
                    priority: file.priority,
                })
                .collect(),
        }))
    }

    async fn create_torrent(
        &self,
        request: Request<CreateTorrentRequest>,
    ) -> Result<Response<CreateTorrentResponse>, Status> {
        self.state.auth.check_write(request.metadata())?;
        let request = request.into_inner();
        let path = request.path.trim().to_owned();
        if path.is_empty() {
            return Err(Status::invalid_argument("path must not be empty"));
        }
        let spec = ferrent_engine::CreateTorrentSpec {
            path: PathBuf::from(path),
            piece_length: request.piece_length,
            trackers: request.trackers,
        };
        let created = self
            .with_engine(move |engine| engine.create_torrent(spec))
            .await?;
        Ok(Response::new(CreateTorrentResponse {
            metainfo: created.metainfo,
            infohash: created.infohash,
        }))
    }

    async fn recheck_torrent(
        &self,
        request: Request<RecheckTorrentRequest>,
    ) -> Result<Response<RecheckTorrentResponse>, Status> {
        self.state.auth.check_write(request.metadata())?;
        let id = request.into_inner().id;
        self.with_engine(move |engine| engine.force_recheck(id))
            .await?;
        let name = self
            .state
            .mirror
            .get(id)
            .map(|torrent| torrent.name)
            .unwrap_or_default();
        self.state.log_event(
            crate::eventlog::Entry::at("recheck", id, name).with_detail("requested"),
            true,
        );
        Ok(Response::new(RecheckTorrentResponse {}))
    }

    async fn set_sequential(
        &self,
        request: Request<SetSequentialRequest>,
    ) -> Result<Response<SetSequentialResponse>, Status> {
        self.state.auth.check_write(request.metadata())?;
        let request = request.into_inner();
        let (id, on) = (request.id, request.on);
        let status = self
            .with_engine(move |engine| {
                engine.set_sequential(id, on)?;
                engine.status(id)
            })
            .await?;
        // The table is served from the mirror, so the new flag has to land
        // there; the engine only reports it in its own status snapshot.
        self.state.mirror.apply(EngineEvent::Added(status));
        Ok(Response::new(SetSequentialResponse {}))
    }

    async fn set_super_seeding(
        &self,
        request: Request<SetSuperSeedingRequest>,
    ) -> Result<Response<SetSuperSeedingResponse>, Status> {
        self.state.auth.check_write(request.metadata())?;
        let request = request.into_inner();
        let (id, on) = (request.id, request.on);
        let status = self
            .with_engine(move |engine| {
                engine.set_super_seeding(id, on)?;
                engine.status(id)
            })
            .await?;
        self.state.mirror.apply(EngineEvent::Added(status));
        Ok(Response::new(SetSuperSeedingResponse {}))
    }

    async fn set_piece_boost(
        &self,
        request: Request<SetPieceBoostRequest>,
    ) -> Result<Response<SetPieceBoostResponse>, Status> {
        self.state.auth.check_write(request.metadata())?;
        let request = request.into_inner();
        let id = request.id;
        // An unset flag keeps the current value, so a caller can flip one of
        // the two without reading the torrent first.
        let current = self
            .state
            .mirror
            .get(id)
            .ok_or_else(|| Status::not_found(format!("torrent {id} not found")))?;
        let first = request.first.unwrap_or(current.first_piece);
        let last = request.last.unwrap_or(current.last_piece);
        let status = self
            .with_engine(move |engine| {
                engine.set_piece_boost(id, first, last)?;
                engine.status(id)
            })
            .await?;
        self.state.mirror.apply(EngineEvent::Added(status.clone()));
        Ok(Response::new(SetPieceBoostResponse {
            torrent: Some(to_proto_torrent(status)),
        }))
    }

    async fn add_tracker(
        &self,
        request: Request<AddTrackerRequest>,
    ) -> Result<Response<AddTrackerResponse>, Status> {
        self.state.auth.check_write(request.metadata())?;
        let request = request.into_inner();
        let url = announce_url(&request.url)?;
        let id = request.id;
        self.with_engine(move |engine| engine.add_tracker(id, &url))
            .await?;
        Ok(Response::new(AddTrackerResponse {}))
    }

    async fn remove_tracker(
        &self,
        request: Request<RemoveTrackerRequest>,
    ) -> Result<Response<RemoveTrackerResponse>, Status> {
        self.state.auth.check_write(request.metadata())?;
        let request = request.into_inner();
        let url = announce_url(&request.url)?;
        let id = request.id;
        self.with_engine(move |engine| engine.remove_tracker(id, &url))
            .await?;
        Ok(Response::new(RemoveTrackerResponse {}))
    }

    async fn get_web_seeds(
        &self,
        request: Request<GetWebSeedsRequest>,
    ) -> Result<Response<GetWebSeedsResponse>, Status> {
        self.state.auth.check(request.metadata())?;
        let id = request.into_inner().id;
        let urls = self.with_engine(move |engine| engine.web_seeds(id)).await?;
        Ok(Response::new(GetWebSeedsResponse { urls }))
    }

    async fn set_web_seeds(
        &self,
        request: Request<SetWebSeedsRequest>,
    ) -> Result<Response<SetWebSeedsResponse>, Status> {
        self.state.auth.check_write(request.metadata())?;
        let request = request.into_inner();
        let mut urls = Vec::with_capacity(request.urls.len());
        for raw in &request.urls {
            urls.push(web_seed_url(raw)?);
        }
        let id = request.id;
        let applied = self
            .with_engine(move |engine| {
                engine.set_web_seeds(id, &urls)?;
                engine.web_seeds(id)
            })
            .await?;
        Ok(Response::new(SetWebSeedsResponse { urls: applied }))
    }

    async fn get_stats(
        &self,
        request: Request<GetStatsRequest>,
    ) -> Result<Response<GetStatsResponse>, Status> {
        self.state.auth.check(request.metadata())?;
        let status = self.state.aggregate_status();
        let mut downloaded = 0_u64;
        let mut uploaded = 0_u64;
        let mut peers = 0_u64;
        for torrent in &self.state.mirror.all() {
            downloaded = downloaded.saturating_add(torrent.downloaded_bytes);
            uploaded = uploaded.saturating_add(torrent.uploaded_bytes);
            peers = peers.saturating_add(u64::from(torrent.peers));
        }
        let ratio = if downloaded > 0 {
            uploaded as f32 / downloaded as f32
        } else {
            0.0
        };
        let uptime = (chrono::Utc::now().timestamp() - self.state.started_unix).max(0);
        Ok(Response::new(GetStatsResponse {
            downloaded_bytes: downloaded,
            uploaded_bytes: uploaded,
            ratio,
            torrent_count: status.torrent_count,
            downloading_count: status.downloading,
            seeding_count: status.seeding,
            queued_count: status.queued,
            paused_count: status.paused,
            checking_count: status.checking,
            error_count: status.error,
            moving_count: status.moving,
            peers,
            uptime_secs: uptime,
            download_rate: status.download_rate,
            upload_rate: status.upload_rate,
        }))
    }

    async fn refresh_blocklist(
        &self,
        request: Request<RefreshBlocklistRequest>,
    ) -> Result<Response<RefreshBlocklistResponse>, Status> {
        self.state.auth.check_write(request.metadata())?;
        let errors = self.state.refresh_blocklist().await;
        let status = self
            .state
            .blocklist
            .lock()
            .expect("blocklist mutex poisoned")
            .clone();
        Ok(Response::new(RefreshBlocklistResponse {
            ranges: status.ranges,
            refreshed_unix: status.refreshed_unix,
            errors,
        }))
    }

    async fn rename_torrent_file(
        &self,
        request: Request<RenameTorrentFileRequest>,
    ) -> Result<Response<RenameTorrentFileResponse>, Status> {
        self.state.auth.check_write(request.metadata())?;
        let request = request.into_inner();
        let name = request.name.trim().to_owned();
        if name.is_empty() || name.contains('/') {
            return Err(Status::invalid_argument(
                "the new file name must be non-empty and contain no '/'",
            ));
        }
        let id = request.id;
        let index = request.index as usize;
        let files = self
            .with_engine(move |engine| {
                let current = engine.files(id)?;
                if index >= current.len() {
                    return Err(EngineError::Rejected {
                        reason: format!(
                            "file index {index} is out of range (0..{})",
                            current.len()
                        ),
                    });
                }
                engine.rename_file(id, index, &name)?;
                engine.files(id)
            })
            .await?;
        Ok(Response::new(RenameTorrentFileResponse {
            files: files
                .into_iter()
                .map(|file| TorrentFile {
                    path: file.path,
                    size: file.size,
                    progress: file.progress,
                    priority: file.priority,
                })
                .collect(),
        }))
    }

    async fn get_rss_status(
        &self,
        request: Request<GetRssStatusRequest>,
    ) -> Result<Response<GetRssStatusResponse>, Status> {
        self.state.auth.check(request.metadata())?;
        let feeds = self
            .state
            .rss_status()
            .into_iter()
            .map(|feed| feed.to_proto())
            .collect();
        Ok(Response::new(GetRssStatusResponse { feeds }))
    }

    async fn preview_rss_feed(
        &self,
        request: Request<PreviewRssFeedRequest>,
    ) -> Result<Response<PreviewRssFeedResponse>, Status> {
        self.state.auth.check(request.metadata())?;
        let request = request.into_inner();
        let feed = crate::config::RssFeedConfig {
            url: request.url,
            label: request.label,
            filter: request.filter,
            rule: request
                .rule
                .into_iter()
                .map(|rule| crate::config::RssRuleConfig {
                    filter: rule.filter,
                    label: rule.label,
                })
                .collect(),
            links_are_torrents: request.links_are_torrents,
            ..crate::config::RssFeedConfig::default()
        };
        let report = self
            .state
            .rss_preview(feed)
            .await
            .map_err(Status::invalid_argument)?;
        Ok(Response::new(PreviewRssFeedResponse {
            total: report.total,
            items: report
                .items
                .into_iter()
                .map(|item| RssPreviewItem {
                    title: item.title,
                    torrent_url: item.torrent_url,
                    matched: item.matched,
                    reason: item.reason,
                    rule_index: item.rule_index,
                    rule_label: item.rule_label,
                })
                .collect(),
        }))
    }

    async fn get_torrent_peers(
        &self,
        request: Request<GetTorrentPeersRequest>,
    ) -> Result<Response<GetTorrentPeersResponse>, Status> {
        self.state.auth.check(request.metadata())?;
        let id = request.into_inner().id;
        let peers = self.with_engine(move |engine| engine.peers(id)).await?;
        Ok(Response::new(GetTorrentPeersResponse {
            peers: peers
                .into_iter()
                .map(|peer| TorrentPeer {
                    endpoint: peer.endpoint,
                    client: peer.client,
                    progress: peer.progress,
                    download_rate: peer.download_rate,
                    upload_rate: peer.upload_rate,
                })
                .collect(),
        }))
    }

    async fn get_torrent_trackers(
        &self,
        request: Request<GetTorrentTrackersRequest>,
    ) -> Result<Response<GetTorrentTrackersResponse>, Status> {
        self.state.auth.check(request.metadata())?;
        let id = request.into_inner().id;
        let trackers = self.with_engine(move |engine| engine.trackers(id)).await?;
        Ok(Response::new(GetTorrentTrackersResponse {
            trackers: trackers
                .into_iter()
                .map(|tracker| TorrentTracker {
                    url: tracker.url,
                    status: tracker.status,
                    seeds: tracker.seeds,
                    leechers: tracker.leechers,
                    message: tracker.message,
                    next_announce: tracker.next_announce,
                    fails: tracker.fails,
                })
                .collect(),
        }))
    }

    async fn force_announce(
        &self,
        request: Request<ForceAnnounceRequest>,
    ) -> Result<Response<ForceAnnounceResponse>, Status> {
        self.state.auth.check_write(request.metadata())?;
        let id = request.into_inner().id;
        self.with_engine(move |engine| engine.force_announce(id))
            .await?;
        Ok(Response::new(ForceAnnounceResponse {}))
    }

    async fn get_status(
        &self,
        request: Request<GetStatusRequest>,
    ) -> Result<Response<GetStatusResponse>, Status> {
        let actor = self.state.auth.check(request.metadata())?;
        let status = self.state.aggregate_status();
        let scheduler = self.state.scheduler_status();
        let blocklist = self
            .state
            .blocklist
            .lock()
            .expect("blocklist mutex poisoned")
            .clone();
        let network = self
            .with_engine(|engine| Ok(engine.network_status()))
            .await?;
        let configured_listen_port = self
            .state
            .config
            .resolved()
            .map_or(0, |config| config.network.listen_port);
        Ok(Response::new(GetStatusResponse {
            torrent_count: status.torrent_count,
            download_rate: status.download_rate,
            upload_rate: status.upload_rate,
            free_space_bytes: status.free_space,
            downloading_count: status.downloading,
            seeding_count: status.seeding,
            queued_count: status.queued,
            paused_count: status.paused,
            error_count: status.error,
            checking_count: status.checking,
            active_count: status.active,
            moving_count: status.moving,
            scheduler_enabled: self
                .state
                .config
                .resolved()
                .is_ok_and(|config| config.scheduler.enabled),
            scheduler_level: scheduler
                .level
                .map_or_else(String::new, |level| level.label().to_owned()),
            scheduler_next_unix: scheduler.next_unix,
            blocklist_ranges: blocklist.ranges,
            blocklist_refreshed_unix: blocklist.refreshed_unix,
            blocklist_error: blocklist.error.clone().unwrap_or_default(),
            daemon_version: crate::VERSION.to_owned(),
            uptime_secs: (chrono::Utc::now().timestamp() - self.state.started_unix).max(0),
            import_enabled: crate::platform::import_supported(),
            listen_port: u32::from(network.listen_port),
            has_incoming_connections: network.has_incoming_connections,
            configured_listen_port: u32::from(configured_listen_port),
            portmap_transport: network.portmap_transport,
            portmap_port: u32::from(network.portmap_port),
            portmap_error: network.portmap_error,
            portmap_enabled: self
                .state
                .config
                .resolved()
                .is_ok_and(|config| config.network.upnp || config.network.natpmp),
            random_port: self
                .state
                .config
                .resolved()
                .is_ok_and(|config| config.network.random_port),
            actor: actor.name,
            role: actor.role.as_str().to_owned(),
            process_rss_bytes: crate::metrics::rss_bytes(),
            process_cache_bytes: crate::metrics::cache_bytes(),
        }))
    }

    async fn test_listen_port(
        &self,
        request: Request<TestListenPortRequest>,
    ) -> Result<Response<TestListenPortResponse>, Status> {
        self.state.auth.check(request.metadata())?;
        let network = self
            .with_engine(|engine| Ok(engine.network_status()))
            .await?;
        let config = self.state.config.resolved().ok();
        let configured = config
            .as_ref()
            .map_or(0, |config| config.network.listen_port);
        let interfaces = config.as_ref().map_or_else(String::new, |config| {
            config.network.effective_listen_interfaces()
        });
        // The session reports 0 only while it is not listening; a bound port is
        // the authoritative answer, and the TCP probe just confirms that the
        // configured endpoint answers.
        let listening = network.listen_port != 0;
        let probe = probe_endpoint(&interfaces, network.listen_port).await;
        let detail = if !listening {
            "The session is not listening on any port.".to_owned()
        } else if probe {
            format!(
                "Listening on :{} and the endpoint accepts TCP.",
                network.listen_port
            )
        } else if network.has_incoming_connections {
            format!(
                "Listening on :{}; a peer is connected from the outside.",
                network.listen_port
            )
        } else {
            format!(
                "Listening on :{}, but no TCP connect succeeded and no peer has dialled in yet.",
                network.listen_port
            )
        };
        Ok(Response::new(TestListenPortResponse {
            listen_port: u32::from(network.listen_port),
            listening,
            incoming_seen: network.has_incoming_connections,
            configured_port: u32::from(configured),
            detail,
        }))
    }

    async fn get_notification_status(
        &self,
        request: Request<GetNotificationStatusRequest>,
    ) -> Result<Response<GetNotificationStatusResponse>, Status> {
        self.state.auth.check(request.metadata())?;
        let status = self
            .state
            .notification_status()
            .await
            .map_err(Status::internal)?;
        let channels = self.state.config.resolved().map_or(0, |config| {
            let notify = &config.notify;
            let webhooks = notify.webhook.iter().filter(|rule| rule.enabled).count();
            let telegram = notify.telegram.iter().filter(|rule| rule.enabled).count();
            webhooks + telegram + usize::from(notify.smtp.enabled)
        });
        Ok(Response::new(GetNotificationStatusResponse {
            pending: status.pending,
            dead: status.dead,
            channels: u32::try_from(channels).unwrap_or(u32::MAX),
            last_error: status.last_error,
        }))
    }

    async fn get_disks(
        &self,
        request: Request<GetDisksRequest>,
    ) -> Result<Response<GetDisksResponse>, Status> {
        self.state.auth.check(request.metadata())?;
        let config = self
            .state
            .config
            .resolved()
            .map_err(|error| Status::internal(error.to_string()))?;
        let report = match self.state.scan_storage().await {
            Some(report) => report,
            None => self
                .state
                .storage_payload()
                .ok_or_else(|| Status::unavailable("the storage scan did not finish"))?,
        };
        // The panel offers every filesystem; the guard only consults zones.
        let min_free = config.diskguard.min_free_bytes;
        let report = tokio::task::spawn_blocking(move || {
            let mut report = report;
            let mounts = crate::diskguard::mount_table();
            crate::diskguard::include_unzoned(
                &mut report,
                &mounts,
                min_free,
                crate::diskguard::disk_stat,
            );
            report
        })
        .await
        .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(GetDisksResponse {
            disks: report
                .disks
                .iter()
                .map(|disk| ProtoDisk {
                    mount: disk.mount.display().to_string(),
                    device: disk.device.clone(),
                    fs: disk.fstype.clone(),
                    total_bytes: disk.total,
                    free_bytes: disk.free,
                    used_bytes: disk.used,
                    low: disk.low,
                    torrents: u32::try_from(disk.torrents).unwrap_or(u32::MAX),
                    labels: disk.labels.clone(),
                    zones: disk
                        .zones
                        .iter()
                        .map(|zone| ProtoDiskZone {
                            path: zone.path.display().to_string(),
                            label: zone.label.clone().unwrap_or_default(),
                            staging: zone.staging,
                            enabled: zone.enabled,
                        })
                        .collect(),
                })
                .collect(),
            unknown: report
                .unknown
                .iter()
                .map(|path| path.display().to_string())
                .collect(),
            total_free_bytes: report.total_free(),
            min_free_bytes: config.diskguard.min_free_bytes,
            margin_bytes: config.diskguard.margin_bytes,
            enabled: config.diskguard.enabled,
            download_dir: config.download_dir.display().to_string(),
        }))
    }

    async fn send_test_notification(
        &self,
        request: Request<SendTestNotificationRequest>,
    ) -> Result<Response<SendTestNotificationResponse>, Status> {
        self.state.auth.check_write(request.metadata())?;
        let queued = self
            .state
            .send_test_notification()
            .await
            .map_err(Status::internal)?;
        Ok(Response::new(SendTestNotificationResponse { queued }))
    }

    async fn clear_dead_deliveries(
        &self,
        request: Request<ClearDeadDeliveriesRequest>,
    ) -> Result<Response<ClearDeadDeliveriesResponse>, Status> {
        self.state.auth.check_write(request.metadata())?;
        let cleared = self
            .state
            .clear_dead_deliveries()
            .await
            .map_err(Status::internal)?;
        Ok(Response::new(ClearDeadDeliveriesResponse { cleared }))
    }

    async fn search_torrents(
        &self,
        request: Request<SearchTorrentsRequest>,
    ) -> Result<Response<SearchTorrentsResponse>, Status> {
        self.state.auth.check(request.metadata())?;
        let request = request.into_inner();
        let query = request.query.trim().to_owned();
        if query.is_empty() {
            return Err(Status::invalid_argument("the query must not be empty"));
        }
        let limit = request.limit.clamp(1, 20);
        let (hits, errors) = tokio::task::spawn_blocking(move || {
            let providers = crate::search::providers();
            crate::search::search_all(&providers, &query, limit)
        })
        .await
        .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(SearchTorrentsResponse {
            hits: hits
                .into_iter()
                .map(|hit| ProtoSearchHit {
                    provider: hit.provider,
                    title: hit.title,
                    size_bytes: hit.size_bytes,
                    seeds: hit.seeds,
                    peers: hit.peers,
                    magnet: hit.magnet,
                    torrent_url: hit.torrent_url,
                    details_url: hit.details_url,
                })
                .collect(),
            errors,
        }))
    }

    async fn get_config(
        &self,
        request: Request<GetConfigRequest>,
    ) -> Result<Response<GetConfigResponse>, Status> {
        self.state.auth.check(request.metadata())?;
        let resolved = self.state.config.resolved().map_err(config_status)?;
        Ok(Response::new(GetConfigResponse {
            toml: self.state.config.toml(),
            revision: self.state.config.revision(),
            env_locked: resolved.env_locked.into_iter().collect(),
        }))
    }

    async fn set_config(
        &self,
        request: Request<SetConfigRequest>,
    ) -> Result<Response<SetConfigResponse>, Status> {
        let actor = self.state.auth.check_write(request.metadata())?;
        let request = request.into_inner();
        let revision = self
            .state
            .config
            .apply_toml(&request.toml, request.revision)
            .map_err(config_status)?;
        // The document may carry new `[[auth.user]]` entries.
        self.state.set_users(self.state.config.file().auth.users());
        let resolved = self.state.config.resolved().map_err(config_status)?;
        let settings = EngineSettings {
            download_rate_limit: resolved.session.download_rate_limit,
            upload_rate_limit: resolved.session.upload_rate_limit,
            seed_mode: resolved.session.seed_mode,
            active_downloads: resolved.session.active_downloads,
            active_seeds: resolved.session.active_seeds,
            active_limit: resolved.session.active_limit,
            listen_interfaces: resolved.network.effective_listen_interfaces(),
            outgoing_interfaces: resolved.network.outgoing_interfaces.clone(),
            default_trackers: resolved.session.default_trackers.clone(),
            proxy_type: resolved.network.proxy_type.clone(),
            proxy_host: resolved.network.proxy_host.clone(),
            proxy_port: resolved.network.proxy_port,
            proxy_username: resolved.network.proxy_username.clone(),
            proxy_password: resolved.network.proxy_password.clone(),
            proxy_peer_connections: resolved.network.proxy_peer_connections,
            encryption: resolved.network.encryption.clone(),
            upnp: resolved.network.upnp,
            natpmp: resolved.network.natpmp,
            dht: resolved.network.dht,
            pex: resolved.network.pex,
            lsd: resolved.network.lsd,
        };
        self.with_engine(move |engine| {
            engine.set_settings(settings);
            Ok(())
        })
        .await?;
        // The engine now runs the session defaults. When the scheduler is
        // active, apply the current slot again at once; otherwise a rate limit
        // set in the config would stay off until the next hour boundary.
        if resolved.scheduler.enabled {
            {
                let mut scheduler = self
                    .state
                    .scheduler
                    .lock()
                    .expect("scheduler mutex poisoned");
                scheduler.level = None;
                scheduler.applied_revision = None;
            }
            if let Err(error) = self.state.scheduler_tick(chrono::Utc::now()).await {
                self.state
                    .scheduler
                    .lock()
                    .expect("scheduler mutex poisoned")
                    .last_error = Some(error);
            }
        }
        let _ = self.state.config_watch.send(revision);
        self.state
            .audit(&actor, "config", format!("revision {revision}"));
        Ok(Response::new(SetConfigResponse { revision }))
    }

    async fn authenticate(
        &self,
        request: Request<AuthenticateRequest>,
    ) -> Result<Response<AuthenticateResponse>, Status> {
        let request = request.into_inner();
        let ttl = self.state.config.file().auth.session_ttl_secs;
        let (token, actor) = self.state.auth.login(
            request.name.trim(),
            &request.password,
            Duration::from_secs(ttl),
        )?;
        Ok(Response::new(AuthenticateResponse {
            token,
            name: actor.name,
            role: actor.role.as_str().to_owned(),
            ttl_secs: u32::try_from(ttl).unwrap_or(u32::MAX),
        }))
    }

    async fn revoke_session(
        &self,
        request: Request<RevokeSessionRequest>,
    ) -> Result<Response<RevokeSessionResponse>, Status> {
        // Knowing the token is the credential; an expired session must be
        // revocable too, so this call takes no bearer token.
        self.state.auth.logout(&request.into_inner().token);
        Ok(Response::new(RevokeSessionResponse {}))
    }

    async fn list_users(
        &self,
        request: Request<ListUsersRequest>,
    ) -> Result<Response<ListUsersResponse>, Status> {
        self.state.auth.require(request.metadata(), Role::Admin)?;
        let users = self
            .state
            .auth
            .users()
            .into_iter()
            .map(|user| UserInfo {
                name: user.name,
                role: user.role.as_str().to_owned(),
                has_token: !user.token_sha256.is_empty(),
                has_password: !user.password_hash.is_empty(),
            })
            .collect();
        Ok(Response::new(ListUsersResponse { users }))
    }

    async fn create_user(
        &self,
        request: Request<CreateUserRequest>,
    ) -> Result<Response<CreateUserResponse>, Status> {
        let actor = self.state.auth.require(request.metadata(), Role::Admin)?;
        let request = request.into_inner();
        let role = request
            .role
            .parse::<Role>()
            .map_err(Status::invalid_argument)?;
        let token = self
            .state
            .change_user(
                &actor,
                crate::users::Change::Create {
                    name: request.name.trim(),
                    role,
                    password: Some(request.password.as_str()),
                },
            )?
            .unwrap_or_default();
        Ok(Response::new(CreateUserResponse { token }))
    }

    async fn set_user_password(
        &self,
        request: Request<SetUserPasswordRequest>,
    ) -> Result<Response<SetUserPasswordResponse>, Status> {
        let actor = self.state.auth.require(request.metadata(), Role::Admin)?;
        let request = request.into_inner();
        self.state.change_user(
            &actor,
            crate::users::Change::Password {
                name: request.name.trim(),
                password: &request.password,
            },
        )?;
        Ok(Response::new(SetUserPasswordResponse {}))
    }

    async fn set_user_role(
        &self,
        request: Request<SetUserRoleRequest>,
    ) -> Result<Response<SetUserRoleResponse>, Status> {
        let actor = self.state.auth.require(request.metadata(), Role::Admin)?;
        let request = request.into_inner();
        let role = request
            .role
            .parse::<Role>()
            .map_err(Status::invalid_argument)?;
        self.state.change_user(
            &actor,
            crate::users::Change::Role {
                name: request.name.trim(),
                role,
            },
        )?;
        Ok(Response::new(SetUserRoleResponse {}))
    }

    async fn rotate_user_token(
        &self,
        request: Request<RotateUserTokenRequest>,
    ) -> Result<Response<RotateUserTokenResponse>, Status> {
        let actor = self.state.auth.require(request.metadata(), Role::Admin)?;
        let token = self
            .state
            .change_user(
                &actor,
                crate::users::Change::Token {
                    name: request.into_inner().name.trim(),
                },
            )?
            .unwrap_or_default();
        Ok(Response::new(RotateUserTokenResponse { token }))
    }

    async fn delete_user(
        &self,
        request: Request<DeleteUserRequest>,
    ) -> Result<Response<DeleteUserResponse>, Status> {
        let actor = self.state.auth.require(request.metadata(), Role::Admin)?;
        self.state.change_user(
            &actor,
            crate::users::Change::Delete {
                name: request.into_inner().name.trim(),
            },
        )?;
        Ok(Response::new(DeleteUserResponse {}))
    }

    async fn list_audit(
        &self,
        request: Request<ListAuditRequest>,
    ) -> Result<Response<ListAuditResponse>, Status> {
        self.state
            .auth
            .require(request.metadata(), Role::Operator)?;
        let limit = match request.into_inner().limit {
            0 => 50,
            limit => usize::try_from(limit).unwrap_or(50).min(500),
        };
        let entries = {
            let store = self.state.store.lock().expect("store mutex poisoned");
            crate::audit::list(&**store, limit)
        }
        .into_iter()
        .map(|entry| AuditEntry {
            at_unix: entry.at_unix,
            actor: entry.actor,
            role: entry.role,
            action: entry.action,
            target: entry.target,
        })
        .collect();
        Ok(Response::new(ListAuditResponse { entries }))
    }

    async fn list_events(
        &self,
        request: Request<ListEventsRequest>,
    ) -> Result<Response<ListEventsResponse>, Status> {
        self.state
            .auth
            .require(request.metadata(), Role::Operator)?;
        let request = request.into_inner();
        let limit = match request.limit {
            0 => 200,
            limit => usize::try_from(limit).unwrap_or(200).min(2_000),
        };
        let events = {
            let store = self.state.store.lock().expect("store mutex poisoned");
            if request.torrent_id != 0 {
                crate::eventlog::list_torrent(&**store, request.torrent_id, limit)
            } else if request.kind.trim().is_empty() {
                crate::eventlog::list(&**store, limit)
            } else {
                crate::eventlog::list_kind(&**store, &request.kind, limit)
            }
        }
        .into_iter()
        .map(|entry| EventEntry {
            seq: entry.seq,
            at_unix: entry.at_unix,
            kind: entry.kind,
            torrent_id: entry.torrent_id,
            name: entry.name,
            from: entry.from,
            to: entry.to,
            detail: entry.detail,
        })
        .collect();
        Ok(Response::new(ListEventsResponse { events }))
    }

    type WatchStream = Pin<Box<dyn Stream<Item = Result<WatchResponse, Status>> + Send + 'static>>;
    type StreamFileStream =
        Pin<Box<dyn Stream<Item = Result<StreamFileChunk, Status>> + Send + 'static>>;
    async fn watch(
        &self,
        request: Request<WatchRequest>,
    ) -> Result<Response<Self::WatchStream>, Status> {
        self.state.auth.check(request.metadata())?;
        let torrents =
            BroadcastStream::new(self.state.watch.subscribe()).filter_map(|item| match item {
                Ok(event) => Some(Ok(to_proto_watch(event))),
                Err(error) => Some(Err(Status::resource_exhausted(error.to_string()))),
            });
        let configs = BroadcastStream::new(self.state.config_watch.subscribe()).filter_map(
            |item| match item {
                Ok(revision) => Some(Ok(WatchResponse {
                    event: Some(WatchEvent::ConfigChanged(ConfigChanged { revision })),
                })),
                Err(error) => Some(Err(Status::resource_exhausted(error.to_string()))),
            },
        );
        Ok(Response::new(Box::pin(torrents.merge(configs))))
    }

    async fn stream_file(
        &self,
        request: Request<StreamFileRequest>,
    ) -> Result<Response<Self::StreamFileStream>, Status> {
        self.state.auth.check(request.metadata())?;
        let request = request.into_inner();
        let (id, index) = (request.id, request.index as usize);
        let engine = Arc::clone(&self.state.engine);
        // Resolve the path before the stream starts, so a missing file or an
        // out-of-range index is a plain gRPC error instead of a broken body.
        let (path, size) = tokio::task::spawn_blocking(move || {
            let mut engine = engine
                .lock()
                .map_err(|_| Status::internal("engine mutex poisoned"))?;
            let status = engine.status(id).map_err(engine_status)?;
            let files = engine.files(id).map_err(engine_status)?;
            let file = files.get(index).ok_or_else(|| {
                Status::out_of_range(format!("file index {index} is out of range"))
            })?;
            Ok::<_, Status>((status.save_path.join(&file.path), file.size))
        })
        .await
        .map_err(|error| Status::internal(error.to_string()))??;

        if request.offset > size {
            return Err(Status::out_of_range(format!(
                "offset {} is past the file size {size}",
                request.offset
            )));
        }
        // A missing payload is not an error yet: the torrent may not have the
        // piece on disk, and the caller sees an empty body for that window.
        let file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Response::new(Box::pin(tokio_stream::empty())));
            }
            Err(error) => {
                return Err(Status::internal(format!("{}: {error}", path.display())));
            }
        };
        let end = if request.length == 0 {
            size
        } else {
            request.offset.saturating_add(request.length).min(size)
        };
        let (sender, receiver) = tokio::sync::mpsc::channel(4);
        tokio::spawn(async move {
            let mut file = file;
            let mut position = request.offset;
            while position < end {
                let take = (end - position).min(STREAM_CHUNK) as usize;
                let read = tokio::task::spawn_blocking(move || {
                    let mut file = file;
                    file.seek(std::io::SeekFrom::Start(position))?;
                    let mut buffer = vec![0u8; take];
                    let mut filled = 0;
                    while filled < take {
                        match std::io::Read::read(&mut file, &mut buffer[filled..]) {
                            Ok(0) => break,
                            Ok(count) => filled += count,
                            Err(error) => return Err(error),
                        }
                    }
                    buffer.truncate(filled);
                    Ok::<_, std::io::Error>((file, buffer))
                })
                .await;
                let (returned, data) = match read {
                    Ok(Ok(read)) => read,
                    Ok(Err(error)) => {
                        let _ = sender.send(Err(Status::internal(error.to_string()))).await;
                        return;
                    }
                    Err(error) => {
                        let _ = sender.send(Err(Status::internal(error.to_string()))).await;
                        return;
                    }
                };
                file = returned;
                if data.is_empty() {
                    // The payload is shorter than the metainfo says (still
                    // downloading): end the window instead of sending zeros.
                    return;
                }
                position += data.len() as u64;
                if sender.send(Ok(StreamFileChunk { data })).await.is_err() {
                    return;
                }
            }
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(receiver))))
    }
}

/// Starts the TLS gRPC server on an already-bound listener.
impl AppState {
    /// Reloads the configured blocklist sources into the session filter.
    ///
    /// Returns the per-source failures; a bad line is a warning, a missing
    /// source is an error, and either leaves the previous filter in place
    /// (libtorrent only sees a new filter when the load produced ranges).
    pub async fn refresh_blocklist(&self) -> Vec<String> {
        let sources = match self.config.resolved() {
            Ok(config) => config.network.blocklist.clone(),
            Err(error) => return vec![error.to_string()],
        };
        let mut errors = Vec::new();
        let mut ranges = Vec::new();
        for source in &sources {
            match crate::blocklist::load_source(source).await {
                Ok(text) => {
                    let (mut parsed, warnings) = crate::blocklist::parse(&text);
                    errors.extend(
                        warnings
                            .into_iter()
                            .take(5)
                            .map(|warning| format!("{source}: {warning}")),
                    );
                    ranges.append(&mut parsed);
                }
                Err(error) => errors.push(error),
            }
        }
        ranges.sort_unstable();
        ranges.dedup();
        let pairs: Vec<(u32, u32)> = ranges
            .iter()
            .map(|range| (range.start, range.end))
            .collect();
        let engine = Arc::clone(&self.engine);
        let applied = tokio::task::spawn_blocking(move || {
            let mut engine = engine.lock().expect("engine mutex poisoned");
            engine.set_ip_filter(&pairs)
        })
        .await;
        let mut status = self.blocklist.lock().expect("blocklist mutex poisoned");
        match applied {
            Ok(Ok(())) => {
                status.ranges = u32::try_from(ranges.len()).unwrap_or(u32::MAX);
                status.refreshed_unix = chrono::Utc::now().timestamp();
                status.error = if errors.is_empty() {
                    None
                } else {
                    Some(errors.join("; "))
                };
            }
            Ok(Err(error)) => status.error = Some(error.to_string()),
            Err(error) => status.error = Some(error.to_string()),
        }
        errors
    }
}

pub async fn serve(
    listener: TcpListener,
    state: Arc<AppState>,
    tls: &TlsMaterial,
) -> Result<(), tonic::transport::Error> {
    let _engine_watcher = spawn_engine_watcher(Arc::clone(&state));
    // The IP filter has to exist before peers connect, so the first load is
    // synchronous with the start.
    let _ = state.refresh_blocklist().await;
    crate::blocklist::spawn_refresh(Arc::clone(&state));
    crate::autoadd::spawn_autoadd(Arc::clone(&state));
    crate::hooks::spawn_hook_runner(Arc::clone(&state));
    crate::scheduler::spawn_scheduler(Arc::clone(&state));
    crate::automation::ratio::spawn_ratio(Arc::clone(&state));
    crate::netbind::spawn_netbind(Arc::clone(&state));
    crate::rss_service::spawn_rss(Arc::clone(&state));
    tokio::spawn(crate::compat::qbittorrent::serve(Arc::clone(&state)));
    if let Ok(config) = state.config.resolved() {
        if config.metrics.enabled {
            let listen = config.metrics.listen.clone();
            let token = (!config.metrics.token.is_empty()).then(|| config.metrics.token.clone());
            tokio::spawn(crate::metrics::serve(listen, token, Arc::clone(&state)));
        }
    }
    crate::notify::spawn_notifier(Arc::clone(&state));
    crate::diskguard::moves::spawn_move_retry(Arc::clone(&state));
    crate::diskguard::guard::spawn_disk_guard(Arc::clone(&state));
    let tls_config = ServerTlsConfig::new().identity(Identity::from_pem(
        tls.cert_pem.as_bytes(),
        tls.key_pem.as_bytes(),
    ));
    Server::builder()
        .tls_config(tls_config)?
        .add_service(FerrentServer::new(FerrentService::new(state)))
        .serve_with_incoming(TcpListenerStream::new(listener))
        .await
}

/// Journals `Finished`/`Error` events and moves finished torrents to their
/// label's `move_completed_path`.
pub fn spawn_engine_watcher(state: Arc<AppState>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut events = state.watch.subscribe();
        loop {
            match events.recv().await {
                Ok(EngineEvent::Finished { id }) => {
                    if let Some(status) = state.mirror.get(id) {
                        let event = crate::events::NewEvent::new(
                            crate::events::EventKind::Finished,
                            id,
                            status.name.clone(),
                        )
                        .with_path(status.save_path.display().to_string())
                        .with_infohash(status.infohash.clone());
                        if let Err(error) = state.publish_event(event).await {
                            eprintln!("hook journal: {error}");
                        }
                    }
                    state.handle_finished_move(id).await;
                }
                Ok(EngineEvent::StateChanged {
                    id,
                    state: EngineState::Error(message),
                }) => {
                    let name = state
                        .mirror
                        .get(id)
                        .map(|status| status.name.clone())
                        .unwrap_or_default();
                    let event =
                        crate::events::NewEvent::new(crate::events::EventKind::Error, id, name)
                            .with_error(Some(message));
                    if let Err(error) = state.publish_event(event).await {
                        eprintln!("hook journal: {error}");
                    }
                }
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    eprintln!("engine watcher lagged by {skipped} events");
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    })
}

/// Rejects announce URLs no tracker could ever answer.
fn announce_url(raw: &str) -> Result<String, Status> {
    let url = raw.trim().to_owned();
    let host = ["http://", "https://", "udp://", "ws://"]
        .iter()
        .find_map(|scheme| url.strip_prefix(scheme));
    match host {
        Some(host) if !host.is_empty() && !host.starts_with('/') => Ok(url),
        _ => Err(Status::invalid_argument(format!(
            "the tracker URL must be http(s), udp or ws with a host: {url:?}"
        ))),
    }
}

/// Web seeds are HTTP(S) mirrors; anything else libtorrent ignores.
fn web_seed_url(raw: &str) -> Result<String, Status> {
    let url = raw.trim().to_owned();
    let host = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"));
    match host {
        Some(host) if !host.is_empty() && !host.starts_with('/') => Ok(url),
        _ => Err(Status::invalid_argument(format!(
            "a web seed must be an http(s) URL with a host: {url:?}"
        ))),
    }
}

/// Whether the configured listen endpoint accepts a TCP connection.
///
/// The session reports the port it bound; this probe adds the endpoint check
/// behind "test port". A wildcard bind is probed on loopback because the
/// daemon owns every address, and an interface name (e.g. `wg0`) falls back to
/// loopback too.
async fn probe_endpoint(interfaces: &str, port: u16) -> bool {
    if port == 0 {
        return false;
    }
    let first = interfaces.split(',').next().unwrap_or_default();
    let host = endpoint_host(first).unwrap_or_else(|| "127.0.0.1".to_owned());
    matches!(
        tokio::time::timeout(
            Duration::from_millis(700),
            tokio::net::TcpStream::connect((host.as_str(), port)),
        )
        .await,
        Ok(Ok(_))
    )
}

/// The host part of one `listen_interfaces` entry.
///
/// `None` means "wildcard or unusable", which the caller probes on loopback.
fn endpoint_host(entry: &str) -> Option<String> {
    let (host, _) = entry.rsplit_once(':')?;
    let host = host.trim().trim_matches(['[', ']']);
    match host {
        "" | "0.0.0.0" | "::" => None,
        other => other
            .parse::<std::net::IpAddr>()
            .ok()
            .map(|ip| ip.to_string()),
    }
}

fn engine_status(error: EngineError) -> Status {
    match &error {
        EngineError::AlreadyExists { .. } => Status::already_exists(error.to_string()),
        EngineError::NotFound { .. } => Status::not_found(error.to_string()),
        EngineError::InvalidTransition { .. } => Status::failed_precondition(error.to_string()),
        EngineError::Rejected { .. } => Status::invalid_argument(error.to_string()),
    }
}

fn config_status(error: ConfigError) -> Status {
    match &error {
        ConfigError::RevisionConflict { .. } => Status::aborted(error.to_string()),
        ConfigError::Parse { .. } | ConfigError::Invalid(_) => {
            Status::invalid_argument(error.to_string())
        }
        ConfigError::Io { .. } => Status::internal(error.to_string()),
    }
}

/// Pauses a torrent and makes sure the engine agrees.
///
/// libtorrent applies the paused flag asynchronously and the add path sets
/// `auto_managed`, so a pause issued right after an add or a restore can be
/// lost: the pause authority then says "paused" while the torrent keeps
/// running, and every later pause used to be a no-op. Verify the engine status
/// and retry a few times before giving up.
pub fn pause_settled(engine: &mut dyn TorrentEngine, id: TorrentId) -> Result<(), EngineError> {
    // The session applies a flag change on its next tick, and an auto-managed
    // torrent can be resumed by the queue in between, so one call is not
    // enough: keep asking for up to a second.
    for _ in 0..10u64 {
        engine.pause(id)?;
        if engine.status(id)?.state == EngineState::Paused {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Ok(())
}

/// Resolves a client-supplied save path against the daemon download directory.
///
/// An empty path means "the daemon default". Relative paths are anchored to
/// that directory so the result never depends on the daemon's working
/// directory.
pub(crate) fn resolve_save_path(download_dir: &Path, requested: &str) -> PathBuf {
    let requested = requested.trim();
    if requested.is_empty() {
        return download_dir.to_path_buf();
    }
    let path = Path::new(requested);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        download_dir.join(path)
    }
}

fn to_proto_state(state: &EngineState) -> TorrentState {
    match state {
        EngineState::Queued => TorrentState::Queued,
        EngineState::Checking => TorrentState::Checking,
        EngineState::Downloading => TorrentState::Downloading,
        EngineState::Seeding => TorrentState::Seeding,
        EngineState::Paused => TorrentState::Paused,
        EngineState::Moving => TorrentState::Moving,
        EngineState::Error(_) => TorrentState::Error,
    }
}

fn to_proto_torrent(status: TorrentStatus) -> Torrent {
    let error = if let EngineState::Error(message) = &status.state {
        message.clone()
    } else {
        String::new()
    };
    Torrent {
        id: status.id,
        infohash: status.infohash,
        name: status.name,
        save_path: status.save_path.to_string_lossy().into_owned(),
        total_bytes: status.total_bytes,
        state: to_proto_state(&status.state) as i32,
        progress: status.progress,
        download_rate: status.download_rate,
        upload_rate: status.upload_rate,
        seeds: status.seeds,
        peers: status.peers,
        eta_seconds: status.eta_seconds,
        error,
        queue_position: status.queue_position,
        pause_reasons: 0,
        label: String::new(),
        sequential: status.sequential,
        super_seeding: status.super_seeding,
        first_piece: status.first_piece,
        last_piece: status.last_piece,
    }
}

fn to_proto_watch(event: EngineEvent) -> WatchResponse {
    let event = match event {
        EngineEvent::Added(status) => WatchEvent::Added(to_proto_torrent(status)),
        EngineEvent::StateChanged { id, state } => WatchEvent::StateChanged(StateChanged {
            id,
            state: to_proto_state(&state) as i32,
        }),
        EngineEvent::Progress {
            id,
            progress,
            download_rate,
            upload_rate,
            queue_position,
            ..
        } => WatchEvent::Progress(Progress {
            id,
            progress,
            download_rate,
            upload_rate,
            queue_position,
        }),
        EngineEvent::Removed { id } => WatchEvent::Removed(Removed { id }),
        EngineEvent::Finished { id } => WatchEvent::Finished(TorrentFinished { id }),
    };
    WatchResponse { event: Some(event) }
}

fn label_to_proto(label: &DomainLabel) -> ProtoLabel {
    ProtoLabel {
        name: label.name.clone(),
        color: label.color.clone(),
        move_completed_path: label
            .move_completed_path
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default(),
        download_rate_limit: label.download_rate_limit,
        upload_rate_limit: label.upload_rate_limit,
        connections_limit: label.connections_limit,
        upload_slots_limit: label.upload_slots_limit,
        match_trackers: label.match_trackers.clone(),
        match_name: label.match_name.clone().unwrap_or_default(),
    }
}

fn label_from_proto(label: ProtoLabel) -> Result<DomainLabel, Status> {
    let move_completed_path = label.move_completed_path.trim();
    let match_name = label.match_name.trim();
    let label = DomainLabel {
        name: DomainLabel::normalize_name(&label.name),
        color: label.color.trim().to_owned(),
        move_completed_path: (!move_completed_path.is_empty())
            .then(|| PathBuf::from(move_completed_path)),
        download_rate_limit: label.download_rate_limit,
        upload_rate_limit: label.upload_rate_limit,
        connections_limit: label.connections_limit,
        upload_slots_limit: label.upload_slots_limit,
        match_trackers: label.match_trackers,
        match_name: (!match_name.is_empty()).then(|| match_name.to_owned()),
    };
    label.validate().map_err(Status::invalid_argument)?;
    Ok(label)
}

fn sort_from_proto(value: i32) -> TorrentSort {
    match SortField::try_from(value).unwrap_or(SortField::Unspecified) {
        SortField::Name => TorrentSort::Name,
        SortField::Progress => TorrentSort::Progress,
        SortField::DownloadRate => TorrentSort::DownloadRate,
        SortField::UploadRate => TorrentSort::UploadRate,
        SortField::Queue => TorrentSort::Queue,
        SortField::Label => TorrentSort::Label,
        SortField::IdPure => TorrentSort::IdPure,
        SortField::Id | SortField::Unspecified => TorrentSort::Id,
    }
}

fn direction_from_proto(value: i32) -> ferrent_engine::QueueDirection {
    match ProtoQueueDirection::try_from(value).unwrap_or(ProtoQueueDirection::Unspecified) {
        ProtoQueueDirection::Down => ferrent_engine::QueueDirection::Down,
        ProtoQueueDirection::Up | ProtoQueueDirection::Unspecified => {
            ferrent_engine::QueueDirection::Up
        }
    }
}

/// Spawns the mirror task for a freshly constructed engine.
pub fn spawn_mirror(
    mirror: Arc<StateMirror>,
    events: broadcast::Receiver<EngineEvent>,
    watch: broadcast::Sender<EngineEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run_mirror(mirror, events, watch))
}

fn import_report(
    source: &str,
    state_dir: &str,
    config_dir: &str,
    options: &std::collections::HashMap<String, String>,
) -> Result<ferrent_import::Report, Status> {
    // The legacy fields win, and anything else the client sends (url, user,
    // api_key, ...) rides along in the options map, so a new source is a new
    // adapter rather than a new RPC field.
    let mut options: std::collections::BTreeMap<String, String> = options
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    if !state_dir.trim().is_empty() {
        options.insert("state_dir".to_owned(), state_dir.to_owned());
    }
    if !config_dir.trim().is_empty() {
        options.insert("config_dir".to_owned(), config_dir.to_owned());
    }
    let source =
        ferrent_import::build_source(source, &options).map_err(Status::invalid_argument)?;
    source.scan().map_err(Status::invalid_argument)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use ferrent_engine::{AddTorrent, MockEngine, TorrentEngine, TorrentSource};
    use tokio::sync::broadcast;

    use super::*;
    use crate::config::ConfigStore;
    use crate::control::{PauseReason, TorrentControl};
    use crate::labels::{Label, LabelState};
    use crate::state::StateMirror;
    use crate::store::MemoryStore;

    #[test]
    fn pause_settled_leaves_the_torrent_paused_and_is_idempotent() {
        let mut engine = MockEngine::new();
        let id = engine
            .add_torrent(AddTorrent {
                name: "probe".into(),
                total_bytes: 0,
                source: TorrentSource::Magnet("magnet:?xt=urn:btih:00".into()),
                save_path: PathBuf::from("/tmp"),
                resume_data: None,
            })
            .expect("add");

        pause_settled(&mut engine, id).expect("pause");
        assert_eq!(
            engine.status(id).expect("status").state,
            EngineState::Paused
        );
        // A repeat pause must reach the engine again, not short-circuit on the
        // pause authority (that was the FERRENT-81 no-op).
        pause_settled(&mut engine, id).expect("second pause");
        assert_eq!(
            engine.status(id).expect("status").state,
            EngineState::Paused
        );
    }

    #[test]
    fn empty_save_path_uses_the_daemon_default() {
        let dir = std::path::Path::new("/srv/downloads");
        assert_eq!(resolve_save_path(dir, ""), dir.to_path_buf());
        assert_eq!(resolve_save_path(dir, "   "), dir.to_path_buf());
    }

    #[test]
    fn relative_save_path_is_anchored_to_the_download_dir() {
        let dir = std::path::Path::new("/srv/downloads");
        assert_eq!(
            resolve_save_path(dir, "movies"),
            std::path::PathBuf::from("/srv/downloads/movies")
        );
    }

    #[test]
    fn absolute_save_path_is_kept() {
        let dir = std::path::Path::new("/srv/downloads");
        assert_eq!(
            resolve_save_path(dir, "/mnt/other"),
            std::path::PathBuf::from("/mnt/other")
        );
    }

    fn authorized<T>(message: T) -> Request<T> {
        with_token(message, "token")
    }

    fn with_token<T>(message: T, token: &str) -> Request<T> {
        let mut request = Request::new(message);
        request.metadata_mut().insert(
            "authorization",
            format!("Bearer {token}").parse().expect("metadata"),
        );
        request
    }

    #[tokio::test]
    async fn a_stored_metainfo_is_exported_and_a_magnet_placeholder_reports_early() {
        let (watch, _) = broadcast::channel(8);
        let state = Arc::new(AppState::new(
            Box::new(MockEngine::new()),
            Arc::new(StateMirror::new()),
            watch,
            Box::new(MemoryStore::new()),
            ConfigStore::default(),
            TorrentControl::default(),
            LabelState::default(),
            "token",
            PathBuf::from("."),
        ));
        let service = FerrentService::new(Arc::clone(&state));
        {
            let mut store = state.store.lock().expect("store mutex poisoned");
            crate::persist::save_metainfo(&mut **store, 7, b"d4:infod4:name1:xee")
                .expect("metainfo");
            crate::persist::save_display_name(&mut **store, 7, Some("renamed"))
                .expect("display name");
            crate::persist::save_metainfo(&mut **store, 8, b"magnet:?xt=urn:btih:00")
                .expect("magnet placeholder");
        }

        let exported = service
            .get_torrent_metainfo(authorized(GetTorrentMetainfoRequest { id: 7 }))
            .await
            .expect("export the stored blob")
            .into_inner();
        assert_eq!(exported.metainfo, b"d4:infod4:name1:xee");
        assert_eq!(exported.name, "renamed");

        // The magnet slot still holds the URI; saving it would write a text file.
        let early = service
            .get_torrent_metainfo(authorized(GetTorrentMetainfoRequest { id: 8 }))
            .await
            .expect_err("metadata has not arrived");
        assert_eq!(early.code(), tonic::Code::FailedPrecondition);

        let missing = service
            .get_torrent_metainfo(authorized(GetTorrentMetainfoRequest { id: 9 }))
            .await
            .expect_err("no record");
        assert_eq!(missing.code(), tonic::Code::NotFound);
    }

    #[tokio::test]
    async fn a_viewer_reads_but_cannot_write_and_users_round_trip() {
        let (watch, _) = broadcast::channel(8);
        let state = Arc::new(AppState::new(
            Box::new(MockEngine::new()),
            Arc::new(StateMirror::new()),
            watch,
            Box::new(MemoryStore::new()),
            ConfigStore::default(),
            TorrentControl::default(),
            LabelState::default(),
            "token",
            PathBuf::from("."),
        ));
        let service = FerrentService::new(Arc::clone(&state));

        let issued = service
            .create_user(authorized(CreateUserRequest {
                name: "phone".to_owned(),
                role: "viewer".to_owned(),
                password: "hunter2".to_owned(),
            }))
            .await
            .expect("create")
            .into_inner()
            .token;
        assert_eq!(state.auth.users()[0].name, "phone");

        // Reads pass, writes and user management do not.
        service
            .get_status(with_token(GetStatusRequest {}, &issued))
            .await
            .expect("a viewer may read");
        let denied = service
            .pause_torrent(with_token(PauseTorrentRequest { id: 1 }, &issued))
            .await
            .expect_err("a viewer may not pause");
        assert_eq!(denied.code(), tonic::Code::PermissionDenied);
        assert!(
            service
                .list_users(with_token(ListUsersRequest {}, &issued))
                .await
                .is_err()
        );

        let users = service
            .list_users(authorized(ListUsersRequest {}))
            .await
            .expect("admin lists")
            .into_inner()
            .users;
        assert_eq!(users.len(), 1);
        assert_eq!(users[0].role, "viewer");
        assert!(users[0].has_token && users[0].has_password);

        // Password login issues a session token with the same role.
        let login = service
            .authenticate(Request::new(AuthenticateRequest {
                name: "phone".to_owned(),
                password: "hunter2".to_owned(),
            }))
            .await
            .expect("login")
            .into_inner();
        assert_eq!(login.role, "viewer");
        service
            .get_status(with_token(GetStatusRequest {}, &login.token))
            .await
            .expect("session works");
        service
            .revoke_session(Request::new(RevokeSessionRequest {
                token: login.token.clone(),
            }))
            .await
            .expect("revoke");
        assert!(
            service
                .get_status(with_token(GetStatusRequest {}, &login.token))
                .await
                .is_err(),
            "a revoked session is dead"
        );

        // The user changes land in the audit ring with the actor's name.
        let audit = service
            .list_audit(authorized(ListAuditRequest { limit: 10 }))
            .await
            .expect("audit")
            .into_inner()
            .entries;
        assert!(
            audit
                .iter()
                .any(|entry| entry.action == "user add" && entry.target == "phone"),
            "{audit:?}"
        );

        service
            .delete_user(authorized(DeleteUserRequest {
                name: "phone".to_owned(),
            }))
            .await
            .expect("delete");
        assert!(state.auth.users().is_empty());
        assert!(
            service
                .get_status(with_token(GetStatusRequest {}, &issued))
                .await
                .is_err(),
            "the deleted user's token is dead"
        );
    }

    #[tokio::test]
    async fn auto_add_status_and_scan_over_rpc() {
        let base = std::env::temp_dir().join(format!("ferrent-rpc-autoadd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let watch = base.join("watch");
        std::fs::create_dir_all(&watch).expect("watch dir");
        let config = ConfigStore::default();
        config
            .apply_toml(
                &format!(
                    "[[autoadd]]\npath = {:?}\nlabel = \"movies\"\n\n[session]\nadd_paused = true\n",
                    watch.display().to_string()
                ),
                0,
            )
            .expect("config");

        let mut labels = LabelState::default();
        labels
            .upsert(Label {
                name: "movies".to_owned(),
                ..Label::default()
            })
            .expect("label");
        let (send, _) = broadcast::channel(8);
        let state = Arc::new(AppState::new(
            Box::new(MockEngine::new()),
            Arc::new(StateMirror::new()),
            send,
            Box::new(MemoryStore::new()),
            config,
            TorrentControl::default(),
            labels,
            "token",
            base.clone(),
        ));
        let service = FerrentService::new(Arc::clone(&state));

        let status = service
            .get_auto_add_status(authorized(GetAutoAddStatusRequest {}))
            .await
            .expect("status")
            .into_inner();
        assert_eq!(status.dirs.len(), 1);
        assert_eq!(status.dirs[0].path, watch.display().to_string());
        assert_eq!(status.dirs[0].label, "movies");
        assert_eq!(status.dirs[0].added, 0);

        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"d4:infod6:lengthi7e4:name4:showee");
        std::fs::write(watch.join("a.torrent"), bytes).expect("write");
        let totals = service
            .scan_auto_add(authorized(ScanAutoAddRequest {
                path: String::new(),
            }))
            .await
            .expect("scan")
            .into_inner();
        assert_eq!(totals.added, 1, "{totals:?}");
        let (added_id, engine_state) = {
            let engine = state.engine.lock().expect("engine mutex poisoned");
            let status = engine.list().into_iter().next().expect("torrent");
            (status.id, status.state)
        };
        assert_eq!(
            engine_state,
            ferrent_engine::TorrentState::Paused,
            "a watch dir without add_paused inherits [session] add_paused"
        );
        assert!(
            state
                .control
                .lock()
                .expect("pause control mutex poisoned")
                .is_paused(added_id),
            "the inherited pause is recorded as a user pause"
        );
        state.mirror.publish();
        assert_eq!(
            state.mirror.get(added_id).expect("mirrored").state,
            ferrent_engine::TorrentState::Paused,
            "the table must follow the engine into the paused state"
        );

        let status = service
            .get_auto_add_status(authorized(GetAutoAddStatusRequest {}))
            .await
            .expect("status")
            .into_inner();
        assert_eq!(status.dirs[0].added, 1);
        assert!(status.dirs[0].last_scan_unix > 0);
        assert!(status.dirs[0].last_error.is_empty());

        let missing = service
            .scan_auto_add(authorized(ScanAutoAddRequest {
                path: "/nope".to_owned(),
            }))
            .await;
        assert_eq!(
            missing.expect_err("not found").code(),
            tonic::Code::NotFound
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn label_mover_moves_a_finished_torrent() {
        let mut engine = MockEngine::new();
        let id = engine
            .add_torrent(AddTorrent {
                name: "movie".to_owned(),
                total_bytes: 1,
                source: TorrentSource::Magnet("magnet:?xt=urn:btih:movie".to_owned()),
                save_path: PathBuf::from("/tmp/source"),
                resume_data: None,
            })
            .expect("add");
        let mut labels = LabelState::default();
        let target = PathBuf::from("/tmp/target");
        labels
            .upsert(Label {
                name: "movies".to_owned(),
                move_completed_path: Some(target.clone()),
                ..Label::default()
            })
            .expect("label");
        labels
            .assign(id, Some("movies".to_owned()))
            .expect("assign");
        let (watch, _) = broadcast::channel(8);
        let state = Arc::new(AppState::new(
            Box::new(engine),
            Arc::new(StateMirror::new()),
            watch,
            Box::new(MemoryStore::new()),
            ConfigStore::default(),
            TorrentControl::default(),
            labels,
            "token",
            PathBuf::from("."),
        ));
        let _watcher = spawn_engine_watcher(Arc::clone(&state));
        tokio::time::sleep(Duration::from_millis(50)).await;
        state
            .watch
            .send(EngineEvent::Finished { id })
            .expect("finished event");

        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        loop {
            let status = state
                .engine
                .lock()
                .expect("engine")
                .status(id)
                .expect("status");
            if status.save_path == target {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "label mover did not move the payload: {status:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn bulk_reasons_pause_and_resume_through_the_engine() {
        let mut engine = MockEngine::new();
        let id = engine
            .add_torrent(AddTorrent {
                name: "bulk".to_owned(),
                total_bytes: 1,
                source: TorrentSource::Magnet("magnet:?xt=urn:btih:bulk".to_owned()),
                save_path: PathBuf::from("/tmp"),
                resume_data: None,
            })
            .expect("add");
        let (watch, _) = broadcast::channel(8);
        let state = AppState::new(
            Box::new(engine),
            Arc::new(StateMirror::new()),
            watch,
            Box::new(MemoryStore::new()),
            ConfigStore::default(),
            TorrentControl::default(),
            LabelState::default(),
            "token",
            PathBuf::from("."),
        );

        assert_eq!(
            state
                .set_pause_reason(&[id], PauseReason::Scheduler, true)
                .await
                .expect("pause"),
            1
        );
        assert_eq!(
            state
                .engine
                .lock()
                .expect("engine")
                .status(id)
                .expect("status")
                .state,
            EngineState::Paused
        );

        assert_eq!(
            state
                .set_pause_reason(&[id], PauseReason::Scheduler, false)
                .await
                .expect("resume"),
            1
        );
        assert_ne!(
            state
                .engine
                .lock()
                .expect("engine")
                .status(id)
                .expect("status")
                .state,
            EngineState::Paused
        );
    }

    #[tokio::test]
    async fn resume_repairs_an_engine_pause_without_a_reason() {
        let mut engine = MockEngine::new();
        let id = engine
            .add_torrent(AddTorrent {
                name: "diverged".to_owned(),
                total_bytes: 1,
                source: TorrentSource::Magnet("magnet:?xt=urn:btih:diverged".to_owned()),
                save_path: PathBuf::from("/tmp"),
                resume_data: None,
            })
            .expect("add");
        // The startup sweep and the libtorrent queue pause the engine without
        // touching the pause authority; a user resume must still start it.
        engine.pause(id).expect("engine pause");
        let (watch, _) = broadcast::channel(8);
        let state = AppState::new(
            Box::new(engine),
            Arc::new(StateMirror::new()),
            watch,
            Box::new(MemoryStore::new()),
            ConfigStore::default(),
            TorrentControl::default(),
            LabelState::default(),
            "token",
            PathBuf::from("."),
        );

        assert_eq!(
            state
                .set_pause_reason(&[id], PauseReason::User, false)
                .await
                .expect("resume"),
            1
        );
        assert_ne!(
            state
                .engine
                .lock()
                .expect("engine")
                .status(id)
                .expect("status")
                .state,
            EngineState::Paused
        );
    }

    #[tokio::test]
    async fn adding_with_a_label_writes_into_its_staging_folder() {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("ferrent-add-zone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let staging = base.join("_progress");
        let library = base.join("Filmek");
        std::fs::create_dir_all(&staging).expect("staging");
        std::fs::create_dir_all(&library).expect("library");
        let config = ConfigStore::default();
        config
            .apply_toml(
                &format!(
                    r#"
download_dir = {downloads:?}

[[diskguard.zone]]
path = {library:?}
label = "filmek"

[[diskguard.zone]]
path = {staging:?}
staging = true
"#,
                    downloads = base.join("downloads").display().to_string(),
                    library = library.display().to_string(),
                    staging = staging.display().to_string(),
                ),
                0,
            )
            .expect("config");
        let mut labels = LabelState::default();
        labels
            .upsert(Label {
                name: "filmek".to_owned(),
                ..Label::default()
            })
            .expect("label");
        let (watch, _) = broadcast::channel(8);
        let state = Arc::new(AppState::new(
            Box::new(MockEngine::new()),
            Arc::new(StateMirror::new()),
            watch,
            Box::new(MemoryStore::new()),
            config,
            TorrentControl::default(),
            labels,
            "token",
            base.clone(),
        ));
        let service = FerrentService::new(Arc::clone(&state));
        let added = service
            .add_torrent(authorized(AddTorrentRequest {
                name: "film.mkv".to_owned(),
                metainfo: Vec::new(),
                save_path: String::new(),
                total_bytes: 1,
                label: "Filmek".to_owned(),
                magnet: String::new(),
                sequential: false,
                resume_data: Vec::new(),
                torrent_url: String::new(),
            }))
            .await
            .expect("add")
            .into_inner();
        assert_eq!(
            state
                .engine
                .lock()
                .expect("engine")
                .status(added.id)
                .expect("status")
                .save_path,
            staging
        );
        assert_eq!(
            state.labels.lock().expect("labels").label(added.id),
            Some("filmek")
        );

        // The same add is refused when the staging disk is below the floor.
        let config = ConfigStore::default();
        config
            .apply_toml(
                &format!("[diskguard]\nmin_free_bytes = {}\n", u64::MAX / 2),
                0,
            )
            .expect("config");
        let state = Arc::new(AppState::new(
            Box::new(MockEngine::new()),
            Arc::new(StateMirror::new()),
            broadcast::channel(8).0,
            Box::new(MemoryStore::new()),
            config,
            TorrentControl::default(),
            LabelState::default(),
            "token",
            base.clone(),
        ));
        let service = FerrentService::new(state);
        let error = service
            .add_torrent(authorized(AddTorrentRequest {
                name: "low.mkv".to_owned(),
                metainfo: Vec::new(),
                save_path: String::new(),
                total_bytes: 1,
                label: String::new(),
                magnet: String::new(),
                sequential: false,
                resume_data: Vec::new(),
                torrent_url: String::new(),
            }))
            .await
            .expect_err("low disk");
        assert_eq!(error.code(), tonic::Code::FailedPrecondition, "{error}");
        assert!(error.message().contains("required"), "{error}");

        // The preallocate gate refuses a payload that cannot fit.
        let config = ConfigStore::default();
        config
            .apply_toml(
                "[diskguard]\nrequire_space_for_torrent = true\nmargin_bytes = 0\n",
                0,
            )
            .expect("config");
        let state = Arc::new(AppState::new(
            Box::new(MockEngine::new()),
            Arc::new(StateMirror::new()),
            broadcast::channel(8).0,
            Box::new(MemoryStore::new()),
            config,
            TorrentControl::default(),
            LabelState::default(),
            "token",
            base.clone(),
        ));
        let service = FerrentService::new(state);
        let error = service
            .add_torrent(authorized(AddTorrentRequest {
                name: "huge.mkv".to_owned(),
                metainfo: Vec::new(),
                save_path: String::new(),
                total_bytes: u64::MAX / 2,
                label: String::new(),
                magnet: String::new(),
                sequential: false,
                resume_data: Vec::new(),
                torrent_url: String::new(),
            }))
            .await
            .expect_err("payload does not fit");
        assert_eq!(error.code(), tonic::Code::FailedPrecondition, "{error}");
        assert!(error.message().contains("payload"), "{error}");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn disks_report_the_configured_zones() {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("ferrent-disks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let staging = base.join("_progress");
        let library = base.join("Filmek");
        std::fs::create_dir_all(&staging).expect("staging");
        std::fs::create_dir_all(&library).expect("library");
        let config = ConfigStore::default();
        config
            .apply_toml(
                &format!(
                    r#"
[diskguard]
enabled = true
min_free_bytes = 1048576
margin_bytes = 1048576

[[diskguard.zone]]
path = {library:?}
label = "filmek"

[[diskguard.zone]]
path = {staging:?}
staging = true
"#,
                    library = library.display().to_string(),
                    staging = staging.display().to_string(),
                ),
                0,
            )
            .expect("config");
        let (watch, _) = broadcast::channel(8);
        let state = Arc::new(AppState::new(
            Box::new(MockEngine::new()),
            Arc::new(StateMirror::new()),
            watch,
            Box::new(MemoryStore::new()),
            config,
            TorrentControl::default(),
            LabelState::default(),
            "token",
            base.clone(),
        ));
        let service = FerrentService::new(Arc::clone(&state));
        let disks = service
            .get_disks(authorized(GetDisksRequest {}))
            .await
            .expect("disks")
            .into_inner();

        assert!(disks.enabled);
        assert_eq!(disks.min_free_bytes, 1 << 20);
        assert_eq!(disks.margin_bytes, 1 << 20);
        // Every real filesystem is offered; the zoned one is ours.
        let disk = disks
            .disks
            .iter()
            .find(|disk| !disk.zones.is_empty())
            .expect("zoned disk");
        assert!(disk.mount.starts_with('/'), "{disk:?}");
        assert!(disk.free_bytes > 0, "{disk:?}");
        assert_eq!(disk.zones.len(), 2);
        assert_eq!(disk.labels, vec!["filmek".to_owned()]);
        assert_eq!(disk.zones[1].path, staging.display().to_string());
        assert!(disk.zones[1].staging);
        assert!(disks.total_free_bytes >= disk.free_bytes);
        assert!(!disk.low, "plenty of space");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn announce_urls_need_a_scheme_and_a_host() {
        for good in [
            "http://tracker.example/announce",
            "https://tracker.example:443/announce",
            "udp://tracker.example:1337",
            "ws://localhost:8080/announce",
        ] {
            assert!(announce_url(good).is_ok(), "{good}");
        }
        for bad in ["", "not-a-url", "http://", "ftp://tracker.example/a"] {
            assert!(announce_url(bad).is_err(), "{bad}");
        }
        // Surrounding whitespace is trimmed, not rejected.
        assert_eq!(
            announce_url("  http://t.example/a  ").expect("trim"),
            "http://t.example/a"
        );
    }

    #[test]
    fn web_seeds_must_be_http() {
        assert!(web_seed_url("http://mirror.example/files/").is_ok());
        assert!(web_seed_url("https://mirror.example/files/").is_ok());
        assert!(web_seed_url("udp://mirror.example/files/").is_err());
        assert!(web_seed_url("https://").is_err());
        assert!(web_seed_url("mirror.example/files/").is_err());
    }

    #[test]
    fn the_probe_targets_a_concrete_address() {
        assert_eq!(
            endpoint_host("192.168.2.27:46845"),
            Some("192.168.2.27".to_owned())
        );
        assert_eq!(endpoint_host("[::]:46845"), None);
        assert_eq!(endpoint_host("0.0.0.0:46845"), None);
        assert_eq!(endpoint_host("wg0:46845"), None);
        assert_eq!(endpoint_host(""), None);
    }
}
