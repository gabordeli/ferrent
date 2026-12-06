//! Indexer search: the state behind the search modal and its two calls.
//!
//! The providers live in the daemon, so the GUI only sends the query and shows
//! what comes back; adding a hit goes through the same add path as a magnet or
//! a downloaded `.torrent`.

use ferrent_protocol::client::AuthClient;
use ferrent_protocol::v1::{AddTorrentRequest, SearchHit as ProtoHit, SearchTorrentsRequest};

/// One search result, as the modal shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub provider: String,
    pub title: String,
    pub size_bytes: u64,
    pub seeds: u32,
    pub peers: u32,
    pub magnet: String,
    pub torrent_url: String,
    pub details_url: String,
}

impl Hit {
    fn from_proto(hit: ProtoHit) -> Self {
        Self {
            provider: hit.provider,
            title: hit.title,
            size_bytes: hit.size_bytes,
            seeds: hit.seeds,
            peers: hit.peers,
            magnet: hit.magnet,
            torrent_url: hit.torrent_url,
            details_url: hit.details_url,
        }
    }

    /// The one-line summary under the title.
    #[must_use]
    pub fn meta(&self) -> String {
        let mut meta = format!(
            "{} · {} · {} seed / {} peer",
            self.provider,
            crate::table::format_size(self.size_bytes),
            self.seeds,
            self.peers
        );
        if !self.magnet.is_empty() {
            meta.push_str(" · magnet");
        } else if !self.torrent_url.is_empty() {
            meta.push_str(" · .torrent");
        }
        meta
    }

    /// Whether the daemon can queue this hit at all.
    #[must_use]
    pub fn addable(&self) -> bool {
        !self.magnet.trim().is_empty() || !self.torrent_url.trim().is_empty()
    }
}

/// What the modal holds between frames.
#[derive(Debug, Default)]
pub struct SearchState {
    pub query: String,
    pub hits: Vec<Hit>,
    pub errors: Vec<String>,
    pub busy: bool,
    pub message: String,
    /// Indices already queued, so the button can say so.
    pub added: Vec<usize>,
}

impl SearchState {
    /// Forgets the previous result before a new query.
    pub fn reset(&mut self) {
        self.hits.clear();
        self.errors.clear();
        self.added.clear();
        self.message.clear();
    }
}

/// Runs one query through the daemon.
pub async fn run(client: &AuthClient, query: String) -> Result<(Vec<Hit>, Vec<String>), String> {
    let mut client = client.clone();
    let response = client
        .search_torrents(SearchTorrentsRequest { query, limit: 20 })
        .await
        .map_err(|status| format!("{:?}: {}", status.code(), status.message()))?
        .into_inner();
    Ok((
        response.hits.into_iter().map(Hit::from_proto).collect(),
        response.errors,
    ))
}

/// Queues a hit: a magnet goes as-is, otherwise the daemon downloads the
/// `.torrent` the indexer pointed at.
pub async fn add(client: &AuthClient, hit: &Hit) -> Result<u64, String> {
    let mut client = client.clone();
    let response = client
        .add_torrent(AddTorrentRequest {
            name: hit.title.clone(),
            metainfo: Vec::new(),
            save_path: String::new(),
            total_bytes: 0,
            label: String::new(),
            magnet: hit.magnet.clone(),
            sequential: false,
            resume_data: Vec::new(),
            torrent_url: hit.torrent_url.clone(),
        })
        .await
        .map_err(|status| format!("{:?}: {}", status.code(), status.message()))?;
    Ok(response.into_inner().id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proto_hit() -> ProtoHit {
        ProtoHit {
            provider: "internet-archive".to_owned(),
            title: "Some Release".to_owned(),
            size_bytes: 3 * 1024 * 1024,
            seeds: 4,
            peers: 9,
            magnet: String::new(),
            torrent_url: "https://archive.org/download/x/x.torrent".to_owned(),
            details_url: "https://archive.org/details/x".to_owned(),
        }
    }

    #[test]
    fn a_hit_summarises_its_source_and_swarm() {
        let hit = Hit::from_proto(proto_hit());
        assert_eq!(
            hit.meta(),
            "internet-archive · 3.0 MiB · 4 seed / 9 peer · .torrent"
        );
        assert!(hit.addable());
    }

    #[test]
    fn a_hit_without_a_source_cannot_be_added() {
        let mut proto = proto_hit();
        proto.torrent_url.clear();
        let hit = Hit::from_proto(proto);
        assert!(!hit.addable());
    }

    #[test]
    fn a_magnet_hit_says_so() {
        let mut proto = proto_hit();
        proto.magnet = "magnet:?xt=urn:btih:0011".to_owned();
        proto.torrent_url.clear();
        assert!(Hit::from_proto(proto).meta().ends_with("magnet"));
    }

    #[test]
    fn a_new_query_drops_the_previous_result() {
        let mut state = SearchState {
            hits: vec![Hit::from_proto(proto_hit())],
            errors: vec!["x: timeout".to_owned()],
            added: vec![0],
            message: "queued".to_owned(),
            ..SearchState::default()
        };
        state.reset();
        assert!(state.hits.is_empty());
        assert!(state.errors.is_empty());
        assert!(state.added.is_empty());
        assert!(state.message.is_empty());
    }
}
