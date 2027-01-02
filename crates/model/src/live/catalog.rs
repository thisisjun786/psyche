// SPDX-License-Identifier: AGPL-3.0-only
//! The models a connection says it offers. Nothing here names a model by itself.
use super::{
    Gateway,
    transport::{Carrier, Http},
};
use psys_types::Format;
use serde::Deserialize;
use std::{collections::BTreeSet, io::Read, path::Path, time::Duration};

/// One entry of a provider's own list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offered {
    pub id: String,
    /// The effort levels in the provider's words. `None` if it does not say.
    pub efforts: Option<Vec<String>>,
}

/// What came of asking a connection for its models.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Listing {
    Models(Vec<Offered>),
    /// The connection has no list, or none that can be read. It may still
    /// serve any model.
    Unlisted,
    /// It does not accept the key.
    KeyRefused,
    /// Nothing answered in time.
    Unreachable,
}

/// Long enough for a slow gateway, short enough for someone who waits.
const PATIENCE: Duration = Duration::from_secs(8);
/// Gateways to many providers describe hundreds of models in one reply.
const MAX_LIST: u64 = 8 * 1024 * 1024;
const MAX_ID: usize = 256;

/// A name that a later request can carry on one line.
fn usable(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID
        && !id.contains(char::is_whitespace)
        && !id.contains(char::is_control)
}

/// Keep the first entry of each usable name, in the provider's order.
fn tidy(models: impl IntoIterator<Item = Offered>) -> Vec<Offered> {
    let mut seen = BTreeSet::new();
    models
        .into_iter()
        .filter(|model| usable(&model.id) && seen.insert(model.id.clone()))
        .collect()
}

impl Gateway {
    /// Ask an HTTP connection for its models. This sends one `GET /v1/models`
    /// with the connection's own key and no conversation. `None` when the
    /// connection has no such list or did not answer with one in time.
    pub async fn offered(&self) -> Option<Vec<Offered>> {
        match self.listing().await {
            Listing::Models(models) => Some(models),
            Listing::Unlisted | Listing::KeyRefused | Listing::Unreachable => None,
        }
    }

    /// The same question as [`Self::offered`], with the reason when there is
    /// no list.
    pub async fn listing(&self) -> Listing {
        let Carrier::Http(http) = &self.carrier else {
            return Listing::Unlisted;
        };
        let asked = tokio::time::timeout(PATIENCE, fetch(http, self.format)).await;
        asked.unwrap_or(Listing::Unreachable)
    }
}

async fn fetch(http: &Http, format: Format) -> Listing {
    let paths = ["/messages", "/responses", "/chat/completions"];
    let Some(root) = paths.iter().find_map(|path| http.url.strip_suffix(path)) else {
        return Listing::Unlisted;
    };
    let request = http
        .client
        .get(format!("{root}/models"))
        .headers(http.headers.clone());
    let request = match format {
        Format::Messages => request
            .query(&[("limit", "1000")])
            .header("x-api-key", &http.key)
            .header("anthropic-version", "2023-06-01"),
        Format::Responses => request.header("authorization", &http.key),
    };
    let Ok(mut response) = request.send().await else {
        return Listing::Unreachable;
    };
    // A key can be good for messages and still not for the list (403).
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Listing::KeyRefused;
    }
    if !response.status().is_success() {
        return Listing::Unlisted;
    }
    let mut bytes = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if (bytes.len() + chunk.len()) as u64 <= MAX_LIST => {
                bytes.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            _ => return Listing::Unlisted,
        }
    }
    read_list(&bytes).map_or(Listing::Unlisted, Listing::Models)
}

fn read_list(bytes: &[u8]) -> Option<Vec<Offered>> {
    #[derive(Deserialize)]
    struct List {
        data: Vec<Entry>,
    }
    #[derive(Deserialize)]
    struct Entry {
        id: String,
    }
    let list: List = serde_json::from_slice(bytes).ok()?;
    Some(tidy(list.data.into_iter().map(|entry| Offered {
        id: entry.id,
        efforts: None,
    })))
}

