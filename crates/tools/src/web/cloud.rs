// SPDX-License-Identifier: AGPL-3.0-only
//! One search on Stencil Cloud. This is the only request of a worker that
//! carries the key, and no failure text leaves this module.
use super::{Hit, MAX_BODY, config};
use psys_tools::stencil::pause_after;
use serde_json::{Value, json};
use std::io::Read;
use std::time::Duration;

/// The ordinary search still has to follow.
const TIMEOUT: Duration = Duration::from_secs(12);

/// Letters of all excerpts together. The service then picks the passages that
/// say most, where this program could only cut each one after its start.
const MOST: usize = 8_000;

/// The hits, or how long to leave the service alone.
pub fn search(query: &str, url: &str, key: &str) -> Result<Vec<Hit>, Option<Duration>> {
    let nothing = || pause_after(None, |_| None);
    let client = format!(
        "psyche/{} ({}-{})",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    // A redirect could take the key elsewhere.
    let agent = config()
        .timeout_global(Some(TIMEOUT))
        .max_redirects(0)
        .proxy(super::proxy())
        .user_agent(client.as_str())
        .build()
        .new_agent();
    let body = json!({
        "objective":query,"search_queries":[query],"mode":"fast","max_chars_total":MOST,
    });
    let mut response = agent
        .post(url)
        .header("authorization", format!("Bearer {key}"))
        .header("accept", "application/json")
        .header("content-type", "application/json")
        .header("x-stencil-client", &client)
        .send(body.to_string())
        .map_err(|_| nothing())?;
    if !response.status().is_success() {
        let headers = response.headers();
        let header = |name: &str| headers.get(name)?.to_str().ok();
        return Err(pause_after(Some(response.status().as_u16()), header));
    }
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(MAX_BODY)
        .read_to_end(&mut bytes)
        .map_err(|_| nothing())?;
    // A service could repeat what it was sent.
    let text = String::from_utf8_lossy(&bytes).replace(key, "[hidden]");
    hits(&text).ok_or_else(nothing)
}

/// `None` for anything but the documented reply.
fn hits(body: &str) -> Option<Vec<Hit>> {
    let reply: Value = serde_json::from_str(body).ok()?;
    let hit = |hit: &Value| {
        let text = |name: &str| hit[name].as_str().unwrap_or_default().to_owned();
        let excerpts = hit["excerpts"].as_array().into_iter().flatten();
        let excerpts: Vec<_> = excerpts.filter_map(Value::as_str).collect();
        let date = hit["publish_date"].as_str().map(|date| format!("{date}: "));
        Hit {
            title: text("title"),
            url: text("url"),
            about: date.unwrap_or_default() + &excerpts.join(" "),
        }
    };
    let found = reply["results"].as_array()?.iter().map(hit);
    Some(found.filter(|hit| !hit.url.is_empty()).collect())
}
