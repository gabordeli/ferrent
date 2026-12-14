//! `ferrentd`: TLS gRPC daemon with persisted torrent state.

use std::collections::BTreeSet;
use std::env;
use std::error::Error;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrent_daemon::config::{ConfigStore, ResolvedConfig, read_token_file};
use ferrent_daemon::control::TorrentControl;
use ferrent_daemon::labels::LabelState;
use ferrent_daemon::persist;
use ferrent_daemon::rpc::{AppState, TlsMaterial, bind_subjects, serve, spawn_mirror};
use ferrent_daemon::state::{StateMirror, TorrentQuery, fastresume_targets};
use ferrent_daemon::store::{RedbStore, StateStore};
#[cfg(feature = "libtorrent")]
use ferrent_engine::LibtorrentEngine;
#[cfg(not(feature = "libtorrent"))]
use ferrent_engine::MockEngine;
use ferrent_engine::{EngineSettings, TorrentEngine, TorrentId};
use tokio::net::TcpListener;
use tokio::sync::broadcast;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let _telemetry = ferrent_telemetry::init("ferrentd");
    let result = run().await;
    if let Err(error) = &result {
        // A daemon that lost the state lock to a previous instance is an
        // operational event, not a defect.
        if !ferrent_telemetry::is_expected(error.as_ref()) {
            ferrent_telemetry::capture_error(error.as_ref());
        }
    }
    result
}

struct Config {
    store: ConfigStore,
    resolved: ResolvedConfig,
    token: String,
}

/// Whether the daemon can really write into a storage directory.
///
/// `ProtectSystem=strict` hands the service a read-only `/mnt` unless the unit
/// lists it in `ReadWritePaths`; without this probe the only symptom is a
/// download that never leaves 0 %.
fn probe_writable(dir: &std::path::Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let probe = dir.join(".ferrent-write-probe");
    std::fs::write(&probe, b"ok")?;
    std::fs::remove_file(probe)
}

fn load_config() -> Result<Config, Box<dyn Error>> {
    let path = env::var_os("FERRENT_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(ferrent_daemon::platform::default_config_path);
    let store = ConfigStore::load(path)?;
    let resolved = store.resolved()?;
    let token = if let Ok(token) = env::var("FERRENT_TOKEN") {
        token
    } else {
        read_token_file(&resolved.token_file).map_err(|error| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "cannot read token file {}: {error}",
                    resolved.token_file.display()
                ),
            )
        })?
    };
    if token.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "empty API token").into());
    }
    // Windows only: the file inherits %ProgramData%'s ACL, which lets every
    // user read the token. The .deb postinst already installs it 0640.
    ferrent_daemon::platform::harden_secret_file(&resolved.token_file);
    Ok(Config {
        store,
        resolved,
        token,
    })
}

