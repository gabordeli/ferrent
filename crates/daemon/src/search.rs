//! Indexer search: a provider trait plus the built-in Internet Archive.
//!
//! Every provider answers the same shape, so the clients do not care where a
//! hit came from. A hit carries either a magnet (when the provider knows the
//! info hash) or a `.torrent` URL that the add path downloads itself; the two
//! land on the same add route.

use std::time::Duration;

/// One search result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchHit {
    pub provider: String,
    pub title: String,
    pub size_bytes: u64,
    pub seeds: u32,
    pub peers: u32,
    pub magnet: String,
    pub torrent_url: String,
    pub details_url: String,
}

/// A search backend.
pub trait SearchProvider: Send + Sync {
    /// Short name the client shows.
    fn name(&self) -> &str;
    /// Runs a query; the error text is shown to the user.
    fn search(&self, query: &str, limit: u32) -> Result<Vec<SearchHit>, String>;
}

/// The providers a daemon exposes today.
#[must_use]
pub fn providers() -> Vec<Box<dyn SearchProvider>> {
    vec![Box::new(InternetArchive)]
}

/// Runs every provider and collects their failures instead of failing the
/// whole search.
#[must_use]
pub fn search_all(
    providers: &[Box<dyn SearchProvider>],
    query: &str,
    limit: u32,
) -> (Vec<SearchHit>, Vec<String>) {
    let mut hits = Vec::new();
    let mut errors = Vec::new();
    for provider in providers {
        match provider.search(query, limit) {
            Ok(mut found) => hits.append(&mut found),
            Err(error) => errors.push(format!("{}: {error}", provider.name())),
        }
    }
    (hits, errors)
}

/// Internet Archive: a legal, keyless index of torrented items.
///
/// The advanced search returns ids; the item metadata names the `.torrent`
/// file, and that is the URL the add path downloads. The lookup runs for the
/// returned rows only, in parallel, so a query does not fan out further.
pub struct InternetArchive;

const IA_SEARCH: &str = "https://archive.org/advancedsearch.php";
const IA_METADATA: &str = "https://archive.org/metadata";
/// The advanced search itself; measured 2026-12-06: it exceeds 8 s under load,
/// and a per-request 8 s cap turned a slow answer into a failed provider.
const IA_SEARCH_TIMEOUT: Duration = Duration::from_secs(20);
/// One item's metadata; a slow item is dropped instead of holding the answer.
const IA_METADATA_TIMEOUT: Duration = Duration::from_secs(6);

impl SearchProvider for InternetArchive {
    fn name(&self) -> &str {
        "internet-archive"
    }

    fn search(&self, query: &str, limit: u32) -> Result<Vec<SearchHit>, String> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let rows = limit.clamp(1, 20);
        let url = format!(
            "{IA_SEARCH}?q={}&fl%5B%5D=identifier&fl%5B%5D=title&fl%5B%5D=item_size&rows={rows}&page=1&output=json",
            encode(query)
        );
        let response = agent(IA_SEARCH_TIMEOUT)
            .get(&url)
            .call()
            .map_err(|error| error.to_string())?;
        let mut body = response.into_body();
        let bytes = body
            .with_config()
            .limit(4 * 1024 * 1024)
            .read_to_vec()
            .map_err(|error| error.to_string())?;
        let body: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|error| format!("invalid JSON: {error}"))?;
        let docs = body
            .pointer("/response/docs")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();

        let mut hits = Vec::new();
        std::thread::scope(|scope| {
            let handles: Vec<_> = docs
                .iter()
                .filter_map(|doc| {
                    let identifier = doc.get("identifier")?.as_str()?.to_owned();
                    let title = doc
                        .get("title")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or(&identifier)
                        .to_owned();
                    let size = doc
                        .get("item_size")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(0);
                    Some(scope.spawn(move || resolve(identifier, title, size)))
                })
                .collect();
            for handle in handles {
                if let Some(hit) = handle.join().ok().flatten() {
                    hits.push(hit);
                }
            }
        });
        Ok(hits)
    }
}

/// Turns one item into a hit, if it actually has a `.torrent` file.
fn resolve(identifier: String, title: String, size: u64) -> Option<SearchHit> {
    let response = agent(IA_METADATA_TIMEOUT)
        .get(format!("{IA_METADATA}/{identifier}"))
        .call()
        .ok()?;
    let mut body = response.into_body();
    let bytes = body
        .with_config()
        .limit(4 * 1024 * 1024)
        .read_to_vec()
        .ok()?;
    let body: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let torrent = body
        .get("files")?
        .as_array()?
        .iter()
        .filter_map(|file| file.get("name")?.as_str())
        .find(|name| name.ends_with(".torrent"))?
        .to_owned();
    Some(SearchHit {
        provider: "internet-archive".to_owned(),
        title,
        size_bytes: size,
        magnet: String::new(),
        torrent_url: format!("https://archive.org/download/{identifier}/{torrent}"),
        details_url: format!("https://archive.org/details/{identifier}"),
        ..SearchHit::default()
    })
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .build()
        .into()
}

/// Largest `.torrent` the add path accepts from an indexer.
const MAX_TORRENT_BYTES: u64 = 8 * 1024 * 1024;

/// Downloads a `.torrent` of a search hit.
///
/// Only http(s) is followed and the body is capped: the URL comes from a
/// provider, but a broken or hostile one must not turn into an unbounded read.
pub fn fetch_torrent(url: &str) -> Result<Vec<u8>, String> {
    let url = url.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("the torrent URL must be http(s)".to_owned());
    }
    let response = agent(IA_SEARCH_TIMEOUT)
        .get(url)
        .call()
        .map_err(|error| error.to_string())?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("the indexer answered {status}"));
    }
    let mut body = response.into_body();
    let bytes = body
        .with_config()
        .limit(MAX_TORRENT_BYTES)
        .read_to_vec()
        .map_err(|error| error.to_string())?;
    if bytes.is_empty() {
        return Err("the indexer sent an empty torrent".to_owned());
    }
    Ok(bytes)
}

/// Percent-encodes the query for the search URL.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                char::from(byte).to_string()
            }
            b' ' => "+".to_owned(),
            other => format!("%{other:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Mock {
        name: &'static str,
        hits: Vec<SearchHit>,
        error: Option<&'static str>,
    }

    impl SearchProvider for Mock {
        fn name(&self) -> &str {
            self.name
        }

        fn search(&self, _query: &str, _limit: u32) -> Result<Vec<SearchHit>, String> {
            match self.error {
                Some(error) => Err(error.to_owned()),
                None => Ok(self.hits.clone()),
            }
        }
    }

    #[test]
    fn a_failing_provider_does_not_hide_the_others() {
        let providers: Vec<Box<dyn SearchProvider>> = vec![
            Box::new(Mock {
                name: "good",
                hits: vec![SearchHit {
                    title: "hit".to_owned(),
                    ..SearchHit::default()
                }],
                error: None,
            }),
            Box::new(Mock {
                name: "bad",
                hits: Vec::new(),
                error: Some("timeout"),
            }),
        ];
        let (hits, errors) = search_all(&providers, "ubuntu", 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(errors, vec!["bad: timeout".to_owned()]);
    }

    #[test]
    fn the_query_is_percent_encoded() {
        assert_eq!(encode("ubuntu 24.04"), "ubuntu+24.04");
        assert_eq!(encode("a&b"), "a%26b");
        assert_eq!(encode("é"), "%C3%A9");
    }
}
