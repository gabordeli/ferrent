//! REST facade over the daemon RPCs.
//!
//! The endpoints mirror the gRPC surface one-to-one; the only extra logic is
//! JSON shaping, query parsing and the HTTP status mapping. Every handler
//! requires a session, and mutating handlers respect `read_only`.

use std::sync::Arc;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::http::header::{ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use ferrent_protocol::client::AuthClient;
use ferrent_protocol::v1::{
    AddTorrentRequest, AddTrackerRequest, CreateLabelRequest, DeleteLabelRequest,
    ForceAnnounceRequest, GetConfigRequest, GetPieceMapRequest, GetStatusRequest,
    GetTorrentFilesRequest, GetTorrentPeersRequest, GetTorrentRequest, GetTorrentTrackersRequest,
    GetWebSeedsRequest, ImportPreviewRequest, ImportStateRequest, Label, ListLabelsRequest,
    ListTorrentsRequest, MoveTorrentRequest, PauseTorrentRequest, QueueDirection,
    RecheckTorrentRequest, RelocateTorrentRequest, RemoveTorrentRequest, RemoveTrackerRequest,
    RenameTorrentFileRequest, RenameTorrentRequest, ResumeTorrentRequest, SearchTorrentsRequest,
    SetConfigRequest, SetPieceBoostRequest, SetSequentialRequest, SetSuperSeedingRequest,
    SetTorrentLabelRequest, SetTorrentLimitsRequest, SetWebSeedsRequest, SortField,
    StreamFileRequest, Torrent, TorrentState,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_stream::StreamExt as _;

use crate::{AppState, Session, sse};

/// Largest page the gateway serves.
pub const MAX_LIMIT: u32 = 1_000;
/// Largest bulk request.
pub const MAX_BULK: usize = 1_000;

/// An HTTP error with a JSON body.
#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    fn bad(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

/// Maps a gRPC status onto the HTTP vocabulary.
#[must_use]
pub fn http_status(code: tonic::Code) -> StatusCode {
    match code {
        tonic::Code::NotFound => StatusCode::NOT_FOUND,
        tonic::Code::InvalidArgument | tonic::Code::OutOfRange => StatusCode::BAD_REQUEST,
        tonic::Code::AlreadyExists => StatusCode::CONFLICT,
        tonic::Code::FailedPrecondition => StatusCode::PRECONDITION_FAILED,
        tonic::Code::Unauthenticated => StatusCode::UNAUTHORIZED,
        tonic::Code::PermissionDenied => StatusCode::FORBIDDEN,
        tonic::Code::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        tonic::Code::DeadlineExceeded => StatusCode::GATEWAY_TIMEOUT,
        _ => StatusCode::BAD_GATEWAY,
    }
}

fn grpc(status: tonic::Status) -> ApiError {
    ApiError::new(http_status(status.code()), status.message().to_owned())
}

fn client(state: &AppState, session: &Session) -> Result<AuthClient, ApiError> {
    let channel = state
        .channel
        .lock()
        .expect("daemon channel poisoned")
        .clone()
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "the daemon is not connected",
            )
        })?;
    Ok(ferrent_protocol::client::with_token(
        channel,
        session.0.daemon_token.clone(),
    ))
}

fn writable(state: &AppState, session: &Session) -> Result<(), ApiError> {
    if state.config.read_only {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "the gateway runs in read-only mode",
        ));
    }
    if !session.0.writable() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            format!("the {} role is read-only", session.0.role),
        ));
    }
    Ok(())
}

fn torrent_value(torrent: &Torrent) -> Value {
    Value::Object(sse::torrent_json(torrent))
}

/// `GET /api/status`
pub async fn status(
    State(state): State<Arc<AppState>>,
    session: Session,
) -> Result<Response, ApiError> {
    let mut client = client(&state, &session)?;
    let status = client
        .get_status(GetStatusRequest {})
        .await
        .map_err(grpc)?
        .into_inner();
    Ok(Json(json!({
        "daemon_version": status.daemon_version,
        "torrents": status.torrent_count,
        "download_rate": status.download_rate,
        "upload_rate": status.upload_rate,
        "free_space_bytes": status.free_space_bytes,
        "import_enabled": status.import_enabled,
        "states": {
            "downloading": status.downloading_count,
            "seeding": status.seeding_count,
            "queued": status.queued_count,
            "paused": status.paused_count,
            "error": status.error_count,
            "checking": status.checking_count,
            "moving": status.moving_count,
            "active": status.active_count,
        },
        "scheduler": {
            "enabled": status.scheduler_enabled,
            "level": status.scheduler_level,
            "next_unix": status.scheduler_next_unix,
        },
    }))
    .into_response())
}

/// Query of the indexer search.
#[derive(Debug, Default, Deserialize)]
pub struct SearchQuery {
    #[serde(default)]
    pub q: String,
    pub limit: Option<u32>,
}

/// Query of the torrent list.
#[derive(Debug, Default, Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    pub filter: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub sort: String,
    #[serde(default)]
    pub desc: bool,
    pub offset: Option<u32>,
    pub limit: Option<u32>,
}

fn state_filter(name: &str) -> Result<i32, ApiError> {
    let state = match name.trim().to_ascii_lowercase().as_str() {
        "" | "all" => TorrentState::Unspecified,
        "queued" => TorrentState::Queued,
        "checking" => TorrentState::Checking,
        "downloading" | "down" => TorrentState::Downloading,
        "seeding" | "seed" => TorrentState::Seeding,
        "paused" => TorrentState::Paused,
        "error" => TorrentState::Error,
        "moving" => TorrentState::Moving,
        other => return Err(ApiError::bad(format!("unknown state {other:?}"))),
    };
    Ok(state as i32)
}

