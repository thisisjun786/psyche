// SPDX-License-Identifier: AGPL-3.0-only
//! Stencil Cloud, the service behind an OMP Pass. It is an accessory: every
//! part of it has an ordinary path that takes over when the key, the allowance
//! or the service is gone. The host decides whether to use it at all.
use crate::{
    Clock, Connection, Gateway,
    judgment::{Answers, FailoverJudge, same_model},
    lanes::{Route, Settings, Spotlight, address, secret},
};
use psys_outlets::{
    PortError, judgment::JudgmentProvider, model::ModelError, receipt::Receipts,
    retry::longest_wait, thinking::Protocol, usage::Measurement,
};
use reqwest::header::{ACCEPT, HeaderMap, HeaderValue, USER_AGENT};
use serde_json::Value;
use std::{
    env,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, SystemTime},
};
use tokio::time::Instant;

pub const ORIGIN: &str = "https://cloud.stencil.so";
/// Typed decisions about text and ordinary pictures.
pub const JEV: &str = "jev-1.16.0";
/// Typed decisions about long text and any other picture.
pub const GEMINI_DECISION: &str = "gemini-decision-2";
/// Scores the lines of a long text.
pub const WHISKERS: &str = "whiskers-1.0.0";
/// The writing models of the pass.
pub const CHAT_MODELS: [&str; 3] = [
    "deepseek/deepseek-v4.1-flash",
    "zai/glm-5.4",
    "meta/muse-glimmer-1.5",
];
/// The label of the key in receipts.
const ACCOUNT: &str = "stencil";
const INVALID: &str = "Invalid Stencil Cloud configuration";

const MINUTE: Duration = Duration::from_secs(60);
const CLOSED: Duration = Duration::from_secs(6 * 60 * 60);

/// One pass. It has no `Debug`, because it holds the key.
#[derive(Clone)]
pub struct Cloud {
    origin: String,
    spotlight: Option<String>,
    key: String,
    shared: Shared,
}

/// The same account at the same place.
impl PartialEq for Cloud {
    fn eq(&self, other: &Self) -> bool {
        (&self.origin, &self.key) == (&other.origin, &other.key)
    }
}

impl Eq for Cloud {}

/// What every session learns about the service. Clones of a pass share it.
#[derive(Clone, Default)]
pub(crate) struct Shared {
    pub jev: Standing,
    pub gemini: Standing,
    pub answers: Arc<Answers>,
    lines: Rest,
}

/// How the service treats one of its models.
#[derive(Clone, Default)]
pub(crate) struct Standing {
    pub rest: Rest,
    /// Whether the last reply said that nobody is billed.
    pub exempt: Arc<AtomicBool>,
}

impl Cloud {
    /// The key itself, a `RIYA_FILE:` or a `RIYA_KEYCHAIN:` reference, which is
    /// read here once.
    ///
    /// # Errors
    /// Fails if the key cannot be read.
    pub fn new(key: &str) -> Result<Self, PortError> {
        Ok(Self {
            origin: ORIGIN.into(),
            spotlight: None,
            key: secret(key)?,
            shared: Shared::default(),
        })
    }

    /// Use another server, with or without a final `/v1`.
    ///
    /// # Errors
    /// Fails if a key must not be sent to this address.
    pub fn at(mut self, origin: &str) -> Result<Self, PortError> {
        let origin = origin.trim_end_matches('/');
        let origin = origin.strip_suffix("/v1").unwrap_or(origin);
        address(origin).ok_or_else(|| PortError(INVALID.into()))?;
        self.origin = origin.trim_end_matches('/').into();
        Ok(self)
    }

    /// Use another full address for Spotlight only.
    ///
    /// # Errors
    /// Fails if a key must not be sent to this address.
    pub fn spotlight_at(mut self, url: &str) -> Result<Self, PortError> {
        address(url).ok_or_else(|| PortError(INVALID.into()))?;
        self.spotlight = Some(url.into());
        Ok(self)
    }

    /// Read `STENCIL_API_KEY`, `STENCIL_CLOUD_URL` and `STENCIL_SPOTLIGHT_URL`.
    /// Without a key there is no pass.
    ///
    /// # Errors
    /// Fails if a setting is invalid. The error names no value.
    pub fn from_env() -> Result<Option<Self>, PortError> {
        Self::from_settings(|name| env::var(name).ok())
    }

