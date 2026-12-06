#![cfg(unix)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use ferrent_daemon::config::ConfigStore;
use ferrent_daemon::control::TorrentControl;
use ferrent_daemon::labels::LabelState;
use ferrent_daemon::rpc::{AppState, TlsMaterial, serve, spawn_mirror};
use ferrent_daemon::state::StateMirror;
use ferrent_daemon::store::{MemoryStore, StateStore};
use ferrent_engine::{MockEngine, TorrentEngine};
use ferrent_protocol::client::connect;
use ferrent_protocol::v1::watch_response::Event as WatchEvent;
use ferrent_protocol::v1::{
    AddTorrentRequest, CreateLabelRequest, DeleteLabelRequest, GetConfigRequest, GetTorrentRequest,
    ImportPreviewRequest, ImportStateRequest, Label as ProtoLabel, ListEventsRequest,
    ListLabelsRequest, ListTorrentsRequest, PauseTorrentRequest, RemoveTorrentRequest,
    ResumeTorrentRequest, SetConfigRequest, SetFilePrioritiesRequest, SetTorrentLabelRequest,
    SetTorrentLimitsRequest, SortField, TorrentState, WatchRequest,
};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

struct TestServer {
    addr: SocketAddr,
    tls: TlsMaterial,
    server: JoinHandle<()>,
    mirror: JoinHandle<()>,
}

impl TestServer {
    fn uri(&self) -> String {
        format!("https://localhost:{}", self.addr.port())
    }

    fn shutdown(self) {
        self.server.abort();
        self.mirror.abort();
    }
}

async fn start_server(token: &str) -> TestServer {
    let mock = MockEngine::new();
    let events = mock.subscribe();
    let engine: Box<dyn TorrentEngine> = Box::new(mock);
    let mirror = Arc::new(StateMirror::new());
    let (watch, _) = broadcast::channel(64);
    let mirror_task = spawn_mirror(Arc::clone(&mirror), events, watch.clone());
    let store: Box<dyn StateStore> = Box::new(MemoryStore::new());
    let state = Arc::new(AppState::new(
        engine,
        mirror,
        watch,
        store,
        ConfigStore::default(),
        TorrentControl::default(),
        LabelState::default(),
        token,
        std::path::PathBuf::from("."),
    ));

    let tls = TlsMaterial::generate().expect("generate TLS material");
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test listener");
    let addr = listener.local_addr().expect("listener addr");
    let server_tls = tls.clone();
    let server = tokio::spawn(async move {
        serve(listener, state, &server_tls).await.expect("serve");
    });

    TestServer {
        addr,
        tls,
        server,
        mirror: mirror_task,
    }
}

fn list_request() -> ListTorrentsRequest {
    ListTorrentsRequest {
        filter: String::new(),
        sort: SortField::Id as i32,
        descending: false,
        offset: 0,
        limit: 10,
        state_filter: 0,
        label_filter: String::new(),
    }
}