fn sort_field(name: &str) -> Result<i32, ApiError> {
    let field = match name.trim().to_ascii_lowercase().as_str() {
        "" | "id" => SortField::Id,
        "name" => SortField::Name,
        "progress" => SortField::Progress,
        "download" | "download_rate" | "down" => SortField::DownloadRate,
        "upload" | "upload_rate" | "up" => SortField::UploadRate,
        "queue" => SortField::Queue,
        "label" => SortField::Label,
        other => return Err(ApiError::bad(format!("unknown sort {other:?}"))),
    };
    Ok(field as i32)
}

/// `GET /api/torrents`
pub async fn list(
    State(state): State<Arc<AppState>>,
    session: Session,
    Query(query): Query<ListQuery>,
) -> Result<Response, ApiError> {
    let mut client = client(&state, &session)?;
    let limit = query.limit.unwrap_or(100).min(MAX_LIMIT);
    let response = client
        .list_torrents(ListTorrentsRequest {
            filter: query.filter,
            sort: sort_field(&query.sort)?,
            descending: query.desc,
            offset: query.offset.unwrap_or(0),
            limit,
            state_filter: state_filter(&query.state)?,
            label_filter: query.label,
        })
        .await
        .map_err(grpc)?
        .into_inner();
    let torrents: Vec<Value> = response.torrents.iter().map(torrent_value).collect();
    Ok(Json(json!({
        "torrents": torrents,
        "total": response.total,
        "limit": limit,
    }))
    .into_response())
}

/// `GET /api/search?q=...`
///
/// The providers live in the daemon, so the gateway only validates the query
/// and lets the daemon's cap apply.
pub async fn search(
    State(state): State<Arc<AppState>>,
    session: Session,
    Query(query): Query<SearchQuery>,
) -> Result<Response, ApiError> {
    let text = query.q.trim().to_owned();
    if text.is_empty() {
        return Err(ApiError::bad("the query must not be empty"));
    }
    let limit = query.limit.unwrap_or(10).clamp(1, 20);
    let mut client = client(&state, &session)?;
    let response = client
        .search_torrents(SearchTorrentsRequest { query: text, limit })
        .await
        .map_err(grpc)?
        .into_inner();
    let hits: Vec<Value> = response
        .hits
        .iter()
        .map(|hit| {
            json!({
                "provider": hit.provider,
                "title": hit.title,
                "size_bytes": hit.size_bytes,
                "seeds": hit.seeds,
                "peers": hit.peers,
                "magnet": hit.magnet,
                "torrent_url": hit.torrent_url,
                "details_url": hit.details_url,
            })
        })
        .collect();
    Ok(Json(json!({
        "hits": hits,
        "errors": response.errors,
        "limit": limit,
    }))
    .into_response())
}

/// `GET /api/torrents/{id}`
pub async fn detail(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(id): Path<u64>,
) -> Result<Response, ApiError> {
    let mut client = client(&state, &session)?;
    let response = client
        .get_torrent(GetTorrentRequest { id })
        .await
        .map_err(grpc)?
        .into_inner();
    let torrent = response
        .torrent
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, format!("torrent {id} not found")))?;
    Ok(Json(torrent_value(&torrent)).into_response())
}

/// `GET /api/torrents/{id}/files`
pub async fn files(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(id): Path<u64>,
) -> Result<Response, ApiError> {
    let mut client = client(&state, &session)?;
    let response = client
        .get_torrent_files(GetTorrentFilesRequest { id })
        .await
        .map_err(grpc)?
        .into_inner();
    let files: Vec<Value> = response
        .files
        .iter()
        .map(|file| {
            json!({
                "path": file.path,
                "size": file.size,
                "progress": file.progress,
                "priority": file.priority,
            })
        })
        .collect();
    Ok(Json(json!({ "files": files })).into_response())
}

/// The piece grid the web UI draws.
pub const PIECE_GRID_COLUMNS: u32 = 100;
pub const PIECE_GRID_ROWS: u32 = 24;

/// `GET /api/torrents/{id}/pieces`
///
/// Aggregated on the server to a fixed grid: a million-piece torrent would
/// otherwise be a million cells in the browser.
pub async fn pieces(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(id): Path<u64>,
) -> Result<Response, ApiError> {
    let mut client = client(&state, &session)?;
    let map = client
        .get_piece_map(GetPieceMapRequest { id })
        .await
        .map_err(grpc)?
        .into_inner();
    let (have, grid) = piece_grid(&map.bits, map.num_pieces);
    Ok(Json(json!({
        "num_pieces": map.num_pieces,
        "piece_size": map.piece_size,
        "have": have,
        "columns": PIECE_GRID_COLUMNS,
        "rows": PIECE_GRID_ROWS,
        "grid": grid,
    }))
    .into_response())
}

/// Pieces on disk and the 0..=4 coverage of each grid cell.
fn piece_grid(bits: &[u8], num_pieces: u32) -> (u32, Vec<u8>) {
    let bit = |piece: u32| {
        bits.get((piece / 8) as usize)
            .is_some_and(|byte| byte & (1u8 << (piece % 8)) != 0)
    };
    let have = (0..num_pieces).filter(|piece| bit(*piece)).count() as u32;
    let cells = PIECE_GRID_COLUMNS * PIECE_GRID_ROWS;
    let per_cell = num_pieces.div_ceil(cells).max(1);
    let mut grid = vec![0u8; cells as usize];
    for cell in 0..cells {
        let start = cell * per_cell;
        if start >= num_pieces {
            break;
        }
        let end = (start + per_cell).min(num_pieces);
        let present = (start..end).filter(|piece| bit(*piece)).count() as u32;
        grid[cell as usize] = (present * 4 / (end - start).max(1)) as u8;
    }
    (have, grid)
}