async fn run() -> Result<(), Box<dyn Error>> {
    let started = Instant::now();
    let Config {
        store: config_store,
        resolved,
        token,
    } = load_config()?;
    let auth_users = resolved.auth.users();
    let data_dir = resolved.data_dir;
    let download_dir = resolved.download_dir;
    let bind = resolved.bind;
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

    // A certificate for a non-loopback bind has to name the address it serves:
    // the clients check the host (or IP) they dial against the SAN.
    // ProtectSystem=strict makes a data disk read-only unless the unit lists it
    // in ReadWritePaths; the symptom is a download stuck at 0 % with no error,
    // so the probe says it out loud at startup.
    if let Err(error) = probe_writable(&download_dir) {
        eprintln!(
            "download_dir {} is not writable: {error} (check ReadWritePaths in the unit)",
            download_dir.display()
        );
    }
    let tls = TlsMaterial::load_or_generate_named(&data_dir, &bind_subjects(&bind))?;
    let mut store = RedbStore::open(data_dir.join("state.redb"))?;
    let (mut persisted, quarantined) = persist::load_torrents_quarantining(&mut store)?;
    let queue_order = persist::load_queue_order(&store)?;
    order_for_restore(&mut persisted, &queue_order);
    let labels = LabelState::load(&store, &persisted)?;
    let restored_count = persisted.len();
    println!(
        "engine={}",
        if cfg!(feature = "libtorrent") {
            "libtorrent"
        } else {
            "mock"
        }
    );

    #[cfg(feature = "libtorrent")]
    let mut engine: Box<dyn TorrentEngine> = Box::new(LibtorrentEngine::new(settings));
    #[cfg(not(feature = "libtorrent"))]
    let mut engine: Box<dyn TorrentEngine> = {
        let mut engine = MockEngine::new();
        engine.set_settings(settings);
        Box::new(engine)
    };

    let events = engine.subscribe();
    let mirror = Arc::new(StateMirror::new());
    let (watch, _) = broadcast::channel(1024);
    let _mirror_task = spawn_mirror(Arc::clone(&mirror), events, watch.clone());

    let mut control = TorrentControl::default();
    let mut restored_ids: Vec<TorrentId> = Vec::with_capacity(persisted.len());
    let mut paused_ids: Vec<TorrentId> = Vec::new();
    let mut magnet_ids: Vec<TorrentId> = Vec::new();
    for torrent in persisted {
        let id = torrent.id;
        let paused_by_user = torrent.paused_by_user;
        // A record whose metainfo is still the magnet URI waits for the sweep.
        let magnet = torrent.magnet_uri().is_some();
        // The add itself carries the flag: pausing right after the add races
        // with the session's queue and the pause can be lost (FERRENT-81).
        if let Err(error) = engine.restore_torrent(id, torrent.into_add_torrent(), paused_by_user) {
            eprintln!("failed to restore torrent {id}: {error}");
            continue;
        }
        if paused_by_user {
            control.set_user(id, true);
            paused_ids.push(id);
        }
        if magnet {
            magnet_ids.push(id);
        }
        restored_ids.push(id);
    }

    // A complete torrent can be picked up by the session right after the add,
    // before the paused flag lands: uploading 489 restored torrents after an
    // upgrade is exactly that race. Sweep once so a restart never leaves a
    // torrent running while the pause authority says paused (FERRENT-81).
    for id in &paused_ids {
        if let Err(error) = ferrent_daemon::rpc::pause_settled(&mut *engine, *id) {
            eprintln!("failed to keep restored torrent {id} paused: {error}");
        }
    }

    // Renames live beside the add-time name; loading them before the mirror is
    // seeded keeps the listing right on the first frame after a restart.
    let display_names = persist::load_display_names(&store).unwrap_or_else(|error| {
        eprintln!("failed to load display names: {error}");
        std::collections::BTreeMap::new()
    });
    let store: Box<dyn StateStore> = Box::new(store);
    // The trace task follows the same engine stream as the mirror, so the
    // subscription must exist before the sender moves into the state.
    let event_log_rx = watch.subscribe();
    let state = Arc::new(AppState::new(
        engine,
        mirror,
        watch,
        store,
        config_store,
        control,
        labels,
        token,
        data_dir.clone(),
    ));
    let _event_log = ferrent_daemon::eventlog::spawn_event_log(Arc::clone(&state), event_log_rx);
    // Magnet records restored from their URI keep fetching metadata; the sweep
    // stores the blob once it arrives.
    for id in magnet_ids {
        state.track_magnet(id);
    }
    let _magnet_sweep = ferrent_daemon::magnet::spawn(Arc::clone(&state));
    let _extractor = ferrent_daemon::extract::spawn(Arc::clone(&state));
    // The token file's token is the built-in admin; configured users add
    // their own identities and roles on top of it.
    if !auth_users.is_empty() {
        println!("auth_users={}", auth_users.len());
        state.set_users(auth_users);
    }

    // The table is seeded from the status captured right after each add, and a
    // torrent added with the paused flag reports "downloading" for a moment
    // before libtorrent applies it. Refresh once so a restored paused torrent
    // is shown as paused (and a pause RPC is not needed just to fix the table).
    state.apply_display_names(display_names);
    if let Err(error) = state.refresh_mirror(restored_ids).await {
        eprintln!("failed to refresh the restored state: {error}");
    }
    // Complete torrents are already notified; a restore can emit a fresh
    // Finished event, and without this marker the first restart after an
    // upgrade would send one duplicate per old torrent.
    if let Err(error) = state.seed_finished_notifications().await {
        eprintln!("failed to seed finished notifications: {error}");
    }

    // libtorrent processes the adds asynchronously, so a complete torrent can
    // still pop up as seeding long after the one-shot sweep above: keep
    // checking the user-paused ones for the first two minutes of uptime.
    {
        let sweep_state = Arc::clone(&state);
        let sweep_ids = paused_ids.clone();
        tokio::spawn(async move {
            for pass in 0..12u32 {
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                let state = Arc::clone(&sweep_state);
                let ids = sweep_ids.clone();
                let running = tokio::task::spawn_blocking(move || {
                    let mut engine = state.engine.lock().expect("engine mutex poisoned");
                    // A user resume during the sweep window must win: only the
                    // torrents still paused by the user get re-paused.
                    let user_paused: std::collections::BTreeSet<u64> = state
                        .control
                        .lock()
                        .expect("pause control mutex poisoned")
                        .user_paused()
                        .collect();
                    let mut running = 0usize;
                    for id in ids {
                        if !user_paused.contains(&id) {
                            continue;
                        }
                        let paused = matches!(
                            engine.status(id),
                            Ok(status) if status.state == ferrent_engine::TorrentState::Paused
                        );
                        if !paused {
                            running += 1;
                        }
                        let _ = ferrent_daemon::rpc::pause_settled(&mut **engine, id);
                    }
                    running
                })
                .await
                .unwrap_or(0);
                if running == 0 {
                    break;
                }
                eprintln!("pause sweep {pass}: re-paused {running} restored torrents");
            }
        });
    }

    let listener = TcpListener::bind(&bind).await?;
    let local = listener.local_addr()?;
    println!("ferrentd listening on https://{local}");
    println!("restored_torrents={restored_count}");
    if !quarantined.is_empty() {
        println!("quarantined_records={}", quarantined.len());
        for record in &quarantined {
            println!("quarantined={} reason={}", record.key, record.reason);
        }
    }
    println!("download_dir={}", download_dir.display());
    println!("startup_ms={:.1}", started.elapsed().as_secs_f64() * 1000.0);
    println!("TLS fingerprint: {}", tls.fingerprint);
    println!(
        "CA certificate: {}",
        data_dir.join("tls-cert.pem").display()
    );

    tokio::select! {
        result = serve(listener, Arc::clone(&state), &tls) => result?,
        signal = shutdown_signal() => {
            signal?;
            println!("ferrentd shutting down; saving fastresume...");
            save_fastresumes(Arc::clone(&state)).await;
        }
    }

    Ok(())
}

