// SPDX-License-Identifier: AGPL-3.0-only
//! Web search on Stencil Cloud, an accessory in front of the ordinary search.
//! The host keeps the key and the time to stay away. Only the worker of one
//! `web_search` receives the key.
use psys_outlets::retry::longest_wait;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};
use ureq::http::Uri;

pub const KEY: &str = "STENCIL_API_KEY";
/// The full address of the search. `off` leaves the pass to other uses.
pub const URL: &str = "STENCIL_SEARCH_URL";
const CLOUD: &str = "STENCIL_CLOUD_URL";
const ORIGIN: &str = "https://cloud.stencil.so";

const CLOSED: Duration = Duration::from_secs(6 * 60 * 60);
const DOWN: Duration = Duration::from_secs(60);

/// It has no `Debug`, because it holds the key. Clones share the pause.
#[derive(Clone)]
pub struct StencilSearch {
    url: String,
    key: String,
    rest: Arc<Mutex<Option<Instant>>>,
}

impl StencilSearch {
    /// `None` for a key or an address that cannot be used. Only this computer
    /// may be reached without https.
    #[must_use]
    pub fn new(url: &str, key: &str) -> Option<Self> {
        let address: Uri = url.parse().ok()?;
        let authority = address.authority()?;
        let local = matches!(address.host()?, "localhost" | "127.0.0.1" | "[::1]");
        let safe = match address.scheme_str()? {
            "https" => true,
            "http" => local,
            _ => false,
        };
        // A reference to a key is not a key. The host resolves it first.
        let usable = !key.is_empty()
            && key.bytes().all(|b| b.is_ascii_graphic())
            && !key
                .get(..5)
                .is_some_and(|start| start.eq_ignore_ascii_case("RIYA_"));
        (safe && usable && !authority.as_str().contains('@')).then(|| Self {
            url: url.into(),
            key: key.into(),
            rest: Arc::default(),
        })
    }

    /// The pass that the environment names. All sessions of this process share
    /// its pause.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        static KNOWN: Mutex<Option<StencilSearch>> = Mutex::new(None);
        let fresh = Self::from_settings(|name| std::env::var(name).ok())?;
        let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
        match &*known {
            Some(known) if known.url == fresh.url && known.key == fresh.key => Some(known.clone()),
            _ => {
                *known = Some(fresh.clone());
                Some(fresh)
            }
        }
    }

    /// The same with a key that the host has already read.
    #[must_use]
    pub fn with_key(key: &str) -> Option<Self> {
        Self::from_settings(|name| match name {
            KEY => Some(key.into()),
            _ => std::env::var(name).ok(),
        })
    }

    fn from_settings(read: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let setting = |name| {
            let value: Option<String> = read(name);
            value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
        };
        let url = match setting(URL) {
            Some(url) if url.eq_ignore_ascii_case("off") => return None,
            Some(url) => url,
            None => {
                let origin = setting(CLOUD).unwrap_or_else(|| ORIGIN.into());
                let origin = origin.trim_end_matches('/');
                let origin = origin.strip_suffix("/v1").unwrap_or(origin);
                format!("{}/v1/search", origin.trim_end_matches('/'))
            }
        };
        Self::new(&url, &setting(KEY)?)
    }

    /// What the worker of one search has to know, unless the service rests.
    pub(crate) fn settings(&self) -> Option<[(&'static str, &str); 2]> {
        let until = *self.rest.lock().unwrap_or_else(PoisonError::into_inner);
        let resting = until.is_some_and(|until| Instant::now() < until);
        (!resting).then_some([(URL, &self.url), (KEY, &self.key)])
    }

    /// Take the worker's note, if any, from behind the `len` bytes of its result.
    pub(crate) fn hear(&self, text: &mut String, len: usize) {
        if let Some(pause) = text.get(len..).and_then(noted) {
            self.pause(pause);
            text.truncate(len);
        }
    }

    fn pause(&self, pause: Duration) {
        let until = Instant::now() + pause;
        let mut rest = self.rest.lock().unwrap_or_else(PoisonError::into_inner);
        *rest = (*rest).max(Some(until));
    }
}