/// Body of an import preview/commit.
#[derive(Debug, Default, Deserialize)]
pub struct ImportBody {
    /// "deluge" or "utorrent".
    pub source: String,
    /// The client's state directory on the daemon host.
    pub state_dir: String,
    /// Where the plugin configs live; empty means next to `state_dir`.
    #[serde(default)]
    pub config_dir: String,
    #[serde(default)]
    pub options: std::collections::BTreeMap<String, String>,
    /// Only these info hashes; empty means every candidate.
    #[serde(default)]
    pub info_hashes: Vec<String>,
    /// Commit only the declared labels, no torrent.
    #[serde(default)]
    pub labels_only: bool,
    /// Add the torrents paused. The UI always sends true.
    #[serde(default = "default_true")]
    pub paused: bool,
}

fn default_true() -> bool {
    true
}

/// Where the site publishes the current release.
const RELEASE_URL: &str = "https://ferrent-torrent.org/version.json";

/// `GET /api/release`
///
/// The web UI shows the same version chip as the desktop app. The site
/// serves `version.json` straight from nginx, so the browser cannot read it
/// cross-origin; the gateway fetches it instead.
pub async fn release_info(_session: Session) -> Result<Response, ApiError> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|error| ApiError::new(StatusCode::BAD_GATEWAY, error.to_string()))?;
    let body = client
        .get(RELEASE_URL)
        .send()
        .await
        .map_err(|error| ApiError::new(StatusCode::BAD_GATEWAY, error.to_string()))?
        .text()
        .await
        .map_err(|error| ApiError::new(StatusCode::BAD_GATEWAY, error.to_string()))?;
    let value: Value = serde_json::from_str(&body)
        .map_err(|error| ApiError::new(StatusCode::BAD_GATEWAY, error.to_string()))?;
    Ok(Json(json!({
        "version": value.get("version").cloned().unwrap_or(Value::Null),
        "download": value
            .get("download")
            .cloned()
            .unwrap_or_else(|| json!("https://ferrent-torrent.org/download/")),
    }))
    .into_response())
}

/// `POST /api/import/preview`
pub async fn import_preview(
    State(state): State<Arc<AppState>>,
    session: Session,
    Json(body): Json<ImportBody>,
) -> Result<Response, ApiError> {
    let mut client = client(&state, &session)?;
    let response = client
        .import_preview(ImportPreviewRequest {
            source: body.source,
            state_dir: body.state_dir,
            config_dir: body.config_dir,
            options: body.options.into_iter().collect(),
        })
        .await
        .map_err(grpc)?
        .into_inner();
    let torrents: Vec<Value> = response
        .torrents
        .iter()
        .map(|entry| {
            json!({
                "name": entry.name,
                "info_hash": entry.info_hash,
                "total_bytes": entry.total_bytes,
                "label": entry.label,
                "already_present": entry.already_present,
                "save_path": entry.save_path,
                "trackers": entry.trackers,
            })
        })
        .collect();
    Ok(Json(json!({
        "torrents": torrents,
        "labels": response.labels,
        "warnings": response.warnings,
        "present": response.present,
    }))
    .into_response())
}

/// `POST /api/import/state`
pub async fn import_state(
    State(state): State<Arc<AppState>>,
    session: Session,
    Json(body): Json<ImportBody>,
) -> Result<Response, ApiError> {
    let mut client = client(&state, &session)?;
    let response = client
        .import_state(ImportStateRequest {
            source: body.source,
            state_dir: body.state_dir,
            config_dir: body.config_dir,
            paused: body.paused,
            info_hashes: body.info_hashes,
            options: body.options.into_iter().collect(),
            labels_only: body.labels_only,
        })
        .await
        .map_err(grpc)?
        .into_inner();
    let outcomes: Vec<Value> = response
        .outcomes
        .iter()
        .map(|outcome| {
            json!({
                "name": outcome.name,
                "info_hash": outcome.info_hash,
                "status": outcome.status,
                "detail": outcome.detail,
            })
        })
        .collect();
    Ok(Json(json!({
        "outcomes": outcomes,
        "added": response.added,
        "skipped": response.skipped,
        "failed": response.failed,
        "warnings": response.warnings,
        "labels_created": response.labels_created,
    }))
    .into_response())
}

/// Body of a queue move.
#[derive(Debug, Deserialize)]
pub struct MoveBody {
    /// "up" or "down".
    pub direction: String,
}

/// `POST /api/torrents/{id}/move`
pub async fn move_torrent(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(id): Path<u64>,
    Json(body): Json<MoveBody>,
) -> Result<Response, ApiError> {
    let direction = match body.direction.as_str() {
        "up" => QueueDirection::Up,
        "down" => QueueDirection::Down,
        other => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                format!("direction must be up or down, got {other:?}"),
            ));
        }
    };
    let mut client = client(&state, &session)?;
    let response = client
        .move_torrent(MoveTorrentRequest {
            id,
            direction: direction as i32,
        })
        .await
        .map_err(grpc)?
        .into_inner();
    let _ = response;
    Ok(Json(json!({ "id": id, "moved": true })).into_response())
}

