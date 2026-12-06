//! The daemon side of the RSS watcher: fetch each feed on a schedule, add the
//! new `.torrent` items once, and remember what was already seen.
//!
//! State lives in the same redb store as the torrents:
//! `rss-seen:<feed>:<key>` (dedupe), `rss-etag:`/`rss-modified:` (conditional
//! GET), `rss-last:` (last poll, unix seconds), `rss-error:` and `rss-added:`.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ferrent_engine::{AddTorrent, EngineError, TorrentId, TorrentSource};
use ferrent_protocol::v1::RssFeed as ProtoFeed;

use crate::persist::{self, PersistedTorrent};
use crate::rpc::AppState;
use crate::rss;
use crate::store::StoreOp;

/// One feed as reported to the client.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FeedStatus {
    pub url: String,
    pub label: String,
    pub last_poll: u64,
    pub error: String,
    pub added: u64,
    pub seen: u64,
}

impl FeedStatus {
    #[must_use]
    pub fn to_proto(&self) -> ProtoFeed {
        ProtoFeed {
            url: self.url.clone(),
            label: self.label.clone(),
            last_poll: self.last_poll,
            error: self.error.clone(),
            added: self.added,
            seen: self.seen,
        }
    }
}

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or(0)
}

fn seen_key(feed: &str, key: &str) -> String {
    format!("rss-seen:{feed}:{key}")
}

fn meta_key(name: &str, feed: &str) -> String {
    format!("rss-{name}:{feed}")
}

/// One item of a previewed feed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreviewItem {
    pub title: String,
    /// The URL the watcher would download; empty when the item has none.
    pub torrent_url: String,
    /// The item is a torrent and matches a rule (or the feed has no rules).
    pub matched: bool,
    /// Empty when matched, otherwise `not a torrent` or `no rule`.
    pub reason: String,
    /// 1-based index of the winning rule; 0 when the feed has no rules.
    pub rule_index: u32,
    /// The label the winning rule (or the feed) assigns.
    pub rule_label: String,
}

/// A preview fetch: every item, and whether the watcher would add it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreviewReport {
    pub total: u32,
    pub items: Vec<PreviewItem>,
}

/// Classifies parsed items against a feed's rules.
///
/// Mirrors `poll_feed`: a candidate needs a torrent/magnet URL first (unless
/// the feed says every link is a download), then the ordered rules run on the
/// title. The first match wins; no match skips the item. Pure, so it is
/// testable without a network.
#[must_use]
pub fn classify(
    items: Vec<rss::Item>,
    feed: &crate::config::RssFeedConfig,
    rules: &[(regex::Regex, String)],
) -> PreviewReport {
    let total = u32::try_from(items.len()).unwrap_or(u32::MAX);
    let items = items
        .into_iter()
        .map(|item| {
            let torrent_url = item.torrent_url().trim().to_owned();
            let candidate = !torrent_url.is_empty()
                && (feed.links_are_torrents || rss::looks_like_torrent(&torrent_url));
            if !candidate {
                return PreviewItem {
                    title: item.title,
                    torrent_url,
                    matched: false,
                    reason: "not a torrent".to_owned(),
                    rule_index: 0,
                    rule_label: String::new(),
                };
            }
            match feed.rule_for(&item.title, rules) {
                Some((rule_index, label)) => PreviewItem {
                    title: item.title,
                    torrent_url,
                    matched: true,
                    reason: String::new(),
                    rule_index: u32::try_from(rule_index).unwrap_or(u32::MAX),
                    rule_label: label.to_owned(),
                },
                None => PreviewItem {
                    title: item.title,
                    torrent_url,
                    matched: false,
                    reason: "no rule".to_owned(),
                    rule_index: 0,
                    rule_label: String::new(),
                },
            }
        })
        .collect();
    PreviewReport { total, items }
}

impl AppState {
    /// Fetches one feed and reports what the watcher would add from it.
    pub async fn rss_preview(
        &self,
        feed: crate::config::RssFeedConfig,
    ) -> Result<PreviewReport, String> {
        let url = feed.url.trim().to_owned();
        if url.is_empty() {
            return Err("feed URL is empty".to_owned());
        }
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err("feed URL must start with http:// or https://".to_owned());
        }
        let rules = feed.rules()?;
        let target = url.clone();
        let fetched = tokio::task::spawn_blocking(move || {
            rss::fetch(&target, None, None, Duration::from_secs(20))
        })
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| format!("fetch: {error}"))?;
        let items = rss::parse(&fetched.body)?;
        Ok(classify(items, &feed, &rules))
    }
}

