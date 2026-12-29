// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One online evaluation request through RIYA. The caller owns retries and
//! accounting. Failures carry no detail, because it could hold the key or a prompt.
use psyche_model::{Clock, Connection, Gateway, collect, keychain::Entry};
use psyche_outlets::model::{Model, Stop};
use psyche_outlets::thinking::Protocol;
use psyche_types::*;
use serde::{Deserialize, de};
use std::{
    cell::Cell,
    collections::BTreeSet,
    path::Path,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

pub const BASE: &str = "https://api.experientiallabs.ai/v1";
pub const MODEL: &str = "deepseek-flash-latest";
pub const EFFORT: &str = "high";
pub const MAX_OUTPUT: u32 = 2048;
const ACCOUNT: &str = "evaluation";
const MAX_ANSWER: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// No usable key.
    Configuration,
    /// Nothing was answered, so the same request may be sent again.
    Transient,
    Failed,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub struct Completion {
    pub model: Option<String>,
    pub content: String,
    pub tokens: Option<u64>,
}

/// The value of `EXPERIENTIAL_API_KEY` if it is set, else the OMP settings.
pub fn any_key() -> Result<String, Failure> {
    match std::env::var_os("EXPERIENTIAL_API_KEY") {
        Some(value) => resolve(value.to_str().ok_or(Failure::Configuration)?),
        None => settings_key(),
    }
}

/// The matching provider in the OMP settings. Paired suites read only this.
pub fn settings_key() -> Result<String, Failure> {
    std::env::home_dir()
        .and_then(|home| std::fs::read_to_string(home.join(".omp/agent/models.yml")).ok())
        .ok_or(Failure::Configuration)
        .and_then(|text| key_in(&text))
}

pub(crate) fn key_in(settings: &str) -> Result<String, Failure> {
    let settings: serde_norway::Value =
        serde_norway::from_str(settings).map_err(|_| Failure::Configuration)?;
    let provider = &settings["providers"]["experiential"];
    // An untyped value keeps `apiKey: true` from passing as text.
    match (provider["baseUrl"].as_str(), provider["apiKey"].as_str()) {
        (Some(url), Some(key)) if url.strip_suffix('/').unwrap_or(url) == BASE => resolve(key),
        _ => Err(Failure::Configuration),
    }
}

/// Follow a RIYA key reference here, because answers are checked for the key itself.
pub(crate) fn resolve(value: &str) -> Result<String, Failure> {
    let key = if let Some(entry) = Entry::from_reference(value) {
        entry
            .and_then(|entry| entry.key())
            .map_err(|_| Failure::Configuration)?
    } else if let Some(path) = value.strip_prefix("RIYA_FILE:") {
        let path = Path::new(path);
        if !path.is_absolute() || !path.is_file() {
            return Err(Failure::Configuration);
        }
        let text = std::fs::read_to_string(path).map_err(|_| Failure::Configuration)?;
        text.trim_end_matches(['\r', '\n']).to_owned()
    } else {
        value.to_owned()
    };
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(Failure::Configuration);
    }
    Ok(key)
}

struct Wall;
impl Clock for Wall {
    fn now(&self) -> At {
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        At(since.unwrap_or_default().as_millis() as u64)
    }
}

/// It has no `Debug`, because it holds the key.
pub struct Client {
    gateway: Gateway,
    key: String,
}

impl Client {
    pub fn open(key: Result<String, Failure>) -> Result<Self, Failure> {
        Self::at(BASE, key?)
    }

    pub(crate) fn at(base: &str, key: String) -> Result<Self, Failure> {
        let connection = Connection {
            protocol: Protocol::Chat,
            url: base.into(),
            key: key.clone(),
            account: ACCOUNT.into(),
        };
        let gateway = Gateway::open_connection(&connection, ACCOUNT.into(), Arc::new(Wall), |_| {})
            .map_err(|_| Failure::Configuration)?;
        Ok(Self { gateway, key })
    }