/// `POST /api/torrents/{id}/recheck`
pub async fn recheck_torrent(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(id): Path<u64>,
) -> Result<Response, ApiError> {
    let mut client = client(&state, &session)?;
    client
        .recheck_torrent(RecheckTorrentRequest { id })
        .await
        .map_err(grpc)?;
    Ok(Json(json!({ "id": id, "rechecked": true })).into_response())
}

/// `POST /api/torrents/{id}/reannounce`
pub async fn reannounce_torrent(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(id): Path<u64>,
) -> Result<Response, ApiError> {
    let mut client = client(&state, &session)?;
    client
        .force_announce(ForceAnnounceRequest { id })
        .await
        .map_err(grpc)?;
    Ok(Json(json!({ "id": id, "reannounced": true })).into_response())
}

/// Body of a per-torrent limit change, in KiB/s like Deluge.
#[derive(Debug, Deserialize)]
pub struct TorrentLimitsBody {
    #[serde(default)]
    pub max_download_speed: i64,
    #[serde(default)]
    pub max_upload_speed: i64,
    #[serde(default)]
    pub max_connections: i64,
    #[serde(default)]
    pub max_upload_slots: i64,
}

fn kib_to_bytes(value: i64) -> u64 {
    if value <= 0 {
        0
    } else {
        u64::try_from(value).unwrap_or(0) * 1024
    }
}

/// `PUT /api/torrents/{id}/limits`
pub async fn set_torrent_limits(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(id): Path<u64>,
    Json(body): Json<TorrentLimitsBody>,
) -> Result<Response, ApiError> {
    let mut client = client(&state, &session)?;
    client
        .set_torrent_limits(SetTorrentLimitsRequest {
            id,
            download_rate_limit: kib_to_bytes(body.max_download_speed),
            upload_rate_limit: kib_to_bytes(body.max_upload_speed),
            connections_limit: u32::try_from(body.max_connections.max(0)).unwrap_or(0),
            upload_slots_limit: u32::try_from(body.max_upload_slots.max(0)).unwrap_or(0),
            clear: false,
        })
        .await
        .map_err(grpc)?;
    Ok(Json(json!({
        "id": id,
        "max_download_speed": body.max_download_speed,
        "max_upload_speed": body.max_upload_speed,
    }))
    .into_response())
}

/// Body of a storage move.
#[derive(Debug, Deserialize)]
pub struct RelocateBody {
    /// The new save path on the daemon host.
    pub path: String,
}

/// `POST /api/torrents/{id}/relocate`
pub async fn relocate_torrent(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(id): Path<u64>,
    Json(body): Json<RelocateBody>,
) -> Result<Response, ApiError> {
    let mut client = client(&state, &session)?;
    let response = client
        .relocate_torrent(RelocateTorrentRequest {
            id,
            path: body.path,
            no_recheck: false,
        })
        .await
        .map_err(grpc)?
        .into_inner();
    Ok(Json(json!({
        "id": id,
        "destination": response.save_path,
        "moving": true,
    }))
    .into_response())
}

/// Body of an add.
#[derive(Debug, Default, Deserialize)]
pub struct AddBody {
    #[serde(default)]
    pub magnet: String,
    /// Base64 encoded `.torrent` bytes.
    #[serde(default)]
    pub metainfo: String,
    /// A `.torrent` the daemon downloads itself (a search hit).
    #[serde(default)]
    pub torrent_url: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub save_path: String,
    #[serde(default)]
    pub label: String,
    pub total_bytes: Option<u64>,
    /// Download the pieces in order.
    #[serde(default)]
    pub sequential: Option<bool>,
    #[serde(default)]
    pub paused: bool,
}

/// `POST /api/torrents`
pub async fn add(
    State(state): State<Arc<AppState>>,
    session: Session,
    Json(body): Json<AddBody>,
) -> Result<Response, ApiError> {
    writable(&state, &session)?;
    let metainfo = if body.metainfo.trim().is_empty() {
        Vec::new()
    } else {
        BASE64
            .decode(body.metainfo.trim())
            .map_err(|error| ApiError::bad(format!("metainfo is not base64: {error}")))?
    };
    if metainfo.is_empty() && body.magnet.trim().is_empty() && body.torrent_url.trim().is_empty() {
        return Err(ApiError::bad(
            "either metainfo, magnet or torrent_url is required",
        ));
    }
    let mut client = client(&state, &session)?;
    let response = client
        .add_torrent(AddTorrentRequest {
            name: body.name,
            metainfo,
            save_path: body.save_path,
            total_bytes: body.total_bytes.unwrap_or(0),
            label: body.label,
            magnet: body.magnet,
            sequential: body.sequential.unwrap_or(false),
            resume_data: Vec::new(),
            torrent_url: body.torrent_url,
        })
        .await
        .map_err(grpc)?
        .into_inner();
    if response.duplicate {
        return Ok((
            StatusCode::CONFLICT,
            Json(json!({ "id": response.id, "duplicate": true })),
        )
            .into_response());
    }
    if body.paused {
        client
            .pause_torrent(PauseTorrentRequest { id: response.id })
            .await
            .map_err(grpc)?;
    }
    Ok((
        StatusCode::CREATED,
        Json(json!({ "id": response.id, "duplicate": false })),
    )
        .into_response())
}

/// `POST /api/torrents/{id}/pause`
pub async fn pause(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(id): Path<u64>,
) -> Result<Response, ApiError> {
    writable(&state, &session)?;
    let mut client = client(&state, &session)?;
    client
        .pause_torrent(PauseTorrentRequest { id })
        .await
        .map_err(grpc)?;
    Ok(Json(json!({ "id": id, "paused": true })).into_response())
}