async fn shutdown_signal() -> Result<(), Box<dyn Error>> {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result?,
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await?;
    Ok(())
}

async fn save_fastresumes(state: Arc<AppState>) {
    let snapshot = state.mirror_handle().query(&TorrentQuery {
        sort: ferrent_daemon::state::TorrentSort::Queue,
        ..TorrentQuery::default()
    });
    let order: Vec<u64> = snapshot.iter().map(|torrent| torrent.id).collect();
    let (ids, checking) = fastresume_targets(&snapshot);

    let engine = state.engine_handle();
    let store = state.store_handle();
    let _ = tokio::task::spawn_blocking(move || {
        let mut engine = engine.lock().expect("engine mutex poisoned");
        if checking > 0 {
            println!("fastresume: keeping the previous blob for {checking} checking torrent(s)");
        }
        for id in &ids {
            let _ = engine.request_resume_data(*id);
        }

        let mut remaining: BTreeSet<u64> = ids.iter().copied().collect();
        let mut entries = Vec::with_capacity(ids.len());
        let deadline = Instant::now() + Duration::from_secs(30);
        while !remaining.is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
            for id in remaining.clone() {
                if let Ok(Some(data)) = engine.take_resume_data(id) {
                    remaining.remove(&id);
                    entries.push((id, data));
                }
            }
        }
        if !remaining.is_empty() {
            eprintln!(
                "fastresume missing for {} of {} torrents",
                remaining.len(),
                ids.len()
            );
        }

        let mut store = store.lock().expect("state store mutex poisoned");
        if let Err(error) = persist::save_fastresumes(&mut **store, &entries) {
            eprintln!("failed to save fastresume: {error}");
        } else {
            println!(
                "saved fastresume for {} of {} torrents",
                entries.len(),
                ids.len()
            );
        }
        if let Err(error) = persist::save_queue_order(&mut **store, &order) {
            eprintln!("failed to save queue order: {error}");
        }
    })
    .await;
}

/// Restores torrents in the persisted queue order, so libtorrent reassigns the
/// same positions; ids missing from the record keep their id order at the end.
fn order_for_restore(torrents: &mut [persist::PersistedTorrent], order: &[u64]) {
    let rank: std::collections::BTreeMap<u64, usize> = order
        .iter()
        .enumerate()
        .map(|(rank, id)| (*id, rank))
        .collect();
    torrents.sort_by_key(|torrent| {
        (
            rank.get(&torrent.id).copied().unwrap_or(usize::MAX),
            torrent.id,
        )
    });
}