impl AppState {
    /// Reads the stored status of every configured feed.
    pub fn rss_status(&self) -> Vec<FeedStatus> {
        let Ok(config) = self.config.resolved() else {
            return Vec::new();
        };
        let store = self.store.lock().expect("state store mutex poisoned");
        config
            .rss
            .feed
            .iter()
            .filter(|feed| feed.enabled)
            .map(|feed| {
                let text = |name: &str| {
                    store
                        .get(&meta_key(name, feed.url.trim()))
                        .ok()
                        .flatten()
                        .and_then(|bytes| String::from_utf8(bytes).ok())
                        .unwrap_or_default()
                };
                FeedStatus {
                    url: feed.url.trim().to_owned(),
                    label: feed.label.clone(),
                    last_poll: text("last").parse().unwrap_or(0),
                    error: text("error"),
                    added: text("added").parse().unwrap_or(0),
                    seen: store
                        .list(&format!("rss-seen:{}:", feed.url.trim()))
                        .map(|entries| entries.len() as u64)
                        .unwrap_or(0),
                }
            })
            .collect()
    }

    /// One polling pass over every enabled feed. Errors stay per feed.
    pub async fn rss_tick(&self) -> Vec<FeedStatus> {
        let Ok(config) = self.config.resolved() else {
            return Vec::new();
        };
        if !config.rss.enabled {
            return Vec::new();
        }
        let mut statuses = Vec::new();
        for feed in config.rss.feed.iter().filter(|feed| feed.enabled) {
            let url = feed.url.trim().to_owned();
            let mut status = FeedStatus {
                url: url.clone(),
                label: feed.label.clone(),
                ..FeedStatus::default()
            };
            // The counter is cumulative across restarts.
            status.added = self
                .store
                .lock()
                .ok()
                .and_then(|store| store.get(&meta_key("added", &url)).ok().flatten())
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .and_then(|text| text.parse().ok())
                .unwrap_or(0);
            match self.poll_feed(feed, &config, &mut status).await {
                Ok(()) => {
                    status.error.clear();
                }
                Err(error) => status.error = error,
            }
            status.last_poll = now_epoch();
            let store_ops = vec![
                StoreOp::Put {
                    key: meta_key("last", &url),
                    value: status.last_poll.to_string().into_bytes(),
                },
                StoreOp::Put {
                    key: meta_key("error", &url),
                    value: status.error.clone().into_bytes(),
                },
                StoreOp::Put {
                    key: meta_key("added", &url),
                    value: status.added.to_string().into_bytes(),
                },
            ];
            if let Ok(mut store) = self.store.lock() {
                let _ = store.batch(store_ops);
            }
            statuses.push(status);
        }
        statuses
    }

    async fn poll_feed(
        &self,
        feed: &crate::config::RssFeedConfig,
        config: &crate::config::ResolvedConfig,
        status: &mut FeedStatus,
    ) -> Result<(), String> {
        let url = feed.url.trim().to_owned();
        let (etag, modified) = {
            let store = self.store.lock().map_err(|_| "store poisoned".to_owned())?;
            let read = |name: &str| {
                store
                    .get(&meta_key(name, &url))
                    .ok()
                    .flatten()
                    .and_then(|bytes| String::from_utf8(bytes).ok())
                    .filter(|value| !value.is_empty())
            };
            (read("etag"), read("modified"))
        };

        let target = url.clone();
        let fetched = tokio::task::spawn_blocking(move || {
            rss::fetch(
                &target,
                etag.as_deref(),
                modified.as_deref(),
                Duration::from_secs(20),
            )
        })
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| format!("fetch: {error}"))?;

        if fetched.not_modified {
            return Ok(());
        }
        let items = rss::parse(&fetched.body)?;
        let rules = feed.rules()?;