/// `POST /api/torrents/{id}/resume`
pub async fn resume(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(id): Path<u64>,
) -> Result<Response, ApiError> {
    writable(&state, &session)?;
    let mut client = client(&state, &session)?;
    client
        .resume_torrent(ResumeTorrentRequest { id })
        .await
        .map_err(grpc)?;
    Ok(Json(json!({ "id": id, "paused": false })).into_response())
}

/// Query of a removal.
#[derive(Debug, Default, Deserialize)]
pub struct RemoveQuery {
    #[serde(default)]
    pub delete_files: bool,
}

/// `DELETE /api/torrents/{id}`
pub async fn remove(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(id): Path<u64>,
    Query(query): Query<RemoveQuery>,
) -> Result<Response, ApiError> {
    writable(&state, &session)?;
    let mut client = client(&state, &session)?;
    client
        .remove_torrent(RemoveTorrentRequest {
            id,
            delete_files: query.delete_files,
        })
        .await
        .map_err(grpc)?;
    Ok(Json(json!({ "id": id, "removed": true })).into_response())
}

/// Body of a label assignment.
#[derive(Debug, Deserialize)]
pub struct LabelBody {
    #[serde(default)]
    pub label: String,
}

/// `PUT /api/torrents/{id}/label`
pub async fn set_label(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(id): Path<u64>,
    Json(body): Json<LabelBody>,
) -> Result<Response, ApiError> {
    writable(&state, &session)?;
    let mut client = client(&state, &session)?;
    let response = client
        .set_torrent_label(SetTorrentLabelRequest {
            id,
            label: body.label,
        })
        .await
        .map_err(grpc)?
        .into_inner();
    Ok(Json(json!({ "id": id, "label": response.label })).into_response())
}

/// `GET /api/torrents/{id}/peers`
pub async fn peers(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(id): Path<u64>,
) -> Result<Response, ApiError> {
    let mut client = client(&state, &session)?;
    let response = client
        .get_torrent_peers(GetTorrentPeersRequest { id })
        .await
        .map_err(grpc)?
        .into_inner();
    let peers: Vec<Value> = response
        .peers
        .iter()
        .map(|peer| {
            json!({
                "endpoint": peer.endpoint,
                "client": peer.client,
                "progress": peer.progress,
                "download_rate": peer.download_rate,
                "upload_rate": peer.upload_rate,
            })
        })
        .collect();
    Ok(Json(json!({ "peers": peers })).into_response())
}

fn tracker_values(trackers: &[ferrent_protocol::v1::TorrentTracker]) -> Vec<Value> {
    trackers
        .iter()
        .map(|tracker| {
            json!({
                "url": tracker.url,
                "status": tracker.status,
                "seeds": tracker.seeds,
                "leechers": tracker.leechers,
                "message": tracker.message,
                "next_announce": tracker.next_announce,
                "fails": tracker.fails,
            })
        })
        .collect()
}

async fn tracker_list(client: &mut AuthClient, id: u64) -> Result<Response, ApiError> {
    let trackers = client
        .get_torrent_trackers(GetTorrentTrackersRequest { id })
        .await
        .map_err(grpc)?
        .into_inner()
        .trackers;
    Ok(Json(json!({ "id": id, "trackers": tracker_values(&trackers) })).into_response())
}

/// `GET /api/torrents/{id}/trackers`
pub async fn trackers(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(id): Path<u64>,
) -> Result<Response, ApiError> {
    let mut client = client(&state, &session)?;
    tracker_list(&mut client, id).await
}

/// Body of a tracker addition.
#[derive(Debug, Deserialize)]
pub struct TrackerBody {
    pub url: String,
}

/// `POST /api/torrents/{id}/trackers`
pub async fn add_tracker(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(id): Path<u64>,
    Json(body): Json<TrackerBody>,
) -> Result<Response, ApiError> {
    writable(&state, &session)?;
    let mut client = client(&state, &session)?;
    client
        .add_tracker(AddTrackerRequest { id, url: body.url })
        .await
        .map_err(grpc)?;
    tracker_list(&mut client, id).await
}

/// Query of a tracker removal.
#[derive(Debug, Deserialize)]
pub struct TrackerQuery {
    pub url: String,
}

/// `DELETE /api/torrents/{id}/trackers?url=...`
pub async fn remove_tracker(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(id): Path<u64>,
    Query(query): Query<TrackerQuery>,
) -> Result<Response, ApiError> {
    writable(&state, &session)?;
    let mut client = client(&state, &session)?;
    client
        .remove_tracker(RemoveTrackerRequest { id, url: query.url })
        .await
        .map_err(grpc)?;
    tracker_list(&mut client, id).await
}

/// `GET /api/torrents/{id}/webseeds`
pub async fn web_seeds(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(id): Path<u64>,
) -> Result<Response, ApiError> {
    let mut client = client(&state, &session)?;
    let urls = client
        .get_web_seeds(GetWebSeedsRequest { id })
        .await
        .map_err(grpc)?
        .into_inner()
        .urls;
    Ok(Json(json!({ "id": id, "web_seeds": urls })).into_response())
}

/// Body of a web seed replacement.
#[derive(Debug, Deserialize)]
pub struct WebSeedsBody {
    pub urls: Vec<String>,
}