    /// Send one request and wait for its complete answer. The evaluation runs
    /// in plain threads and inside a runtime, so each request gets its own.
    pub fn complete(
        &self,
        system: &str,
        user: &str,
        max_output: u32,
    ) -> Result<Completion, Failure> {
        std::thread::scope(|scope| {
            let request = scope.spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| Failure::Failed)?
                    .block_on(self.send(system, user, max_output))
            });
            request.join().unwrap_or(Err(Failure::Failed))
        })
    }

    async fn send(&self, system: &str, user: &str, max_output: u32) -> Result<Completion, Failure> {
        let receipt = Arc::new(Mutex::new((None, None)));
        let sink = receipt.clone();
        let gateway = self.gateway.clone().with_riya_receipts(move |bill| {
            let usage = bill.measurement.usage;
            let tokens = bill
                .prompt_tokens
                .zip(usage.output)
                .and_then(|(prompt, output)| prompt.checked_add(output));
            *sink.lock().unwrap() = (usage.model, tokens);
        });
        let lane = Lane(ACCOUNT.into());
        let request = Request {
            model: MODEL.into(),
            thinking: None,
            effort: EFFORT.into(),
            max_output,
            lane: lane.clone(),
            affinity: Affinity::Lane(lane),
            tools: vec![],
            instructions: Instructions {
                fixed: system.into(),
                session: String::new(),
            },
            messages: vec![ConversationItem {
                role: Role::User,
                blocks: vec![Block::Text(user.into())],
            }],
            shape: None,
        };
        let failure = |error| match error {
            ModelError::Later { .. } => Failure::Transient,
            _ => Failure::Failed,
        };
        let wire = gateway.wire(&request).map_err(failure)?;
        let cancel = Cancel::default();
        let mut stream = gateway.send(&wire, &cancel).await.map_err(failure)?;
        let mut content = String::new();
        collect(&mut *stream, &cancel, |piece| match piece {
            Piece::Text(text) if content.len() + text.len() <= MAX_ANSWER => {
                content.push_str(text);
                Ok(())
            }
            // The provider did answer, so sending this again would choose
            // between answers.
            Piece::Text(_) | Piece::End(Stop::CutOff) => {
                Err(ModelError::Fatal("incomplete answer".into()))
            }
            _ => Ok(()),
        })
        .await
        .map_err(failure)?;
        drop(stream);
        let content = inspect(content, &self.key)?;
        let (model, tokens) = receipt.lock().unwrap().clone();
        Ok(Completion {
            model,
            content,
            tokens,
        })
    }
}

/// The JSON inside an answer, which may be fenced.
pub fn unfenced(content: &str) -> &str {
    let content = content.trim();
    content
        .strip_prefix("```json")
        .and_then(|s| s.strip_suffix("```"))
        .unwrap_or(content)
        .trim()
}

/// RIYA refuses an answer that repeats the key. The harness decodes model JSON
/// a second time, so also check the decoded strings. Content that cannot be
/// inspected is dropped, but its usage still counts.
fn inspect(content: String, key: &str) -> Result<String, Failure> {
    let found = Cell::new(false);
    let mut json = serde_json::Deserializer::from_str(unfenced(&content));
    let read = de::DeserializeSeed::deserialize(Strings { key, found: &found }, &mut json)
        .and_then(|()| json.end());
    match read {
        Ok(()) if found.get() => Err(Failure::Failed),
        Ok(()) => Ok(content),
        Err(_) => Ok(String::new()),
    }
}

/// Visits every string of a JSON value and rejects repeated field names, whose
/// earlier values a map would hide.
#[derive(Clone, Copy)]
struct Strings<'a> {
    key: &'a str,
    found: &'a Cell<bool>,
}

impl<'de> de::DeserializeSeed<'de> for Strings<'_> {
    type Value = ();
    fn deserialize<D: de::Deserializer<'de>>(self, json: D) -> Result<(), D::Error> {
        json.deserialize_any(self)
    }
}

impl<'de> de::Visitor<'de> for Strings<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JSON without repeated fields")
    }
    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }
    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }
    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }
    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }
    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }
    fn visit_str<E>(self, text: &str) -> Result<(), E> {
        if text.contains(self.key) {
            self.found.set(true);
        }
        Ok(())
    }
    fn visit_seq<A: de::SeqAccess<'de>>(self, mut items: A) -> Result<(), A::Error> {
        while items.next_element_seed(self)?.is_some() {}
        Ok(())
    }
    fn visit_map<A: de::MapAccess<'de>>(self, mut fields: A) -> Result<(), A::Error> {
        let mut names = BTreeSet::new();
        while let Some(name) = fields.next_key::<String>()? {
            self.visit_str::<A::Error>(&name)?;
            if !names.insert(name) {
                return Err(de::Error::custom("repeated field"));
            }
            fields.next_value_seed(self)?;
        }
        Ok(())
    }
}