/// How long to stay away after a failure. No status means that no usable
/// answer arrived. `None` if another search can be fine at once.
#[doc(hidden)]
#[must_use]
pub fn pause_after<'a>(
    status: Option<u16>,
    header: impl Fn(&str) -> Option<&'a str>,
) -> Option<Duration> {
    let date = |text: &str| httpdate::parse_http_date(text).ok();
    let wait = longest_wait(header, date, SystemTime::now());
    match status {
        Some(400 | 413 | 415 | 422) => None,
        Some(401 | 403 | 404) => Some(wait.unwrap_or_default().max(CLOSED)),
        _ => Some(wait.unwrap_or(DOWN)),
    }
}

const NOTE: &str = "\n[psyche: search service rests ";

/// The worker ends with its search, so it leaves this note for the host.
#[doc(hidden)]
#[must_use]
pub fn note(pause: Duration) -> String {
    format!("{NOTE}{} ms]\n", pause.as_millis())
}

/// The pause in what a worker wrote behind its result.
fn noted(text: &str) -> Option<Duration> {
    let count = text.strip_prefix(NOTE)?.strip_suffix(" ms]\n")?;
    count.parse().ok().map(Duration::from_millis)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(settings: &[(&str, &str)]) -> Option<StencilSearch> {
        StencilSearch::from_settings(|name| {
            let found = settings.iter().find(|(key, _)| *key == name);
            found.map(|(_, value)| (*value).to_owned())
        })
    }

    #[test]
    fn only_a_key_turns_the_search_on_and_it_can_be_off_by_itself() {
        let key = (KEY, "pass");
        assert!(read(&[]).is_none());
        assert_eq!(
            read(&[key]).unwrap().url,
            "https://cloud.stencil.so/v1/search"
        );
        for origin in ["https://eu.example/v1/", "https://eu.example/"] {
            let search = read(&[key, (CLOUD, origin)]).unwrap();
            assert_eq!(search.url, "https://eu.example/v1/search");
        }
        let own = "http://127.0.0.1:9/find";
        assert_eq!(read(&[key, (URL, own)]).unwrap().url, own);
        for bad in [
            (URL, "off"),
            (URL, "http://search.example/"),
            (URL, "http://127.0.0.1.example/"),
            (URL, "https://name:word@search.example/"),
            (KEY, "two words"),
            (KEY, "RIYA_FILE:/home/me/key"),
        ] {
            assert!(read(&[bad, key]).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn a_failure_decides_how_long_the_service_rests() {
        let after = |status, wait: Option<&'static str>| {
            pause_after(status, |name| wait.filter(|_| name == "retry-after"))
                .map(|pause| pause.as_secs())
        };
        assert_eq!(after(Some(422), None), None);
        for status in [401, 403, 404] {
            assert_eq!(after(Some(status), Some("5")), Some(6 * 3600));
        }
        for status in [402, 429] {
            assert_eq!(after(Some(status), None), Some(60));
            assert_eq!(after(Some(status), Some("5")), Some(5));
        }
        assert_eq!(after(Some(500), None), Some(60));
        assert_eq!(after(None, None), Some(60));
    }

    #[test]
    fn a_note_reaches_every_clone() {
        let search = read(&[(KEY, "pass")]).unwrap();
        let other = search.clone();
        assert!(other.settings().is_some());
        let mut text = "1. A page".to_owned();
        search.hear(&mut text, 9);
        assert!(other.settings().is_some());
        text += &note(Duration::from_secs(9));
        search.hear(&mut text, 9);
        assert_eq!(text, "1. A page");
        assert!(other.settings().is_none());
        // A shorter pause later does not wake it.
        other.pause(Duration::ZERO);
        assert!(search.settings().is_none());
    }
}