/// `PUT /api/torrents/{id}/webseeds`
pub async fn set_web_seeds(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(id): Path<u64>,
    Json(body): Json<WebSeedsBody>,
) -> Result<Response, ApiError> {
    writable(&state, &session)?;
    let mut client = client(&state, &session)?;
    let urls = client
        .set_web_seeds(SetWebSeedsRequest {
            id,
            urls: body.urls,
        })
        .await
        .map_err(grpc)?
        .into_inner()
        .urls;
    Ok(Json(json!({ "id": id, "web_seeds": urls })).into_response())
}

/// Body of a sequential/super-seeding toggle.
#[derive(Debug, Deserialize)]
pub struct ToggleBody {
    #[serde(default = "yes")]
    pub on: bool,
}

fn yes() -> bool {
    true
}

/// `POST /api/torrents/{id}/sequential`
pub async fn set_sequential(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(id): Path<u64>,
    Json(body): Json<ToggleBody>,
) -> Result<Response, ApiError> {
    writable(&state, &session)?;
    let mut client = client(&state, &session)?;
    client
        .set_sequential(SetSequentialRequest { id, on: body.on })
        .await
        .map_err(grpc)?;
    Ok(Json(json!({ "id": id, "sequential": body.on })).into_response())
}

/// `POST /api/torrents/{id}/super-seeding`
pub async fn set_super_seeding(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(id): Path<u64>,
    Json(body): Json<ToggleBody>,
) -> Result<Response, ApiError> {
    writable(&state, &session)?;
    let mut client = client(&state, &session)?;
    client
        .set_super_seeding(SetSuperSeedingRequest { id, on: body.on })
        .await
        .map_err(grpc)?;
    Ok(Json(json!({ "id": id, "super_seeding": body.on })).into_response())
}

/// Body of a file rename.
#[derive(Debug, Deserialize)]
pub struct RenameBody {
    pub index: u32,
    pub name: String,
}

/// `POST /api/torrents/{id}/rename-file`
pub async fn rename_file(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(id): Path<u64>,
    Json(body): Json<RenameBody>,
) -> Result<Response, ApiError> {
    writable(&state, &session)?;
    let mut client = client(&state, &session)?;
    let files = client
        .rename_torrent_file(RenameTorrentFileRequest {
            id,
            index: body.index,
            name: body.name,
        })
        .await
        .map_err(grpc)?
        .into_inner()
        .files;
    let files: Vec<Value> = files
        .iter()
        .map(|file| {
            json!({
                "path": file.path,
                "size": file.size,
                "progress": file.progress,
                "priority": file.priority,
            })
        })
        .collect();
    Ok(Json(json!({ "id": id, "files": files })).into_response())
}

/// Body of a torrent rename; the payload on disk is untouched.
#[derive(Debug, Deserialize)]
pub struct RenameTorrentBody {
    pub name: String,
}

/// `POST /api/torrents/{id}/rename`
pub async fn rename_torrent(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(id): Path<u64>,
    Json(body): Json<RenameTorrentBody>,
) -> Result<Response, ApiError> {
    writable(&state, &session)?;
    let mut client = client(&state, &session)?;
    let torrent = client
        .rename_torrent(RenameTorrentRequest {
            id,
            name: body.name,
        })
        .await
        .map_err(grpc)?
        .into_inner()
        .torrent;
    let torrent =
        torrent.ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "torrent not found"))?;
    Ok(Json(json!({ "id": id, "name": torrent.name })).into_response())
}

/// One byte window of a streamed file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub start: u64,
    pub end: u64,
}

/// Why a Range header could not be honoured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeError {
    /// Syntactically broken or multi-range.
    Malformed,
    /// A well-formed range that starts past the end.
    Unsatisfiable,
}

/// Parses one `bytes=` range against the file size.
///
/// Only a single range is supported: players ask for one window and a
/// multipart response would make the body a different animal.
pub fn parse_range(value: Option<&str>, size: u64) -> Result<Option<ByteRange>, RangeError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let value = value.trim();
    let Some(spec) = value.strip_prefix("bytes=") else {
        return Err(RangeError::Malformed);
    };
    if spec.contains(',') {
        return Err(RangeError::Malformed);
    }
    let Some((start, end)) = spec.split_once('-') else {
        return Err(RangeError::Malformed);
    };
    let (start, end) = (start.trim(), end.trim());
    if start.is_empty() {
        // A suffix range: the last N bytes.
        let Some(suffix) = end.parse::<u64>().ok().filter(|suffix| *suffix > 0) else {
            return Err(RangeError::Malformed);
        };
        if size == 0 {
            return Err(RangeError::Unsatisfiable);
        }
        let start = size.saturating_sub(suffix);
        return Ok(Some(ByteRange {
            start,
            end: size - 1,
        }));
    }
    let start = start.parse::<u64>().map_err(|_| RangeError::Malformed)?;
    if start >= size {
        return Err(RangeError::Unsatisfiable);
    }
    let end = if end.is_empty() {
        size - 1
    } else {
        end.parse::<u64>()
            .map_err(|_| RangeError::Malformed)?
            .min(size - 1)
    };
    if end < start {
        return Err(RangeError::Unsatisfiable);
    }
    Ok(Some(ByteRange { start, end }))
}