    fn from_settings(read: impl Fn(&str) -> Option<String>) -> Result<Option<Self>, PortError> {
        let setting = |name| {
            let value: Option<String> = read(name);
            value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
        };
        let Some(key) = setting("STENCIL_API_KEY") else {
            return Ok(None);
        };
        let mut cloud = Self::new(&key)?;
        if let Some(origin) = setting("STENCIL_CLOUD_URL") {
            cloud = cloud.at(&origin)?;
        }
        if let Some(url) = setting("STENCIL_SPOTLIGHT_URL") {
            cloud = cloud.spotlight_at(&url)?;
        }
        Ok(Some(cloud))
    }

    /// The key itself, for a host that has to mask it.
    #[must_use]
    pub fn hidden(&self) -> &str {
        &self.key
    }

    /// Ask the pass first and `usual` whenever it gives no answer.
    ///
    /// # Errors
    /// Fails if the addresses do not work with this key.
    pub fn judge(&self, usual: Arc<dyn JudgmentProvider>) -> Result<FailoverJudge, PortError> {
        let url = format!("{}/v1/systemone", self.origin);
        FailoverJudge::new(&url, &self.key, usual, &self.shared)
            .map_err(|why| PortError(why.into()))
    }

    /// Every send leaves one receipt in the rerank lane.
    ///
    /// # Errors
    /// Fails if the address does not work with this key.
    pub fn spotlight(
        &self,
        clock: Arc<dyn Clock>,
        receipts: Receipts,
    ) -> Result<Spotlight, PortError> {
        let own = format!("{}/v1/spotlight", self.origin);
        let settings = Settings {
            url: self.spotlight.clone().unwrap_or(own),
            key: Some(self.key.clone()),
            account: ACCOUNT.into(),
            model: WHISKERS.into(),
        };
        let route = Route::open(&settings, clock, receipts)?;
        Ok(Spotlight::new(route, self.shared.lines.clone()))
    }

    /// Open Chat Completions for the [`CHAT_MODELS`]. It is an ordinary
    /// `Gateway`, so the core still chooses what answers after a failure.
    ///
    /// # Errors
    /// Fails if the address does not work with this key.
    pub fn chat(
        &self,
        affinity: String,
        clock: Arc<dyn Clock>,
        emit: impl Fn(Measurement) + Send + Sync + 'static,
    ) -> Result<Gateway, ModelError> {
        let connection = Connection {
            protocol: Protocol::Chat,
            url: self.origin.clone(),
            key: self.key.clone(),
            account: ACCOUNT.into(),
        };
        Gateway::open_stencil(&connection, affinity, clock, emit)
    }
}

/// The service blocks a request that does not name its client.
pub(crate) fn headers(accept: &'static str) -> HeaderMap {
    let client = format!(
        "psyche/{} ({}-{})",
        env!("CARGO_PKG_VERSION"),
        env::consts::OS,
        env::consts::ARCH
    );
    let client = HeaderValue::from_str(&client).expect("a version and two plain names");
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static(accept));
    headers.insert(USER_AGENT, client.clone());
    headers.insert("x-stencil-client", client);
    headers
}

/// The longest wait that a reply asks for.
pub(crate) fn wait(headers: &HeaderMap) -> Option<Duration> {
    longest_wait(
        |name| headers.get(name)?.to_str().ok(),
        |date| httpdate::parse_http_date(date).ok(),
        SystemTime::now(),
    )
}

/// Whether `answered` names the model that was asked for.
pub(crate) fn answers_for(requested: &str, answered: &str) -> bool {
    let short = requested.rsplit('/').next().unwrap_or(requested);
    same_model(requested, answered) || same_model(short, answered)
}