/// The models that the official Codex client last saw for the ChatGPT account
/// signed in at this folder. This only reads the client's own cache. `None`
/// if there is none.
#[must_use]
pub fn codex_models(folder: &Path) -> Option<Vec<Offered>> {
    #[derive(Deserialize)]
    struct Cache {
        models: Vec<Entry>,
    }
    #[derive(Deserialize)]
    struct Entry {
        slug: String,
        visibility: Option<String>,
        supported_reasoning_levels: Option<Vec<Level>>,
    }
    #[derive(Deserialize)]
    struct Level {
        effort: String,
    }
    let mut bytes = Vec::new();
    std::fs::File::open(folder.join("models_cache.json"))
        .ok()?
        .take(MAX_LIST)
        .read_to_end(&mut bytes)
        .ok()?;
    let cache: Cache = serde_json::from_slice(&bytes).ok()?;
    let shown = cache
        .models
        .into_iter()
        // The client hides its internal models the same way.
        .filter(|model| model.visibility.as_deref().is_none_or(|v| v == "list"));
    let models = tidy(shown.map(|model| {
        Offered {
            id: model.slug,
            efforts: model
                .supported_reasoning_levels
                .map(|levels| levels.into_iter().map(|level| level.effort).collect()),
        }
    }));
    Some(models).filter(|models| !models.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Clock, Connection};
    use psys_outlets::thinking::Protocol;
    use psys_types::At;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    struct Still;
    impl Clock for Still {
        fn now(&self) -> At {
            At(0)
        }
    }

    /// What one connection makes of this reply, and the request it sent.
    async fn ask(protocol: Protocol, reply: String) -> (Option<Vec<Offered>>, String) {
        let socket = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let connection = Connection {
            protocol,
            url: format!("http://{}/v1", socket.local_addr().unwrap()),
            key: "fixture-key".into(),
            account: "work".into(),
        };
        let gateway =
            Gateway::open_connection(&connection, "a".into(), Arc::new(Still), |_| {}).unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = socket.accept().await.unwrap();
            let mut seen = Vec::new();
            while !seen.ends_with(b"\r\n\r\n") {
                assert_ne!(stream.read_buf(&mut seen).await.unwrap(), 0);
            }
            stream.write_all(reply.as_bytes()).await.unwrap();
            String::from_utf8(seen).unwrap()
        });
        let offered = gateway.offered().await;
        (offered, server.await.unwrap())
    }

    fn reply(status: &str, body: &str) -> String {
        let length = body.len();
        format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n{body}")
    }

    fn names(models: Option<Vec<Offered>>) -> Option<Vec<String>> {
        Some(models?.into_iter().map(|model| model.id).collect())
    }

    #[tokio::test]
    async fn each_protocol_asks_with_its_own_key_header_and_keeps_usable_names() {
        let body = r#"{"object":"list","data":[{"id":"plum-2"},{"id":"plum 1"},{"id":""},{"id":"plum-2"},{"id":"team/plum","x":1}]}"#;
        for (protocol, line, key) in [
            (
                Protocol::Messages,
                "GET /v1/models?limit=1000 ",
                "x-api-key: fixture-key",
            ),
            (
                Protocol::Responses,
                "GET /v1/models ",
                "authorization: Bearer fixture-key",
            ),
            (
                Protocol::Chat,
                "GET /v1/models ",
                "authorization: Bearer fixture-key",
            ),
        ] {
            let (models, request) = ask(protocol, reply("200 OK", body)).await;
            assert_eq!(names(models).unwrap(), ["plum-2", "team/plum"]);
            assert!(
                request.starts_with(line) && request.contains(key),
                "{request}"
            );
        }
    }

    #[tokio::test]
    async fn a_connection_without_a_list_says_so_instead_of_guessing() {
        for (status, body) in [
            ("404 Not Found", r#"{"data":[{"id":"plum"}]}"#),
            ("200 OK", "<html>"),
            ("302 Found", ""),
        ] {
            assert_eq!(ask(Protocol::Responses, reply(status, body)).await.0, None);
        }
    }

    #[tokio::test]
    async fn no_list_a_refused_key_and_silence_are_told_apart() {
        let listing = async |status| {
            let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let connection = Connection {
                protocol: Protocol::Responses,
                url: format!("http://{}", socket.local_addr().unwrap()),
                key: "fixture-key".into(),
                account: "a".into(),
            };
            let gateway =
                Gateway::open_connection(&connection, "a".into(), Arc::new(Still), |_| {}).unwrap();
            let server = tokio::spawn(async move {
                let Some(status) = status else { return };
                let (mut stream, _) = socket.accept().await.unwrap();
                let mut seen = Vec::new();
                while !seen.ends_with(b"\r\n\r\n") {
                    assert_ne!(stream.read_buf(&mut seen).await.unwrap(), 0);
                }
                stream
                    .write_all(reply(status, "{}").as_bytes())
                    .await
                    .unwrap();
            });
            if status.is_none() {
                server.await.unwrap();
            }
            gateway.listing().await
        };
        assert_eq!(listing(Some("401 Unauthorized")).await, Listing::KeyRefused);
        // A key may be good for messages alone.
        assert_eq!(listing(Some("403 Forbidden")).await, Listing::Unlisted);
        assert_eq!(listing(Some("200 OK")).await, Listing::Unlisted);
        assert_eq!(listing(None).await, Listing::Unreachable);
    }

    #[test]
    fn the_codex_cache_gives_only_listed_models_with_their_levels() {
        let folder = tempfile::tempdir().unwrap();
        assert_eq!(codex_models(folder.path()), None);
        let write = |text: &str| {
            std::fs::write(folder.path().join("models_cache.json"), text).unwrap();
            codex_models(folder.path())
        };
        let models = write(
            r#"{"etag":"x","models":[
            {"slug":"plum-2","visibility":"list","supported_reasoning_levels":[{"effort":"low","description":"d"},{"effort":"high"}]},
            {"slug":"inner","visibility":"hide"},{"slug":"plum-1"}]}"#,
        )
        .unwrap();
        assert_eq!(names(Some(models.clone())).unwrap(), ["plum-2", "plum-1"]);
        assert_eq!(models[0].efforts, Some(vec!["low".into(), "high".into()]));
        assert_eq!(models[1].efforts, None);
        for damaged in ["", "{", r#"{"models":[]}"#] {
            assert_eq!(write(damaged), None);
        }
    }
}