/// `GET /api/torrents/{id}/stream/{index}` with a single Range window.
pub async fn stream_file(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path((id, index)): Path<(u64, u32)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let mut client = client(&state, &session)?;
    let files = client
        .get_torrent_files(GetTorrentFilesRequest { id })
        .await
        .map_err(grpc)?
        .into_inner()
        .files;
    let Some(file) = files.get(index as usize) else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            format!("file index {index} is out of range"),
        ));
    };
    let size = file.size;
    let range = match parse_range(
        headers.get(RANGE).and_then(|value| value.to_str().ok()),
        size,
    ) {
        Ok(range) => range,
        Err(RangeError::Unsatisfiable) => {
            return Ok((
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(CONTENT_RANGE, format!("bytes */{size}"))],
            )
                .into_response());
        }
        Err(RangeError::Malformed) => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "unsupported Range header",
            ));
        }
    };
    let (offset, length) = match range {
        Some(range) => (range.start, range.end - range.start + 1),
        None => (0, size),
    };
    let stream = client
        .stream_file(StreamFileRequest {
            id,
            index,
            offset,
            length,
        })
        .await
        .map_err(grpc)?
        .into_inner()
        .map(|item| {
            item.map(|chunk| Bytes::from(chunk.data))
                .map_err(std::io::Error::other)
        });
    let mut response = Response::builder()
        .header(ACCEPT_RANGES, "bytes")
        .header(CONTENT_TYPE, "application/octet-stream")
        .header(CONTENT_LENGTH, length.to_string());
    if range.is_some() {
        response = response.status(StatusCode::PARTIAL_CONTENT).header(
            CONTENT_RANGE,
            format!(
                "bytes {offset}-{}/{size}",
                offset + length.saturating_sub(1)
            ),
        );
    }
    response
        .body(Body::from_stream(stream))
        .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))
}

/// Body of a piece boost; both flags are independent.
#[derive(Debug, Deserialize)]
pub struct PieceBoostBody {
    pub first: bool,
    pub last: bool,
}

/// `POST /api/torrents/{id}/piece-boost`
pub async fn set_piece_boost(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(id): Path<u64>,
    Json(body): Json<PieceBoostBody>,
) -> Result<Response, ApiError> {
    writable(&state, &session)?;
    let mut client = client(&state, &session)?;
    let torrent = client
        .set_piece_boost(SetPieceBoostRequest {
            id,
            first: Some(body.first),
            last: Some(body.last),
        })
        .await
        .map_err(grpc)?
        .into_inner()
        .torrent
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "torrent not found"))?;
    Ok(Json(json!({
        "id": id,
        "first_piece": torrent.first_piece,
        "last_piece": torrent.last_piece,
    }))
    .into_response())
}

/// `GET /api/config`
pub async fn config(
    State(state): State<Arc<AppState>>,
    session: Session,
) -> Result<Response, ApiError> {
    let mut client = client(&state, &session)?;
    let response = client
        .get_config(GetConfigRequest {})
        .await
        .map_err(grpc)?
        .into_inner();
    Ok(Json(json!({
        "revision": response.revision,
        "env_locked": response.env_locked,
        "toml": response.toml,
    }))
    .into_response())
}

/// Body of a configuration replacement.
#[derive(Debug, Deserialize)]
pub struct ConfigBody {
    pub toml: String,
    /// Revision the editor started from; fetched first when omitted.
    pub revision: Option<u64>,
}

/// `PUT /api/config`
pub async fn set_config(
    State(state): State<Arc<AppState>>,
    session: Session,
    Json(body): Json<ConfigBody>,
) -> Result<Response, ApiError> {
    writable(&state, &session)?;
    let mut client = client(&state, &session)?;
    let revision = match body.revision {
        Some(revision) => revision,
        None => {
            client
                .get_config(GetConfigRequest {})
                .await
                .map_err(grpc)?
                .into_inner()
                .revision
        }
    };
    let response = client
        .set_config(SetConfigRequest {
            toml: body.toml,
            revision,
        })
        .await
        .map_err(grpc)?
        .into_inner();
    Ok(Json(json!({ "revision": response.revision })).into_response())
}

/// Body of a bulk action.
#[derive(Debug, Deserialize)]
pub struct BulkBody {
    pub action: String,
    pub ids: Vec<u64>,
}

/// `POST /api/torrents/bulk`
pub async fn bulk(
    State(state): State<Arc<AppState>>,
    session: Session,
    Json(body): Json<BulkBody>,
) -> Result<Response, ApiError> {
    writable(&state, &session)?;
    if body.ids.is_empty() {
        return Err(ApiError::bad("ids must not be empty"));
    }
    if body.ids.len() > MAX_BULK {
        return Err(ApiError::bad(format!("at most {MAX_BULK} ids per request")));
    }
    let action = body.action.trim().to_ascii_lowercase();
    if !matches!(action.as_str(), "pause" | "resume" | "remove") {
        return Err(ApiError::bad(format!(
            "unknown bulk action {:?}",
            body.action
        )));
    }
    let mut client = client(&state, &session)?;
    let mut ok = Vec::new();
    let mut failed = Vec::new();
    for id in body.ids {
        let result = match action.as_str() {
            "pause" => client
                .pause_torrent(PauseTorrentRequest { id })
                .await
                .map(|_| ()),
            "resume" => client
                .resume_torrent(ResumeTorrentRequest { id })
                .await
                .map(|_| ()),
            _ => client
                .remove_torrent(RemoveTorrentRequest {
                    id,
                    delete_files: false,
                })
                .await
                .map(|_| ()),
        };
        match result {
            Ok(()) => ok.push(id),
            Err(error) => failed.push(json!({ "id": id, "error": error.message() })),
        }
    }
    Ok(Json(json!({ "ok": ok, "failed": failed })).into_response())
}