/// The table is fed by the mirror task, so an import is visible a moment
/// after the RPC returns; poll instead of racing the event loop.
async fn wait_for_list(
    client: &mut ferrent_protocol::client::AuthClient,
    expected: usize,
    paused: bool,
) -> ferrent_protocol::v1::ListTorrentsResponse {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let list = client
            .list_torrents(list_request())
            .await
            .expect("list")
            .into_inner();
        let ready = list.torrents.len() == expected
            && (!paused
                || list
                    .torrents
                    .iter()
                    .all(|torrent| torrent.state == TorrentState::Paused as i32));
        if ready || std::time::Instant::now() > deadline {
            return list;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn tls_auth_and_crud() {
    let server = start_server("secret").await;
    let mut client = connect(&server.uri(), &server.tls.cert_pem, "secret")
        .await
        .expect("connect");

    let added = client
        .add_torrent(AddTorrentRequest {
            name: "test".to_owned(),
            metainfo: Vec::new(),
            save_path: "/tmp".to_owned(),
            total_bytes: 123,
            label: String::new(),
            magnet: String::new(),
            sequential: false,
            resume_data: Vec::new(),
            torrent_url: String::new(),
        })
        .await
        .expect("add")
        .into_inner();
    assert!(!added.duplicate);

    let duplicate = client
        .add_torrent(AddTorrentRequest {
            name: "test".to_owned(),
            metainfo: Vec::new(),
            save_path: "/tmp".to_owned(),
            total_bytes: 123,
            label: String::new(),
            magnet: String::new(),
            sequential: false,
            resume_data: Vec::new(),
            torrent_url: String::new(),
        })
        .await
        .expect("duplicate add")
        .into_inner();
    assert!(duplicate.duplicate);
    assert_eq!(duplicate.id, added.id);

    tokio::time::sleep(Duration::from_millis(150)).await;

    let list = client
        .list_torrents(list_request())
        .await
        .expect("list")
        .into_inner();
    assert_eq!(list.total, 1);
    assert_eq!(list.torrents.len(), 1);
    assert_eq!(list.torrents[0].name, "test");
    assert_eq!(list.torrents[0].infohash.len(), 40);

    client
        .pause_torrent(PauseTorrentRequest { id: added.id })
        .await
        .expect("pause");
    tokio::time::sleep(Duration::from_millis(150)).await;
    let paused = client
        .get_torrent(GetTorrentRequest { id: added.id })
        .await
        .expect("get paused")
        .into_inner()
        .torrent
        .expect("torrent");
    assert_eq!(paused.state, TorrentState::Paused as i32);
    assert_ne!(paused.pause_reasons & 1, 0, "manual pause must be visible");

    client
        .resume_torrent(ResumeTorrentRequest { id: added.id })
        .await
        .expect("resume");
    let resumed = client
        .get_torrent(GetTorrentRequest { id: added.id })
        .await
        .expect("get resumed")
        .into_inner()
        .torrent
        .expect("torrent");
    assert_eq!(resumed.pause_reasons, 0);
    client
        .remove_torrent(RemoveTorrentRequest {
            id: added.id,
            delete_files: false,
        })
        .await
        .expect("remove");
    tokio::time::sleep(Duration::from_millis(150)).await;
    let error = client
        .get_torrent(GetTorrentRequest { id: added.id })
        .await
        .expect_err("removed torrent");
    assert_eq!(error.code(), tonic::Code::NotFound);

    server.shutdown();
}

#[tokio::test]
async fn session_add_paused_pauses_a_new_torrent() {
    let server = start_server("secret").await;
    let mut client = connect(&server.uri(), &server.tls.cert_pem, "secret")
        .await
        .expect("connect");

    let initial = client
        .get_config(GetConfigRequest {})
        .await
        .expect("get config")
        .into_inner();
    client
        .set_config(SetConfigRequest {
            toml: "[session]\nadd_paused = true\n".to_owned(),
            revision: initial.revision,
        })
        .await
        .expect("set config");

    let added = client
        .add_torrent(AddTorrentRequest {
            name: "paused-by-default".to_owned(),
            metainfo: Vec::new(),
            save_path: "/tmp".to_owned(),
            total_bytes: 123,
            label: String::new(),
            magnet: String::new(),
            sequential: false,
            resume_data: Vec::new(),
            torrent_url: String::new(),
        })
        .await
        .expect("add")
        .into_inner();
    tokio::time::sleep(Duration::from_millis(150)).await;

    let torrent = client
        .get_torrent(GetTorrentRequest { id: added.id })
        .await
        .expect("get torrent")
        .into_inner()
        .torrent
        .expect("torrent");
    assert_eq!(torrent.state, TorrentState::Paused as i32);
    assert_ne!(
        torrent.pause_reasons & 1,
        0,
        "the global default is recorded as a user pause"
    );

    server.shutdown();
}

#[tokio::test]
async fn the_event_trace_records_an_add() {
    let server = start_server("secret").await;
    let mut client = connect(&server.uri(), &server.tls.cert_pem, "secret")
        .await
        .expect("connect");

    let added = client
        .add_torrent(AddTorrentRequest {
            name: "traced-add".to_owned(),
            metainfo: Vec::new(),
            save_path: String::new(),
            total_bytes: 42,
            label: String::new(),
            magnet: String::new(),
            sequential: false,
            resume_data: Vec::new(),
            torrent_url: String::new(),
        })
        .await
        .expect("add")
        .into_inner();

    let events = client
        .list_events(ListEventsRequest {
            limit: 10,
            kind: String::new(),
            torrent_id: added.id,
        })
        .await
        .expect("list events")
        .into_inner()
        .events;
    assert!(
        events
            .iter()
            .any(|event| event.kind == "added" && event.name == "traced-add"),
        "the trace keeps the add: {events:?}"
    );

    let only_moves = client
        .list_events(ListEventsRequest {
            limit: 10,
            kind: "move".to_owned(),
            torrent_id: added.id,
        })
        .await
        .expect("list events")
        .into_inner()
        .events;
    assert!(
        only_moves.iter().all(|event| event.kind == "move"),
        "the kind filter narrows the trace"
    );

    server.shutdown();
}

#[tokio::test]
async fn label_crud_assignment_and_filter() {
    let server = start_server("secret").await;
    let mut client = connect(&server.uri(), &server.tls.cert_pem, "secret")
        .await
        .expect("connect");

    client
        .create_label(CreateLabelRequest {
            label: Some(ProtoLabel {
                name: "Movies".to_owned(),
                color: "#1677F2".to_owned(),
                move_completed_path: "/tmp/movies".to_owned(),
                download_rate_limit: 1024,
                upload_rate_limit: 512,
                connections_limit: 20,
                upload_slots_limit: 4,
                match_trackers: Vec::new(),
                match_name: "^auto-".to_owned(),
            }),
        })
        .await
        .expect("create label");

    let labels = client
        .list_labels(ListLabelsRequest {})
        .await
        .expect("list labels")
        .into_inner();
    assert_eq!(labels.labels.len(), 1);
    assert_eq!(
        labels.labels[0].label.as_ref().expect("label").name,
        "movies"
    );
    assert_eq!(labels.labels[0].torrent_count, 0);

    let auto = client
        .add_torrent(AddTorrentRequest {
            name: "auto-one".to_owned(),
            metainfo: vec![1],
            save_path: "/tmp".to_owned(),
            total_bytes: 1,
            label: String::new(),
            magnet: String::new(),
            sequential: false,
            resume_data: Vec::new(),
            torrent_url: String::new(),
        })
        .await
        .expect("add auto")
        .into_inner();
    let other = client
        .add_torrent(AddTorrentRequest {
            name: "other".to_owned(),
            metainfo: vec![2],
            save_path: "/tmp".to_owned(),
            total_bytes: 1,
            label: String::new(),
            magnet: String::new(),
            sequential: false,
            resume_data: Vec::new(),
            torrent_url: String::new(),
        })
        .await
        .expect("add other")
        .into_inner();
    tokio::time::sleep(Duration::from_millis(150)).await;

    let auto_torrent = client
        .get_torrent(GetTorrentRequest { id: auto.id })
        .await
        .expect("get auto")
        .into_inner()
        .torrent
        .expect("auto torrent");
    assert_eq!(auto_torrent.label, "movies");

    client
        .create_label(CreateLabelRequest {
            label: Some(ProtoLabel {
                name: "AutoOther".to_owned(),
                match_name: "^other$".to_owned(),
                ..ProtoLabel::default()
            }),
        })
        .await
        .expect("create auto-other label");
    let other_torrent = client
        .get_torrent(GetTorrentRequest { id: other.id })
        .await
        .expect("get other")
        .into_inner()
        .torrent
        .expect("other torrent");
    assert_eq!(other_torrent.label, "autoother");

    client
        .set_torrent_label(SetTorrentLabelRequest {
            id: other.id,
            label: "movies".to_owned(),
        })
        .await
        .expect("set label");
    let page = client
        .list_torrents(ListTorrentsRequest {
            label_filter: "movies".to_owned(),
            ..list_request()
        })
        .await
        .expect("list label")
        .into_inner();
    assert_eq!(page.total, 2);
    assert!(
        page.torrents
            .iter()
            .all(|torrent| torrent.label == "movies")
    );

    client
        .set_torrent_limits(SetTorrentLimitsRequest {
            id: other.id,
            download_rate_limit: 2048,
            upload_rate_limit: 1024,
            connections_limit: 30,
            upload_slots_limit: 5,
            clear: false,
        })
        .await
        .expect("set limits");

    let deleted = client
        .delete_label(DeleteLabelRequest {
            name: "movies".to_owned(),
        })
        .await
        .expect("delete label")
        .into_inner();
    assert!(deleted.removed);
    assert_eq!(deleted.cleared_assignments, 2);
    let other_torrent = client
        .get_torrent(GetTorrentRequest { id: other.id })
        .await
        .expect("get other")
        .into_inner()
        .torrent
        .expect("other torrent");
    assert!(other_torrent.label.is_empty());

    server.shutdown();
}

#[tokio::test]
async fn wrong_token_is_unauthenticated() {
    let server = start_server("secret").await;
    let mut client = connect(&server.uri(), &server.tls.cert_pem, "wrong")
        .await
        .expect("connect");

    let error = client
        .list_torrents(list_request())
        .await
        .expect_err("wrong token");
    assert_eq!(error.code(), tonic::Code::Unauthenticated);

    server.shutdown();
}

#[tokio::test]
async fn wrong_ca_fails_the_handshake() {
    let server = start_server("secret").await;
    let other = TlsMaterial::generate().expect("other TLS material");

    let result = connect(&server.uri(), &other.cert_pem, "secret").await;
    assert!(result.is_err(), "a different CA must fail");
    let error = result
        .err()
        .unwrap_or_else(|| panic!("a different CA unexpectedly connected"));
    assert!(!error.to_string().is_empty());

    server.shutdown();
}

#[tokio::test]
async fn watch_streams_added_and_stays_idle() {
    let server = start_server("secret").await;
    let mut client = connect(&server.uri(), &server.tls.cert_pem, "secret")
        .await
        .expect("connect");

    let mut stream = client
        .watch(WatchRequest {})
        .await
        .expect("watch")
        .into_inner();

    client
        .add_torrent(AddTorrentRequest {
            name: "watched".to_owned(),
            metainfo: Vec::new(),
            save_path: "/tmp".to_owned(),
            total_bytes: 1,
            label: String::new(),
            magnet: String::new(),
            sequential: false,
            resume_data: Vec::new(),
            torrent_url: String::new(),
        })
        .await
        .expect("add");

    let response = tokio::time::timeout(Duration::from_secs(1), stream.message())
        .await
        .expect("watch event timeout")
        .expect("watch stream");
    let event = response.expect("watch message");
    match event.event {
        Some(WatchEvent::Added(torrent)) => assert_eq!(torrent.name, "watched"),
        other => panic!("unexpected watch event: {other:?}"),
    }

    let idle = tokio::time::timeout(Duration::from_millis(500), stream.message()).await;
    assert!(idle.is_err(), "expected no idle event, got {idle:?}");

    server.shutdown();
}

#[tokio::test]
async fn config_roundtrip_and_revision_conflict() {
    let server = start_server("secret").await;
    let mut client = connect(&server.uri(), &server.tls.cert_pem, "secret")
        .await
        .expect("connect");

    let initial = client
        .get_config(GetConfigRequest {})
        .await
        .expect("get config")
        .into_inner();
    assert_eq!(initial.revision, 0);
    assert!(initial.toml.is_empty());

    let text = "# keep\nbind = \"127.0.0.1:50051\"\n[session]\ndownload_rate_limit = 1024\n";
    let updated = client
        .set_config(SetConfigRequest {
            toml: text.to_owned(),
            revision: initial.revision,
        })
        .await
        .expect("set config")
        .into_inner();
    assert_eq!(updated.revision, 1);

    let fetched = client
        .get_config(GetConfigRequest {})
        .await
        .expect("get config")
        .into_inner();
    assert_eq!(fetched.revision, 1);
    assert_eq!(fetched.toml, text);

    let stale = client
        .set_config(SetConfigRequest {
            toml: "bind = \"127.0.0.1:50052\"\n".to_owned(),
            revision: 0,
        })
        .await
        .expect_err("stale revision");
    assert_eq!(stale.code(), tonic::Code::Aborted);

    let invalid = client
        .set_config(SetConfigRequest {
            toml: "[session]\nnope = 1\n".to_owned(),
            revision: 1,
        })
        .await
        .expect_err("invalid config");
    assert_eq!(invalid.code(), tonic::Code::InvalidArgument);

    let after = client
        .get_config(GetConfigRequest {})
        .await
        .expect("get config")
        .into_inner();
    assert_eq!(after.revision, 1);
    assert_eq!(after.toml, text);

    server.shutdown();
}

#[tokio::test]
async fn watch_streams_config_changes() {
    let server = start_server("secret").await;
    let mut client = connect(&server.uri(), &server.tls.cert_pem, "secret")
        .await
        .expect("connect");

    let mut stream = client
        .watch(WatchRequest {})
        .await
        .expect("watch")
        .into_inner();

    client
        .set_config(SetConfigRequest {
            toml: "bind = \"127.0.0.1:50051\"\n".to_owned(),
            revision: 0,
        })
        .await
        .expect("set config");

    let response = tokio::time::timeout(Duration::from_secs(1), stream.message())
        .await
        .expect("config event timeout")
        .expect("watch stream");
    let event = response.expect("watch message");
    match event.event {
        Some(WatchEvent::ConfigChanged(change)) => assert_eq!(change.revision, 1),
        other => panic!("unexpected watch event: {other:?}"),
    }

    server.shutdown();
}

#[tokio::test]
async fn file_priorities_are_validated_against_the_file_count() {
    let server = start_server("secret").await;
    let mut client = connect(&server.uri(), &server.tls.cert_pem, "secret")
        .await
        .expect("connect");

    let added = client
        .add_torrent(AddTorrentRequest {
            name: "prio".to_owned(),
            metainfo: Vec::new(),
            save_path: "/tmp".to_owned(),
            total_bytes: 10,
            label: String::new(),
            magnet: String::new(),
            sequential: false,
            resume_data: Vec::new(),
            torrent_url: String::new(),
        })
        .await
        .expect("add")
        .into_inner();

    // The mock engine reports one file, so a two-entry list is a mismatch.
    let error = client
        .set_file_priorities(SetFilePrioritiesRequest {
            id: added.id,
            priorities: vec![4, 4],
        })
        .await
        .expect_err("a mismatched list must be rejected");
    assert_eq!(error.code(), tonic::Code::InvalidArgument);

    let files = client
        .set_file_priorities(SetFilePrioritiesRequest {
            id: added.id,
            priorities: vec![7],
        })
        .await
        .expect("a one-entry list matches the mock's single file")
        .into_inner()
        .files;
    assert_eq!(files.len(), 1);

    server.shutdown();
}

#[tokio::test]
async fn garbage_on_the_tls_port_does_not_kill_the_server() {
    let server = start_server("secret").await;

    // Plain bytes where the TLS handshake is expected: the acceptor fails, the
    // server must keep serving instead of taking the process down with it.
    {
        use std::io::Write as _;
        let mut socket = std::net::TcpStream::connect(server.addr).expect("raw connect");
        socket
            .write_all(b"GARBAGE /ferrent.v1.FerrentService/ListTorrents HTTP/1.1\r\n\r\n")
            .expect("write garbage");
        socket.flush().expect("flush");
    }
    tokio::time::sleep(Duration::from_millis(100)).await;

    let mut client = connect(&server.uri(), &server.tls.cert_pem, "secret")
        .await
        .expect("connect after the garbage");
    let listed = client
        .list_torrents(list_request())
        .await
        .expect("list after the garbage")
        .into_inner();
    assert_eq!(listed.total, 0);

    server.shutdown();
}

#[tokio::test]
async fn an_unknown_enum_value_is_tolerated() {
    let server = start_server("secret").await;
    let mut client = connect(&server.uri(), &server.tls.cert_pem, "secret")
        .await
        .expect("connect");

    // 99 is not a SortField variant, 0xdead is not a TorrentState filter:
    // prost hands both through as plain integers.
    let listed = client
        .list_torrents(ListTorrentsRequest {
            filter: String::new(),
            sort: 99,
            descending: true,
            offset: 0,
            limit: 5,
            state_filter: 0xdead,
            label_filter: String::new(),
        })
        .await
        .expect("unknown enum values must not fail the call")
        .into_inner();
    assert_eq!(listed.total, 0);

    server.shutdown();
}

#[tokio::test]
async fn deluge_import_previews_then_commits_paused() {
    let server = start_server("secret").await;
    let mut client = connect(&server.uri(), &server.tls.cert_pem, "secret")
        .await
        .expect("connect");

    let state_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/deluge-state");
    let state_dir = state_dir.display().to_string();
    let preview_request = |state_dir: &str| ImportPreviewRequest {
        source: "deluge".to_owned(),
        state_dir: state_dir.to_owned(),
        config_dir: String::new(),
        options: std::collections::HashMap::new(),
    };

    let preview = client
        .import_preview(preview_request(&state_dir))
        .await
        .expect("preview")
        .into_inner();
    assert_eq!(preview.torrents.len(), 2, "the fixture has two torrents");
    assert_eq!(preview.present, 0);
    assert!(preview.labels.iter().any(|label| label == "movies"));
    assert!(preview.torrents.iter().any(|entry| entry.label == "movies"));
    let previewed_alpha = preview
        .torrents
        .iter()
        .find(|entry| entry.name == "alpha.bin")
        .expect("alpha previewed");
    assert_eq!(previewed_alpha.save_path, "/srv/movies");
    assert_eq!(
        previewed_alpha.trackers,
        ["http://tracker.example/announce"],
        "the preview carries the announce URLs for the filters"
    );

    let imported = client
        .import_state(ImportStateRequest {
            source: "deluge".to_owned(),
            state_dir: state_dir.clone(),
            config_dir: String::new(),
            paused: true,
            info_hashes: Vec::new(),
            options: std::collections::HashMap::new(),
            labels_only: false,
        })
        .await
        .expect("import")
        .into_inner();
    assert_eq!(imported.added, 2);
    assert_eq!(imported.skipped, 0);
    assert_eq!(imported.failed, 0);
    assert_eq!(
        imported.labels_created, 2,
        "the declared labels come with the import"
    );
    let imported_labels = client
        .list_labels(ListLabelsRequest::default())
        .await
        .expect("list labels")
        .into_inner()
        .labels;
    let find_label = |name: &str| {
        imported_labels
            .iter()
            .filter_map(|entry| entry.label.as_ref())
            .find(|label| label.name == name)
            .cloned()
            .unwrap_or_else(|| panic!("label {name} exists"))
    };
    assert_eq!(
        find_label("movies").move_completed_path,
        "/srv/movies",
        "Deluge's move target comes with the label"
    );
    assert_eq!(
        find_label("music").move_completed_path,
        "",
        "a disabled move leaves the target empty"
    );

    // The same directory again: everything is deduplicated by info hash.
    let again = client
        .import_state(ImportStateRequest {
            source: "deluge".to_owned(),
            state_dir: state_dir.clone(),
            config_dir: String::new(),
            paused: true,
            info_hashes: Vec::new(),
            options: std::collections::HashMap::new(),
            labels_only: false,
        })
        .await
        .expect("second import")
        .into_inner();
    assert_eq!(again.added, 0);
    assert_eq!(again.skipped, 2);
    assert_eq!(again.failed, 0);
    assert_eq!(again.labels_created, 0, "the labels already exist");

    // A labels-only run adds nothing, but still reports the label state.
    let labels_only = client
        .import_state(ImportStateRequest {
            source: "deluge".to_owned(),
            state_dir: state_dir.clone(),
            config_dir: String::new(),
            paused: true,
            info_hashes: Vec::new(),
            options: std::collections::HashMap::new(),
            labels_only: true,
        })
        .await
        .expect("labels only")
        .into_inner();
    assert!(labels_only.outcomes.is_empty(), "no torrent is touched");
    assert_eq!(labels_only.added, 0);
    assert_eq!(labels_only.labels_created, 0);

    let list = wait_for_list(&mut client, 2, true).await;
    assert_eq!(list.torrents.len(), 2);
    assert!(
        list.torrents
            .iter()
            .all(|torrent| torrent.state == TorrentState::Paused as i32),
        "the import adds the torrents paused"
    );
    let alpha = list
        .torrents
        .iter()
        .find(|torrent| torrent.name == "alpha.bin")
        .expect("alpha listed");
    assert_eq!(
        alpha.save_path, "/srv/movies",
        "the import keeps Deluge's per-torrent save path"
    );

    // The mock engine's infohash is a synthetic hash of the metainfo, not the
    // BitTorrent info hash, so the preview cannot match it here; libtorrent
    // reports the real one. The dedupe itself is covered by the skips above.
    let preview = client
        .import_preview(preview_request(&state_dir))
        .await
        .expect("preview after import")
        .into_inner();
    assert_eq!(preview.present, 0);

    let labels = client
        .list_labels(ListLabelsRequest {})
        .await
        .expect("labels")
        .into_inner();
    assert!(labels.labels.iter().any(|entry| {
        entry
            .label
            .as_ref()
            .is_some_and(|label| label.name == "movies")
    }));

    server.shutdown();
}

#[tokio::test]
async fn import_state_adds_only_the_selected_torrents() {
    let server = start_server("secret").await;
    let mut client = connect(&server.uri(), &server.tls.cert_pem, "secret")
        .await
        .expect("connect");

    let state_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/deluge-state")
        .display()
        .to_string();

    let imported = client
        .import_state(ImportStateRequest {
            source: "deluge".to_owned(),
            state_dir: state_dir.clone(),
            config_dir: String::new(),
            paused: true,
            info_hashes: vec!["19191f352a43d716d1669ae7c9b82ba336a99e42".to_owned()],
            options: std::collections::HashMap::new(),
            labels_only: false,
        })
        .await
        .expect("import")
        .into_inner();
    assert_eq!(imported.added, 1, "only the selected info hash is added");
    assert_eq!(imported.skipped, 0);
    assert_eq!(imported.failed, 0);

    let list = wait_for_list(&mut client, 1, true).await;
    assert_eq!(list.torrents.len(), 1);
    assert_eq!(list.torrents[0].name, "alpha.bin");

    // A hash the source does not know is reported, not silently dropped.
    let missing = client
        .import_state(ImportStateRequest {
            source: "deluge".to_owned(),
            state_dir,
            config_dir: String::new(),
            paused: true,
            info_hashes: vec!["0".repeat(40)],
            options: std::collections::HashMap::new(),
            labels_only: false,
        })
        .await
        .expect("import missing")
        .into_inner();
    assert_eq!(missing.added, 0);
    assert!(
        missing
            .warnings
            .iter()
            .any(|warning| warning.contains("not in the source")),
        "a selection outside the source is a warning: {:?}",
        missing.warnings
    );

    server.shutdown();
}