/// The status that fits an error best. An error is an object with a type and a
/// message or a bare name beside its message, and its status can be vague.
pub(crate) fn meaning(status: u16, body: &[u8]) -> u16 {
    if (200..300).contains(&status) || matches!(status, 401..=404 | 429) {
        return status;
    }
    let body: Value = serde_json::from_slice(body).unwrap_or_default();
    let error = &body["error"];
    let kind = [error, &error["type"], &error["code"]]
        .into_iter()
        .find_map(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let names = |parts: &[&str]| parts.iter().any(|part| kind.contains(part));
    if names(&["credit", "quota", "billing", "payment"]) {
        402
    } else if names(&["rate_limit", "too_many_requests"]) {
        429
    } else if names(&["authentication", "unauthorized", "api_key"]) {
        401
    } else if names(&["permission", "forbidden"]) {
        403
    } else {
        status
    }
}

/// Whether the service says that this reply is billed. `None` if it says nothing.
pub(crate) fn billed(headers: &HeaderMap) -> Option<bool> {
    let to = headers.get("stencil-billed-to")?.to_str().ok()?;
    Some(!to.trim().eq_ignore_ascii_case("exempt"))
}

/// Tells the host of one session that the service turned its key, its plan or
/// its allowance down. It speaks once, whichever part was refused first and
/// however often, and also if an earlier session of this process met it.
#[derive(Clone)]
pub struct Notice {
    told: Arc<AtomicBool>,
    tell: Arc<dyn Fn(u16) + Send + Sync>,
}

impl Notice {
    /// `tell` gets the status of the refusal. It must not block or panic.
    pub fn new(tell: impl Fn(u16) + Send + Sync + 'static) -> Self {
        Self {
            told: Arc::default(),
            tell: Arc::new(tell),
        }
    }
}

/// When a route may be asked again. Clones share it, and nobody waits for a
/// lock to ask.
#[derive(Clone)]
pub(crate) struct Rest {
    from: Instant,
    /// Milliseconds after `from`.
    until: Arc<AtomicU64>,
    /// The status of the refusal that it rests after, or zero.
    refused: Arc<AtomicU16>,
    /// Who hears of that. Only this clone has it.
    notice: Option<Notice>,
}

impl Default for Rest {
    fn default() -> Self {
        Self {
            from: Instant::now(),
            until: Arc::default(),
            refused: Arc::default(),
            notice: None,
        }
    }
}

impl Rest {
    fn now(&self) -> Duration {
        self.from.elapsed()
    }

    /// The same rest for one session, which hears of a refusal.
    #[must_use]
    pub fn noticing(&self, notice: Notice) -> Self {
        Self {
            notice: Some(notice),
            ..self.clone()
        }
    }

    pub fn resting(&self) -> bool {
        let resting = self.rests();
        if resting {
            self.notify();
        }
        resting
    }

    fn rests(&self) -> bool {
        self.now() < Duration::from_millis(self.until.load(Relaxed))
    }

    fn notify(&self) {
        let status = self.refused.load(Relaxed);
        if let Some(notice) = &self.notice
            && status != 0
            && !notice.told.swap(true, Relaxed)
        {
            (notice.tell)(status);
        }
    }

    /// Stay away after a failure. No status means that no answer arrived.
    pub fn after(&self, status: Option<u16>, wait: Option<Duration>) {
        let pause = match status {
            // Another request can be fine.
            Some(400 | 413 | 415 | 422) => return,
            // Only the owner of the key can change this.
            Some(401 | 403 | 404) => wait.unwrap_or_default().max(CLOSED),
            _ => wait.unwrap_or(MINUTE),
        };
        match status {
            Some(status @ 401..=404) => self.refused.store(status, Relaxed),
            // A lost answer does not take a refusal back that still holds.
            _ if !self.rests() => self.refused.store(0, Relaxed),
            _ => {}
        }
        let until = (self.now() + pause).as_nanos().div_ceil(1_000_000);
        // A shorter pause never ends a longer one.
        self.until
            .fetch_max(u64::try_from(until).unwrap_or(u64::MAX), Relaxed);
        self.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn each_session_hears_of_a_refusal_once_and_of_nothing_else() {
        use std::sync::Mutex;
        let shared = Shared::default();
        let session = || {
            let heard = Arc::new(Mutex::new(Vec::new()));
            let (notice, rests) = (heard.clone(), [&shared.lines, &shared.jev.rest]);
            let notice = Notice::new(move |status| notice.lock().unwrap().push(status));
            (heard, rests.map(|rest| rest.noticing(notice.clone())))
        };
        let (first, [lines, judge]) = session();
        // A service that is slow or busy is no refusal.
        lines.after(None, None);
        lines.after(Some(429), None);
        assert!(lines.resting() && first.lock().unwrap().is_empty());
        tokio::time::advance(MINUTE).await;
        assert!(!lines.resting());
        lines.after(Some(403), None);
        judge.after(Some(402), None);
        // A later loss does not hide what still holds.
        lines.after(None, None);
        assert!(lines.resting() && judge.resting());
        assert_eq!(*first.lock().unwrap(), [403]);
        // Another session never asks, and hears it all the same.
        let (second, [lines, _]) = session();
        assert!(second.lock().unwrap().is_empty() && lines.resting());
        assert_eq!(*second.lock().unwrap(), [403]);
        // The service answers again, so there is nothing to tell.
        tokio::time::advance(CLOSED).await;
        let (third, [lines, _]) = session();
        lines.after(None, None);
        assert!(lines.resting() && third.lock().unwrap().is_empty());
    }

    #[test]
    fn a_pass_needs_a_key_and_a_safe_address() {
        let read = |settings: &[(&str, &str)]| {
            Cloud::from_settings(|name| {
                let found = settings.iter().find(|(key, _)| *key == name);
                found.map(|(_, value)| (*value).to_owned())
            })
        };
        let key = ("STENCIL_API_KEY", "pass-secret");
        assert!(read(&[]).unwrap().is_none());
        assert!(read(&[("STENCIL_API_KEY", " ")]).unwrap().is_none());
        assert_eq!(read(&[key]).unwrap().unwrap().origin, ORIGIN);
        for origin in [
            "https://eu.stencil.example/v1/",
            "https://eu.stencil.example/",
        ] {
            let cloud = read(&[key, ("STENCIL_CLOUD_URL", origin)]).unwrap();
            assert_eq!(cloud.unwrap().origin, "https://eu.stencil.example");
        }
        for bad in [
            ("STENCIL_CLOUD_URL", "http://stencil.example"),
            ("STENCIL_SPOTLIGHT_URL", "ftp://stencil.example"),
            ("STENCIL_API_KEY", "two words"),
        ] {
            let error = read(&[bad, key]).err().unwrap();
            assert!(!error.0.contains(bad.1), "{}", error.0);
        }
    }

    #[test]
    fn both_forms_of_an_error_mean_the_same() {
        for body in [
            r#"{"error":{"type":"insufficient_credits","message":"m"}}"#,
            r#"{"error":"insufficient_credits","message":"m"}"#,
        ] {
            assert_eq!(meaning(400, body.as_bytes()), 402);
            assert_eq!(meaning(429, body.as_bytes()), 429);
        }
        assert_eq!(meaning(400, br#"{"error":"rate_limited"}"#), 429);
        assert_eq!(
            meaning(422, br#"{"error":{"type":"invalid_request"}}"#),
            422
        );
        assert_eq!(meaning(500, b"<html>"), 500);
    }

    #[test]
    fn a_model_may_answer_without_its_makers_name() {
        for name in ["zai/glm-5.4", "glm-5.4", "glm-5.4-20261130"] {
            assert!(answers_for("zai/glm-5.4", name), "{name}");
        }
        for name in ["glm-5.4-air", "glm-5", "other/glm-5.4", ""] {
            assert!(!answers_for("zai/glm-5.4", name), "{name}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_key_rests_for_hours_and_a_bad_request_not_at_all() {
        let second = Duration::from_secs(1);
        for (status, wait, pause) in [
            (Some(422), Some(MINUTE), Duration::ZERO),
            (Some(403), Some(second), CLOSED),
            (Some(429), Some(7 * second), 7 * second),
            (Some(402), None, MINUTE),
            (None, None, MINUTE),
        ] {
            let rest = Rest::default();
            rest.after(status, wait);
            assert_eq!(rest.resting(), !pause.is_zero(), "{status:?}");
            // A shorter wait later does not shorten a longer one.
            if !pause.is_zero() {
                rest.after(Some(429), Some(Duration::ZERO));
                tokio::time::advance(pause - Duration::from_millis(1)).await;
                assert!(rest.resting(), "{status:?}");
                tokio::time::advance(Duration::from_millis(1)).await;
            }
            assert!(!rest.resting(), "{status:?}");
        }
    }
}