/// `GET /api/labels`
pub async fn labels(
    State(state): State<Arc<AppState>>,
    session: Session,
) -> Result<Response, ApiError> {
    let mut client = client(&state, &session)?;
    let response = client
        .list_labels(ListLabelsRequest {})
        .await
        .map_err(grpc)?
        .into_inner();
    let labels: Vec<Value> = response
        .labels
        .iter()
        .map(|entry| {
            let label = entry.label.clone().unwrap_or_default();
            json!({
                "name": label.name,
                "color": label.color,
                "move_completed_path": label.move_completed_path,
                "download_rate_limit": label.download_rate_limit,
                "upload_rate_limit": label.upload_rate_limit,
                "torrent_count": entry.torrent_count,
                "download_path": entry.download_path,
            })
        })
        .collect();
    Ok(Json(json!({ "labels": labels })).into_response())
}

/// Body of a label creation.
#[derive(Debug, Default, Deserialize)]
pub struct LabelCreate {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub color: String,
}

/// `POST /api/labels`
pub async fn create_label(
    State(state): State<Arc<AppState>>,
    session: Session,
    Json(body): Json<LabelCreate>,
) -> Result<Response, ApiError> {
    writable(&state, &session)?;
    let name = body.name.trim().to_ascii_lowercase();
    if name.is_empty() {
        return Err(ApiError::bad("label name must not be empty"));
    }
    if name.chars().count() > 64 {
        return Err(ApiError::bad("label name is too long"));
    }
    let color = if body.color.trim().is_empty() {
        "#2f81f7".to_owned()
    } else {
        body.color.trim().to_owned()
    };
    let mut client = client(&state, &session)?;
    client
        .create_label(CreateLabelRequest {
            label: Some(Label {
                name: name.clone(),
                color,
                ..Label::default()
            }),
        })
        .await
        .map_err(grpc)?;
    Ok((StatusCode::CREATED, Json(json!({ "name": name }))).into_response())
}

/// `DELETE /api/labels/{name}`
pub async fn delete_label(
    State(state): State<Arc<AppState>>,
    session: Session,
    Path(name): Path<String>,
) -> Result<Response, ApiError> {
    writable(&state, &session)?;
    let mut client = client(&state, &session)?;
    let response = client
        .delete_label(DeleteLabelRequest { name: name.clone() })
        .await
        .map_err(grpc)?
        .into_inner();
    Ok(Json(json!({
        "name": name,
        "removed": response.removed,
        "cleared": response.cleared_assignments,
    }))
    .into_response())
}

#[cfg(test)]
mod tests {
    #[test]
    fn range_header_windows() {
        use super::{ByteRange, RangeError, parse_range};
        assert_eq!(parse_range(None, 100), Ok(None));
        assert_eq!(
            parse_range(Some("bytes=10-19"), 100),
            Ok(Some(ByteRange { start: 10, end: 19 }))
        );
        assert_eq!(
            parse_range(Some("bytes=90-"), 100),
            Ok(Some(ByteRange { start: 90, end: 99 }))
        );
        assert_eq!(
            parse_range(Some("bytes=-10"), 100),
            Ok(Some(ByteRange { start: 90, end: 99 }))
        );
        // A range that runs past the end is clipped to the last byte.
        assert_eq!(
            parse_range(Some("bytes=95-500"), 100),
            Ok(Some(ByteRange { start: 95, end: 99 }))
        );
        assert_eq!(
            parse_range(Some("bytes=100-"), 100),
            Err(RangeError::Unsatisfiable)
        );
        assert_eq!(
            parse_range(Some("bytes=0-1,4-5"), 100),
            Err(RangeError::Malformed)
        );
        assert_eq!(
            parse_range(Some("items=0-1"), 100),
            Err(RangeError::Malformed)
        );
        assert_eq!(
            parse_range(Some("bytes=-0"), 100),
            Err(RangeError::Malformed)
        );
    }

    use super::*;

    #[test]
    fn grpc_codes_map_to_http() {
        assert_eq!(http_status(tonic::Code::NotFound), StatusCode::NOT_FOUND);
        assert_eq!(
            http_status(tonic::Code::InvalidArgument),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            http_status(tonic::Code::AlreadyExists),
            StatusCode::CONFLICT
        );
        assert_eq!(
            http_status(tonic::Code::FailedPrecondition),
            StatusCode::PRECONDITION_FAILED
        );
        assert_eq!(
            http_status(tonic::Code::PermissionDenied),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            http_status(tonic::Code::Unavailable),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[test]
    fn query_names_map_to_the_enums() {
        assert_eq!(
            state_filter("downloading").expect("state"),
            TorrentState::Downloading as i32
        );
        assert_eq!(
            state_filter("").expect("state"),
            TorrentState::Unspecified as i32
        );
        assert!(state_filter("nope").is_err());
        assert_eq!(sort_field("queue").expect("sort"), SortField::Queue as i32);
        assert!(sort_field("bogus").is_err());
    }
}

#[cfg(test)]
mod piece_grid_tests {
    use super::piece_grid;

    #[test]
    fn the_grid_covers_the_pieces_exactly_once() {
        // 4 pieces, 2 present: the cells are 1 piece each at this size.
        let (have, grid) = piece_grid(&[0b0000_0011], 2);
        assert_eq!(have, 2);
        assert_eq!(grid[0], 4);
        assert_eq!(grid[1], 4);
        assert_eq!(grid[2], 0);
    }

    #[test]
    fn padding_bits_are_not_counted() {
        let (have, grid) = piece_grid(&[0xff], 3);
        assert_eq!(have, 3);
        assert_eq!(grid[..3], [4, 4, 4]);
    }
}