        for item in items {
            let torrent_url = item.torrent_url().trim().to_owned();
            if torrent_url.is_empty()
                || !(feed.links_are_torrents || rss::looks_like_torrent(&torrent_url))
            {
                continue;
            }
            let Some((_, label)) = feed.rule_for(&item.title, &rules) else {
                continue;
            };
            let key = seen_key(&url, &item.key());
            let seen = {
                let store = self.store.lock().map_err(|_| "store poisoned".to_owned())?;
                store
                    .get(&key)
                    .ok()
                    .flatten()
                    .and_then(|bytes| String::from_utf8(bytes).ok())
                    .and_then(|text| text.parse::<TorrentId>().ok())
            };
            if let Some(id) = seen {
                // An item added before the feed got its rules keeps running
                // without the rule's label: the list, the counts and the
                // completion move all read the daemon's assignments, so a
                // label that appeared later has to be healed here.
                self.relabel_seen_item(id, label).await;
                continue;
            }
            match self
                .add_rss_item(feed, config, &item, &torrent_url, label)
                .await
            {
                Ok(id) => {
                    status.added += 1;
                    if let Ok(mut store) = self.store.lock() {
                        let _ = store.batch(vec![StoreOp::Put {
                            key,
                            value: id.to_string().into_bytes(),
                        }]);
                    }
                }
                Err(EngineError::AlreadyExists { id }) => {
                    if let Ok(mut store) = self.store.lock() {
                        let _ = store.batch(vec![StoreOp::Put {
                            key,
                            value: id.to_string().into_bytes(),
                        }]);
                    }
                    self.relabel_seen_item(id, label).await;
                }
                Err(EngineError::Rejected { reason }) => {
                    status.error = format!("add {}: {reason}", item.title);
                }
                Err(error) => return Err(format!("add {}: {error}", item.title)),
            }
        }

        if let Ok(mut store) = self.store.lock() {
            let mut ops = vec![
                StoreOp::Put {
                    key: meta_key("etag", &url),
                    value: fetched.etag.unwrap_or_default().into_bytes(),
                },
                StoreOp::Put {
                    key: meta_key("modified", &url),
                    value: fetched.modified.unwrap_or_default().into_bytes(),
                },
            ];
            if ops.len() == 2 {
                ops.truncate(2);
            }
            let _ = store.batch(ops);
        }
        Ok(())
    }

    async fn add_rss_item(
        &self,
        feed: &crate::config::RssFeedConfig,
        config: &crate::config::ResolvedConfig,
        item: &rss::Item,
        torrent_url: &str,
        label: &str,
    ) -> Result<u64, EngineError> {
        let label = label.trim().to_owned();
        if !label.is_empty()
            && self
                .labels
                .lock()
                .expect("label state poisoned")
                .get(&label)
                .is_none()
        {
            return Err(EngineError::Rejected {
                reason: format!("label {label:?} is not defined"),
            });
        }
        let label_move_path = if label.is_empty() {
            None
        } else {
            self.labels
                .lock()
                .expect("label state poisoned")
                .get(&label)
                .and_then(|label| label.move_completed_path.clone())
                .filter(|path| !path.as_os_str().is_empty())
        };
        let save_path = crate::diskguard::paths::download_path(
            config,
            &feed.save_path,
            &label,
            label_move_path.as_deref(),
        )
        .map_err(|reason| EngineError::Rejected { reason })?;

        let source = if torrent_url.starts_with("magnet:") {
            TorrentSource::Magnet(torrent_url.to_owned())
        } else {
            let target = torrent_url.to_owned();
            let bytes = tokio::task::spawn_blocking(move || {
                let agent: ureq::Agent = ureq::Agent::config_builder()
                    .timeout_global(Some(Duration::from_secs(20)))
                    .build()
                    .into();
                let response = agent
                    .get(&target)
                    .call()
                    .map_err(|error| error.to_string())?;
                let status = response.status().as_u16();
                if !(200..300).contains(&status) {
                    return Err(format!("HTTP {status}"));
                }
                response
                    .into_body()
                    .read_to_vec()
                    .map_err(|error| error.to_string())
            })
            .await
            .map_err(|error| EngineError::Rejected {
                reason: error.to_string(),
            })?
            .map_err(|reason| EngineError::Rejected { reason })?;
            TorrentSource::Metainfo(bytes)
        };

        let name = if item.title.is_empty() {
            "rss item".to_owned()
        } else {
            item.title.clone()
        };
        let is_magnet = matches!(source, TorrentSource::Magnet(_));
        let metainfo = match &source {
            TorrentSource::Metainfo(bytes) => bytes.clone(),
            // The URI stands in for the metainfo until the swarm delivers it.
            TorrentSource::Magnet(uri) => uri.clone().into_bytes(),
        };
        let spec = AddTorrent {
            name: name.clone(),
            total_bytes: 0,
            source,
            save_path: save_path.clone(),
            resume_data: None,
        };
        let engine = Arc::clone(&self.engine);
        let id = tokio::task::spawn_blocking(move || {
            let mut engine = engine.lock().expect("engine mutex poisoned");
            engine.add_torrent(spec)
        })
        .await
        .map_err(|error| EngineError::Rejected {
            reason: error.to_string(),
        })??;

        let paused = config.session.add_paused;
        let persisted = PersistedTorrent {
            id,
            name,
            save_path,
            metainfo,
            resume_data: None,
            paused_by_user: paused,
            label: (!label.is_empty()).then(|| label.clone()),
        };
        let store = Arc::clone(&self.store);
        tokio::task::spawn_blocking(move || {
            let mut store = store.lock().expect("state store mutex poisoned");
            persist::save_torrent(&mut **store, &persisted)
        })
        .await
        .map_err(|error| EngineError::Rejected {
            reason: error.to_string(),
        })?
        .map_err(|error| EngineError::Rejected {
            reason: error.to_string(),
        })?;
        if is_magnet {
            self.track_magnet(id);
        }
        // The record alone is not enough: the list, the sidebar counts and
        // the completion move read the daemon's in-memory assignments.
        self.apply_rule_label(id, &label).await;
        if paused {
            self.control
                .lock()
                .expect("pause control mutex poisoned")
                .set_user(id, true);
            let engine = Arc::clone(&self.engine);
            let _ = tokio::task::spawn_blocking(move || {
                let mut engine = engine.lock().expect("engine mutex poisoned");
                crate::rpc::pause_settled(&mut **engine, id)
            })
            .await;
            let store = Arc::clone(&self.store);
            let _ = tokio::task::spawn_blocking(move || {
                let mut store = store.lock().expect("state store mutex poisoned");
                persist::save_paused(&mut **store, id, true)
            })
            .await;
            let _ = self.refresh_mirror(vec![id]).await;
        }
        Ok(id)
    }

    /// Registers a rule's label on a torrent the engine already knows.
    ///
    /// Returns whether the assignment was made. It also persists the label,
    /// so the daemon restart path (`LabelState::load`) agrees with the live
    /// state. An unknown or empty label is a no-op.
    async fn apply_rule_label(&self, id: TorrentId, label: &str) -> bool {
        let label = label.trim();
        if label.is_empty() {
            return false;
        }
        let limits = {
            let mut labels = self.labels.lock().expect("label state poisoned");
            if labels.get(label).is_none() || labels.assign(id, Some(label.to_owned())).is_err() {
                return false;
            }
            labels.limits(id)
        };
        let persisted = label.to_owned();
        let store = Arc::clone(&self.store);
        let _ = tokio::task::spawn_blocking(move || {
            let mut store = store.lock().expect("state store mutex poisoned");
            persist::save_torrent_label(&mut **store, id, Some(persisted.as_str()))
        })
        .await;
        let engine = Arc::clone(&self.engine);
        let _ = tokio::task::spawn_blocking(move || {
            let mut engine = engine.lock().expect("engine mutex poisoned");
            let _ = engine.set_torrent_limits(id, limits);
        })
        .await;
        true
    }

    /// Heals an item the watcher saw earlier: when the feed's rule names a
    /// label the torrent does not have, assign it, and move a finished
    /// torrent into the label's library. A manual label is never replaced.
    async fn relabel_seen_item(&self, id: TorrentId, label: &str) {
        let label = label.trim();
        if label.is_empty() {
            return;
        }
        let (known, unlabelled) = {
            let labels = self.labels.lock().expect("label state poisoned");
            (labels.get(label).is_some(), labels.label(id).is_none())
        };
        if !known || !unlabelled || self.mirror.get(id).is_none() {
            return;
        }
        if !self.apply_rule_label(id, label).await {
            return;
        }
        let finished = self
            .mirror
            .get(id)
            .is_some_and(|status| status.progress >= 1.0);
        if finished {
            self.handle_finished_move(id).await;
        }
    }
}

/// Starts the RSS loop; it re-reads the config every tick so edits apply.
///
/// The first pass runs immediately, so a fresh start picks up new items
/// without waiting a whole poll interval.
pub fn spawn_rss(state: Arc<AppState>) {
    tokio::spawn(async move {
        loop {
            let _ = state.rss_tick().await;
            let poll = state
                .config
                .resolved()
                .map(|config| config.rss.poll_secs.clamp(60, 86_400))
                .unwrap_or(300);
            tokio::time::sleep(Duration::from_secs(poll)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::StateStore;

    use std::path::PathBuf;
    use std::sync::Arc;

    use ferrent_engine::{MockEngine, TorrentEngine};
    use tokio::sync::broadcast;

    use crate::config::{ConfigStore, FileConfig};
    use crate::control::TorrentControl;
    use crate::labels::{Label, LabelState};
    use crate::state::StateMirror;
    use crate::store::MemoryStore;

    #[test]
    fn status_keys_round_trip_through_a_store() {
        let mut store = crate::store::MemoryStore::new();
        store
            .batch(vec![StoreOp::Put {
                key: seen_key("https://f", "g-1"),
                value: b"3".to_vec(),
            }])
            .expect("write");
        assert_eq!(store.list("rss-seen:https://f:").expect("list").len(), 1);
    }

    fn item(title: &str, link: &str, enclosure: &str) -> rss::Item {
        rss::Item {
            title: title.to_owned(),
            id: title.to_owned(),
            link: link.to_owned(),
            enclosure: enclosure.to_owned(),
        }
    }

    fn rule(filter: &str, label: &str) -> crate::config::RssRuleConfig {
        crate::config::RssRuleConfig {
            filter: filter.to_owned(),
            label: label.to_owned(),
        }
    }

    #[test]
    fn preview_applies_the_rules_in_order_and_attributes_the_winner() {
        let items = vec![
            item("The.Godfather [Film (HUN HD)]", "", "https://x/a.torrent"),
            item(
                "A.nemzet.hulyeje.S01 [Sorozat (HUN HD)]",
                "",
                "https://x/b.torrent",
            ),
            item("WowGirls [XXX (Imageset)]", "", "https://x/c.torrent"),
            item("Valami mas [Konyv]", "", "https://x/d.torrent"),
            item("An article", "https://x/page", ""),
        ];
        let feed = crate::config::RssFeedConfig {
            url: "https://x/feed".to_owned(),
            rule: vec![
                rule(r"(?i)\[Film", "filmek"),
                rule(r"(?i)\[Sorozat", "sorozatok"),
                rule(r"(?i)\[XXX", "xxx_pic"),
            ],
            ..crate::config::RssFeedConfig::default()
        };
        let rules = feed.rules().expect("rules");
        let report = classify(items, &feed, &rules);

        assert_eq!(report.total, 5);
        assert!(report.items[0].matched);
        assert_eq!(report.items[0].rule_index, 1);
        assert_eq!(report.items[0].rule_label, "filmek");
        assert_eq!(report.items[1].rule_label, "sorozatok");
        assert_eq!(report.items[2].rule_label, "xxx_pic");
        assert!(!report.items[3].matched);
        assert_eq!(report.items[3].reason, "no rule");
        assert_eq!(report.items[4].reason, "not a torrent");
    }

    #[test]
    fn a_feed_without_rules_accepts_every_torrent_with_the_feed_label() {
        let feed = crate::config::RssFeedConfig {
            url: "https://x/feed".to_owned(),
            label: "movies".to_owned(),
            ..crate::config::RssFeedConfig::default()
        };
        let rules = feed.rules().expect("rules");
        let report = classify(
            vec![item("Anything", "", "https://x/c.torrent")],
            &feed,
            &rules,
        );
        assert!(report.items[0].matched);
        assert_eq!(report.items[0].rule_index, 0);
        assert_eq!(report.items[0].rule_label, "movies");
    }

    #[test]
    fn a_feed_can_accept_script_urls_as_torrents() {
        let feed = crate::config::RssFeedConfig {
            url: "https://ncore.pro/bookmarks/abc".to_owned(),
            links_are_torrents: true,
            rule: vec![rule(r"(?i)\[Film", "filmek")],
            ..crate::config::RssFeedConfig::default()
        };
        let rules = feed.rules().expect("rules");
        let report = classify(
            vec![item(
                "The.Godfather [Film (HUN HD)]",
                "https://ncore.pro/rss_dl.php/id=1/key=2",
                "",
            )],
            &feed,
            &rules,
        );
        assert!(report.items[0].matched);
        assert_eq!(report.items[0].rule_label, "filmek");
    }

    fn labeled_daemon(
        base: &std::path::Path,
        library: PathBuf,
        engine: MockEngine,
        watch: broadcast::Sender<ferrent_engine::EngineEvent>,
    ) -> Arc<AppState> {
        let mut labels = LabelState::default();
        labels
            .upsert(Label {
                name: "xxx_pic".to_owned(),
                move_completed_path: Some(library),
                ..Label::default()
            })
            .expect("label");
        Arc::new(AppState::new(
            Box::new(engine),
            Arc::new(StateMirror::new()),
            watch,
            Box::new(MemoryStore::new()),
            ConfigStore::default(),
            TorrentControl::default(),
            labels,
            "token",
            base.to_path_buf(),
        ))
    }

    #[tokio::test]
    async fn an_rss_add_registers_the_rule_label_for_the_daemon() {
        let base = std::env::temp_dir().join(format!("ferrent-rss-label-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let staging = base.join("_progress");
        let library = base.join("xxx_pic");
        std::fs::create_dir_all(&staging).expect("staging");
        std::fs::create_dir_all(&library).expect("library");
        let config = FileConfig::parse(&format!(
            "download_dir = \"{}\"\n\n[[diskguard.zone]]\npath = \"{}\"\nstaging = true\n",
            base.display(),
            staging.display()
        ))
        .expect("config");
        let config = config
            .resolve(&std::collections::BTreeMap::new())
            .expect("resolve");

        let (watch, _) = broadcast::channel(16);
        let state = labeled_daemon(&base, library, MockEngine::new(), watch);
        let feed = crate::config::RssFeedConfig {
            url: "https://x/feed".to_owned(),
            rule: vec![rule(r"(?i)imageset", "xxx_pic")],
            ..crate::config::RssFeedConfig::default()
        };
        let item = item("WowGirls [XXX (Imageset)]", "", "");

        let id = state
            .add_rss_item(&feed, &config, &item, "magnet:?xt=urn:btih:aaa", "xxx_pic")
            .await
            .expect("add");

        assert_eq!(
            state.labels.lock().expect("labels").label(id),
            Some("xxx_pic"),
            "the list, the counts and the mover read the daemon assignment"
        );
        let stored = state
            .store
            .lock()
            .expect("store")
            .get(&format!("torrent:{id}:label"))
            .expect("get label");
        assert_eq!(stored.as_deref(), Some(b"xxx_pic".as_slice()));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn a_finished_item_seen_before_its_rule_is_labelled_and_moved() {
        let base = std::env::temp_dir().join(format!("ferrent-rss-heal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let staging = base.join("_progress");
        let library = base.join("xxx_pic");
        std::fs::create_dir_all(&staging).expect("staging");
        std::fs::create_dir_all(&library).expect("library");

        let mut engine = MockEngine::new();
        let events = engine.subscribe();
        let id = engine
            .add_torrent(AddTorrent {
                name: "pic".to_owned(),
                total_bytes: 1,
                source: TorrentSource::Magnet("magnet:?xt=urn:btih:bbb".to_owned()),
                save_path: staging.clone(),
                resume_data: None,
            })
            .expect("add");
        engine.advance(id, 1.0, 0, 0).expect("finish");

        let (watch, _) = broadcast::channel(64);
        let state = labeled_daemon(&base, library.clone(), engine, watch.clone());
        let _mirror = crate::rpc::spawn_mirror(Arc::clone(&state.mirror), events, watch);
        let _watcher = crate::rpc::spawn_engine_watcher(Arc::clone(&state));

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while state.mirror.get(id).is_none() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the mirror did not see the torrent"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        state.relabel_seen_item(id, "xxx_pic").await;
        assert_eq!(
            state.labels.lock().expect("labels").label(id),
            Some("xxx_pic")
        );

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let status = state
                .engine
                .lock()
                .expect("engine")
                .status(id)
                .expect("status");
            if status.save_path == library {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the healed label did not move the payload: {status:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let _ = std::fs::remove_dir_all(&base);
    }
}
