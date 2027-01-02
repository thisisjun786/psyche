// SPDX-License-Identifier: AGPL-3.0-only
//! `PSYCHE_CALL_KINDS`: model, connection, thinking and output limit for each
//! kind of model call. Errors name the setting and never repeat its value.
use crate::{
    cloud::Service,
    config::{self, Format},
    subscription,
};
use psys_model::{Connection, Gateway, Provider, Subscription};
use psys_outlets::thinking::{self, EFFORTS, Protocol, Thinking};
use psys_types::{CallKind, CallProfile, Json, ModelError};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    sync::Arc,
};

pub(crate) const SETTING: &str = "PSYCHE_CALL_KINDS";
/// Tool processes never receive variables with this prefix.
pub(crate) const KEY_PREFIX: &str = "PSYCHE_KEY_";
const BACKGROUND: &str = "background";
pub(crate) const MODEL: &str = "PSYCHE_BACKGROUND_MODEL";
const MAX_OUTPUT: &str = "PSYCHE_MAX_OUTPUT";

/// Output tokens for one background memory request, thinking included.
/// A reasoning model spends this on thinking first. Comparing or extracting
/// many statements at once does not fit in a short answer, and a cut answer
/// holds up that work until its claim expires.
pub(crate) const MEMORY: u32 = 32_768;
/// Output tokens for one step of World, thinking included. Even at low effort
/// a model can think past a few thousand tokens and leave no room for the answer.
pub(crate) const WORLD: u32 = 32_768;
/// The longest a World request may be told to wait, in seconds. A failed step
/// stays claimed at least this long.
const MAX_WAIT: u32 = 3600;
/// Milliseconds for one send and for a request with its retries at a service
/// that holds a request back for up to two minutes. The answer needs its own
/// time after that.
const QUEUED_ATTEMPT: u64 = psys_model::coralbricks::PATIENCE.as_millis() as u64 + 120_000;
const QUEUED_TOTAL: u64 = 2 * QUEUED_ATTEMPT;
/// Output tokens for one chat answer, thinking included. A configured context
/// window lowers it when the conversation leaves less room.
const CHAT: u32 = 32_768;

/// Where one kind of call goes.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Endpoint {
    Http(Connection),
    Subscription(Subscription),
    /// An optional service with a key of its own.
    Service(Service),
}

impl Endpoint {
    pub fn protocol(&self) -> Protocol {
        match self {
            Self::Http(connection) => connection.protocol,
            Self::Subscription(subscription) => subscription.provider.protocol(),
            Self::Service(_) => Protocol::Chat,
        }
    }

    /// What receipts and the journal call this connection.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Http(_) => crate::protocol::GATEWAY,
            Self::Subscription(subscription) => subscription.provider.name(),
            Self::Service(service) => service.name(),
        }
    }

    /// Opening sends nothing and starts no process.
    pub fn open(&self, affinity: &str) -> Result<Gateway, ModelError> {
        let clock = Arc::new(crate::live::Wall);
        let gateway = match self {
            Self::Http(connection) => {
                Gateway::open_connection(connection, affinity.into(), clock, |_| {})
            }
            Self::Subscription(subscription) => {
                Gateway::open_subscription(subscription, affinity.into(), clock, |_| {})
            }
            Self::Service(service) => service.open(affinity),
        };
        Ok(gateway?.named(self.name()))
    }

    /// The address and key. A subscription is configured with neither.
    fn http(&self) -> Option<&Connection> {
        match self {
            Self::Http(connection) => Some(connection),
            Self::Subscription(_) | Self::Service(_) => None,
        }
    }
}

/// The model for background work on a connection when nobody chose one.
fn background_model(endpoint: Option<&Endpoint>) -> &'static str {
    match endpoint {
        Some(Endpoint::Subscription(s)) => subscription::background_model(s.provider),
        Some(Endpoint::Service(s)) => s.background_model().unwrap_or(s.chat_model()),
        _ => "deepseek-flash-latest",
    }
}

/// Whether this model goes on thinking there when it is told not to. Only a
/// setting that nobody chose gives way to this. `None` is the shared address,
/// which speaks `shared`.
fn always_thinks(endpoint: Option<&Endpoint>, shared: Protocol, model: &str) -> bool {
    match endpoint {
        Some(Endpoint::Subscription(s)) => match s.provider {
            Provider::ChatGpt | Provider::Codex => model == "gpt-6.2-sol",
            // Their clients offer levels and no switch.
            Provider::Antigravity | Provider::Grok => true,
            Provider::Claude | Provider::GrokDirect => false,
        },
        endpoint => {
            endpoint.map_or(shared, Endpoint::protocol) == Protocol::Messages
                && thinking::always_thinks(model)
        }
    }
}

/// Whether the client may offer no levels at all for this model. It refuses a
/// level then, so one that nobody chose stays out.
fn levels_unknown(endpoint: Option<&Endpoint>, model: &str) -> bool {
    matches!(endpoint, Some(Endpoint::Subscription(s)) if s.provider == Provider::Antigravity)
        && !["gemini-4-", "claude-"]
            .iter()
            .any(|known| model.starts_with(known))
}

/// One row of the table. Unset fields fall through to the next level.
#[derive(Clone, Default)]
struct Entry {
    model: Option<String>,
    endpoint: Option<Endpoint>,
    thinking: Option<Thinking>,
    max_output: Option<u32>,
    /// Milliseconds for one send and for a request with its retries. Only `world` and
    /// `world_meeting`.
    attempt_ms: Option<u64>,
    total_ms: Option<u64>,
}

#[derive(Clone, Default)]
pub(crate) struct Calls {
    background: Entry,
    kinds: BTreeMap<CallKind, Entry>,
    /// `PSYCHE_MAX_OUTPUT`, for a chat entry without its own limit.
    max_output: Option<u32>,
    /// What takes background work while the service in `background` is away.
    spare: Option<Entry>,
    /// The optional services with a key, the preferred one first.
    services: Vec<Service>,
    /// Nobody gave background work a connection of its own, so it goes where
    /// the conversation goes.
    follows: bool,
    /// Nobody named the model of background work.
    usual: bool,
}

/// The settings left after every fallback.
#[derive(Clone)]
pub(crate) struct Route {
    pub profile: CallProfile,
    /// `None` means the connection from `ICARUS_BASE_URL`.
    pub endpoint: Option<Endpoint>,
    /// Whether the table chose the thinking setting.
    chosen: bool,
    /// Takes over while `endpoint` is away. The owner never chose either.
    pub spare: Option<Box<Route>>,
}

pub(crate) struct Plan {
    /// Checks outside the named kinds.
    pub background: Route,
    pub chat: Option<Endpoint>,
    /// The format spoken at `ICARUS_BASE_URL`.
    pub format: Format,
    /// The protocol spoken there.
    shared: Protocol,
    kinds: BTreeMap<CallKind, Route>,
    /// The optional services a child can use.
    pub services: Vec<Service>,
}

impl Plan {
    pub fn route(&self, call: CallKind) -> &Route {
        self.kinds.get(&call).unwrap_or(&self.background)
    }

    /// Every configured route except the conversation's own.
    pub fn routes(&self) -> impl Iterator<Item = &Route> {
        self.kinds.values().chain([&self.background])
    }

    /// What to do when a background model refuses or does not answer. The model
    /// of the conversation never stands in, so the person has to know.
    pub fn advice(&self) -> String {
        let models: BTreeSet<&str> = self.routes().map(|r| r.profile.model.as_str()).collect();
        let models = Vec::from_iter(models).join(", ");
        format!(
            "Background work uses {models}. If that is not offered here, set {MODEL} to a model that is. psyche doctor checks it."
        )
    }

    /// The request form recorded for a connection. `None` is the shared one.
    pub fn format_of(&self, endpoint: &Option<Endpoint>) -> Format {
        endpoint
            .as_ref()
            .map_or(self.format, |endpoint| endpoint.protocol().format())
    }

    /// Whether a model is known to take these settings on a connection. This
    /// only fits a setting to a model that nobody chose it for, and tells a
    /// person what to expect. It never holds back a chosen setting.
    pub fn suits(
        &self,
        endpoint: &Option<Endpoint>,
        model: &str,
        effort: &str,
        thinking: Option<&Json>,
    ) -> bool {
        let known = match endpoint {
            Some(Endpoint::Subscription(s)) => match s.provider {
                Provider::Claude => effort != "minimal",
                Provider::ChatGpt | Provider::Codex => {
                    model != "gpt-6.2-sol" || effort != "minimal"
                }
                Provider::Antigravity => {
                    let highest = model.starts_with("gemini-") && model != "gemini-4-carbon";
                    let known = matches!(effort, "" | "low" | "medium" | "high");
                    thinking.is_none() && (known || (effort == "xhigh" && highest))
                }
                Provider::Grok => thinking.is_none(),
                Provider::GrokDirect => true,
            },
            Some(Endpoint::Service(Service::Coral(_))) => thinking.is_none(),
            endpoint => {
                let protocol = endpoint.as_ref().map_or(self.shared, Endpoint::protocol);
                let budget = thinking::budget(thinking).is_some();
                !(budget && protocol == Protocol::Messages && thinking::only_levels(model))
            }
        };
        known && (effort != "none" || !always_thinks(endpoint.as_ref(), self.shared, model))
    }
}

impl Route {
    /// For an engine whose own default differs from the kind's.
    pub fn profile_or(&self, effort: &str) -> CallProfile {
        let mut profile = self.profile.clone();
        if !self.chosen {
            profile.effort = effort.into();
        }
        profile
    }
}

/// Thinking when nobody chose it.
fn built_in(call: CallKind) -> Thinking {
    let effort = |level: &str| Thinking::Effort(level.into());
    match call {
        CallKind::Chat => Thinking::Default,
        CallKind::Extract => Thinking::Off,
        CallKind::Dreamer | CallKind::Reaction => effort("high"),
        CallKind::Summary | CallKind::Organize | CallKind::World | CallKind::WorldMeeting => {
            effort("low")
        }
    }
}

fn valid(text: &str) -> bool {
    !text.trim().is_empty() && !text.contains(char::is_control)
}

impl Calls {
    pub fn from_env() -> Result<Self, String> {
        Self::read_with(subscription::variable, crate::cloud::services())
    }

    #[cfg(test)]
    pub(crate) fn read(
        lookup: impl Fn(&str) -> Result<Option<String>, String>,
    ) -> Result<Self, String> {
        Self::read_with(lookup, &[])
    }

    pub(crate) fn read_with(
        lookup: impl Fn(&str) -> Result<Option<String>, String>,
        services: &[Service],
    ) -> Result<Self, String> {
        let mut calls = Self {
            services: services.to_vec(),
            ..Self::default()
        };
        if let Some(raw) = lookup(SETTING)? {
            let table: Map<String, Value> = serde_json::from_str(&raw)
                .map_err(|_| format!("{SETTING} must be a JSON object"))?;
            for (name, value) in table {
                if name == BACKGROUND {
                    calls.background = Entry::read(&name, value, &lookup)?;
                } else if let Some(call) = CallKind::parse(&name) {
                    calls
                        .kinds
                        .insert(call, Entry::read(&name, value, &lookup)?);
                } else {
                    // The name is not repeated. It could be a misplaced key.
                    let names = CallKind::ALL.map(CallKind::name).join(", ");
                    return Err(format!(
                        "{SETTING} has an unknown call kind. Use {BACKGROUND}, {names}"
                    ));
                }
            }
        }
        if let Some(raw) = lookup(MAX_OUTPUT).map_err(|_| format!("invalid {MAX_OUTPUT}"))? {
            let limit = output_limit(&raw)
                .ok_or_else(|| format!("{MAX_OUTPUT} must be a positive integer"))?;
            calls.max_output = Some(limit);
        }
        calls.follows = calls.background.endpoint.is_none();
        // A selected subscription or service stands in for the shared address
        // and key.
        let selected = subscription::selected(|name| lookup(name).ok().flatten())?;
        let gateway = lookup("PSYCHE_GATEWAY").ok().flatten().unwrap_or_default();
        let shared = match selected {
            Some(provider) => Some(Endpoint::Subscription(subscription::settings(
                provider, &lookup,
            )?)),
            None if crate::cloud::title_of(&gateway).is_some() => {
                let service = services.iter().find(|service| service.name() == gateway);
                let service = service
                    .ok_or_else(|| format!("PSYCHE_GATEWAY={gateway} needs a usable key"))?;
                Some(Endpoint::Service(service.clone()))
            }
            None => None,
        };
        if let Some(shared) = shared {
            let chat = calls.kinds.entry(CallKind::Chat).or_default();
            chat.endpoint.get_or_insert_with(|| shared.clone());
            calls.background.endpoint.get_or_insert(shared);
        }
        if calls.background.model.is_none() {
            let model = lookup(MODEL).map_err(|_| format!("invalid {MODEL}"))?;
            if model.as_deref().is_some_and(|model| !valid(model)) {
                return Err(format!("invalid {MODEL}"));
            }
            let chosen = model.is_some();
            let default = background_model(calls.background.endpoint.as_ref());
            calls.background.model = Some(model.unwrap_or_else(|| default.into()));
            calls.usual = !chosen;
            if !chosen {
                calls.prefer_service();
            }
        }
        Ok(calls)
    }

    /// Nobody chose a model for background work, so an optional service that is
    /// made for it comes first. What would have served it stays as the spare. A
    /// kind that names a model, or a budget that the service cannot take, was
    /// written for the other connection, and then everything stays there.
    fn prefer_service(&mut self) {
        let found = self.services.iter();
        let mut found = found.filter_map(|one| Some((one.clone(), one.background_model()?)));
        let Some((service, model)) = found.next().filter(|_| self.follows) else {
            return;
        };
        let budget = |entry: &Entry| matches!(entry.thinking, Some(Thinking::BudgetTokens(_)));
        let bound =
            |entry: &Entry| entry.endpoint.is_none() && (entry.model.is_some() || budget(entry));
        let mut kinds = self
            .kinds
            .iter()
            .filter(|(kind, _)| **kind != CallKind::Chat);
        if budget(&self.background) || kinds.any(|(_, entry)| bound(entry)) {
            return;
        }
        let service = Endpoint::Service(service);
        self.spare = Some(Entry {
            endpoint: self.background.endpoint.replace(service),
            model: self.background.model.replace(model.into()),
            ..Entry::default()
        });
    }

    /// These settings with the conversation on this connection. Background
    /// work without a connection of its own goes along. Models and thinking
    /// that were chosen for the earlier provider stay behind with it.
    pub fn through(&self, endpoint: Endpoint) -> Self {
        let mut calls = self.clone();
        let usual = background_model(Some(&endpoint));
        let max_output = self.chat().and_then(|entry| entry.max_output);
        let chat = Entry {
            endpoint: Some(endpoint.clone()),
            max_output,
            ..Entry::default()
        };
        calls.kinds.insert(CallKind::Chat, chat);
        if let Some(spare) = &mut calls.spare {
            spare.endpoint = Some(endpoint);
            spare.model = Some(usual.into());
        } else if self.follows {
            let followers = calls.kinds.values_mut().chain([&mut calls.background]);
            for entry in followers.filter(|entry| entry.endpoint.is_none()) {
                (entry.model, entry.thinking) = (None, None);
            }
            calls.background = Entry {
                endpoint: Some(endpoint),
                model: Some(usual.into()),
                thinking: None,
                ..calls.background
            };
        }
        calls
    }

    /// What answers the conversation. `None` is the shared address.
    pub fn chat_endpoint(&self) -> Option<&Endpoint> {
        self.chat()?.endpoint.as_ref()
    }

    /// The subscription that answers the conversation, if one does.
    pub fn chat_provider(&self) -> Option<Provider> {
        match self.chat_endpoint()? {
            Endpoint::Subscription(subscription) => Some(subscription.provider),
            Endpoint::Http(_) | Endpoint::Service(_) => None,
        }
    }

    /// Whether this is the model that background work got because nobody
    /// named one.
    pub fn usual(&self, model: &str) -> bool {
        self.usual && self.background.model.as_deref() == Some(model)
    }

    /// The optional services with a key, the preferred one first.
    pub fn services(&self) -> &[Service] {
        &self.services
    }

    fn chat(&self) -> Option<&Entry> {
        self.kinds.get(&CallKind::Chat)
    }

    pub fn chat_model(&self) -> Option<&str> {
        self.chat()?.model.as_deref()
    }

    pub fn chat_format(&self) -> Option<Format> {
        Some(self.chat_endpoint()?.protocol().format())
    }

    /// The effort and thinking object for a new session or a changed model.
    pub fn chat_thinking(&self) -> Option<(String, Option<Json>)> {
        Some(self.chat()?.thinking.as_ref()?.settings())
    }

    pub fn chat_max_output(&self) -> u32 {
        self.chat()
            .and_then(|c| c.max_output)
            .or(self.max_output)
            .unwrap_or(CHAT)
    }

    fn endpoints(&self) -> impl Iterator<Item = (&'static str, &Endpoint)> {
        self.kinds
            .iter()
            .map(|(call, entry)| (call.name(), entry))
            .chain([(BACKGROUND, &self.background)])
            .chain(self.spare.iter().map(|spare| (BACKGROUND, spare)))
            .filter_map(|(name, entry)| Some((name, entry.endpoint.as_ref()?)))
    }

    /// Values to redact from error texts.
    pub fn hidden(&self) -> Vec<String> {
        let services = self.services.iter().map(Service::hidden);
        let services = services.filter(|key| config::mask_credential(key));
        self.endpoints()
            .filter_map(|(_, endpoint)| endpoint.http())
            .flat_map(|endpoint| {
                let root = config::root(&endpoint.url).to_owned();
                let key = Some(endpoint.key.clone()).filter(|key| config::mask_credential(key));
                [Some(root), key]
            })
            .flatten()
            .chain(services.map(str::to_owned))
            .collect()
    }

    /// Open every connection once without sending anything.
    pub fn probe(&self) -> Result<(), String> {
        for (name, endpoint) in self.endpoints() {
            endpoint.open("").map_err(|_| match endpoint {
                Endpoint::Http(_) => {
                    format!("{SETTING}: {name}.endpoint has an invalid url, key or account")
                }
                Endpoint::Subscription(subscription) => {
                    subscription::missing(subscription.provider)
                }
                Endpoint::Service(service) => format!("{} cannot be used", service.name()),
            })?;
        }
        Ok(())
    }

    /// Resolve every kind. Chosen settings stay as they are, and the provider
    /// says at the call whether it takes them. The session's own settings
    /// therefore decide nothing here.
    pub fn plan(
        &self,
        format: Format,
        _model: &str,
        _effort: &str,
        _recorded: Option<&Json>,
        _max_output: u32,
    ) -> Result<Plan, String> {
        let selected = env::var("PSYCHE_FORMAT").ok();
        let riya = env::var("PSYCHE_GATEWAY").is_ok_and(|v| v == "RIYA" || v == "riya");
        self.plan_with(format, selected.as_deref(), riya)
    }

    pub(crate) fn plan_with(
        &self,
        session: Format,
        selected: Option<&str>,
        riya: bool,
    ) -> Result<Plan, String> {
        let chat = self.chat().and_then(|entry| entry.endpoint.clone());
        // Without its own endpoint the chat fixes the format spoken at
        // ICARUS_BASE_URL, as before. Otherwise only the setting can tell.
        let format = match &chat {
            None => session,
            Some(_) if riya => Format::Responses,
            Some(endpoint) => match selected {
                Some("anthropic-messages") => Format::Messages,
                Some("openai-responses") => Format::Responses,
                None if self.background.endpoint.is_some() => endpoint.protocol().format(),
                _ => {
                    return Err(format!(
                        "set PSYCHE_FORMAT for ICARUS_BASE_URL or give {SETTING} a {BACKGROUND}.endpoint"
                    ));
                }
            },
        };
        let shared = match format {
            Format::Messages => Protocol::Messages,
            Format::Responses if riya => Protocol::Chat,
            Format::Responses => Protocol::Responses,
        };
        let protocol = chat.as_ref().map_or(shared, Endpoint::protocol);
        if protocol.format() != session {
            return Err(format!(
                "{SETTING}: chat.endpoint uses a different wire format than this session. Start a new session or restore the endpoint"
            ));
        }
        let resolve = |entry: &Entry, (usual, standing_in): (&Entry, bool), default: Thinking| {
            let (protocol, shared) = (shared, usual);
            let endpoint = entry
                .endpoint
                .as_ref()
                .or(shared.endpoint.as_ref())
                .cloned();
            let chosen = entry.thinking.as_ref().or(shared.thinking.as_ref());
            let max_output = entry.max_output.or(shared.max_output);
            let thinking = chosen.unwrap_or(&default);
            let model = entry
                .model
                .as_ref()
                .or(shared.model.as_ref())
                .cloned()
                .unwrap_or_default();
            let (mut effort, object) = thinking.settings();
            // The owner chose a setting for the service in front of a spare,
            // and not for the spare.
            if effort == "none"
                && (chosen.is_none() || standing_in)
                && always_thinks(endpoint.as_ref(), protocol, &model)
            {
                effort = "low".into();
            }
            if chosen.is_none() && levels_unknown(endpoint.as_ref(), &model) {
                effort.clear();
            }
            // The service holds a request back until it has room.
            let queues =
                matches!(&endpoint, Some(Endpoint::Service(s)) if s.background_model().is_some());
            let wait = |own: Option<u64>, other: Option<u64>, least| {
                own.or((queues && other.is_none()).then_some(least))
            };
            Route {
                profile: CallProfile {
                    model,
                    effort,
                    thinking: object,
                    max_output,
                    attempt_ms: wait(entry.attempt_ms, entry.total_ms, QUEUED_ATTEMPT),
                    total_ms: wait(entry.total_ms, entry.attempt_ms, QUEUED_TOTAL),
                },
                endpoint,
                chosen: chosen.is_some(),
                spare: None,
            }
        };
        let spare = self.spare.as_ref().map(|spare| Entry {
            thinking: self.background.thinking.clone(),
            max_output: self.background.max_output,
            ..spare.clone()
        });
        let resolve = |entry: &Entry, default: Thinking| {
            let mut route = resolve(entry, (&self.background, false), default.clone());
            if let Some(spare) = spare.as_ref().filter(|_| entry.endpoint.is_none()) {
                route.spare = Some(Box::new(resolve(entry, (spare, true), default)));
            }
            route
        };
        let mut kinds = BTreeMap::new();
        for call in CallKind::ALL {
            if call == CallKind::Chat {
                continue;
            }
            let mut entry = self.kinds.get(&call).cloned().unwrap_or_default();
            // Meetings follow the rest of the world wherever they set nothing.
            if call == CallKind::WorldMeeting
                && let Some(world) = self.kinds.get(&CallKind::World)
            {
                entry = entry.or(world);
            }
            kinds.insert(call, resolve(&entry, built_in(call)));
        }
        // Whether to speak first and whether a correction holds in general.
        // The host sends its other checks with settings of their own.
        let background = resolve(&Entry::default(), Thinking::Effort("low".into()));
        Ok(Plan {
            background,
            chat,
            format,
            shared,
            kinds,
            services: self.services.clone(),
        })
    }
}

impl Entry {
    /// Each unset field from `other`.
    fn or(self, other: &Self) -> Self {
        let other = other.clone();
        Self {
            model: self.model.or(other.model),
            endpoint: self.endpoint.or(other.endpoint),
            thinking: self.thinking.or(other.thinking),
            max_output: self.max_output.or(other.max_output),
            attempt_ms: self.attempt_ms.or(other.attempt_ms),
            total_ms: self.total_ms.or(other.total_ms),
        }
    }

    fn read(
        name: &str,
        value: Value,
        lookup: &impl Fn(&str) -> Result<Option<String>, String>,
    ) -> Result<Self, String> {
        let refuse = |why: String| Err(format!("{SETTING}: {name}{why}"));
        let Value::Object(fields) = value else {
            return refuse(" must be an object".into());
        };
        let mut entry = Self::default();
        for (field, value) in fields {
            match field.as_str() {
                "model" => match value {
                    Value::String(model) if valid(&model) => entry.model = Some(model),
                    _ => return refuse(".model must be a model name".into()),
                },
                "endpoint" => {
                    let at = format!("{SETTING}: {name}.endpoint");
                    entry.endpoint = Some(endpoint(&at, value, lookup)?);
                }
                "thinking" => match thinking(&value) {
                    Some(thinking) => entry.thinking = Some(thinking),
                    None => {
                        return refuse(format!(
                            ".thinking must be default, off, a level such as {} or {{\"budget_tokens\": N}}",
                            EFFORTS.join(", ")
                        ));
                    }
                },
                "max_output_tokens" => match tokens(&value) {
                    Some(limit) if limit > 0 => entry.max_output = Some(limit),
                    _ => return refuse(".max_output_tokens must be a positive integer".into()),
                },
                "attempt_seconds" | "total_seconds"
                    if [CallKind::World, CallKind::WorldMeeting]
                        .iter()
                        .any(|call| call.name() == name) =>
                {
                    let seconds = tokens(&value).filter(|s| (1..=MAX_WAIT).contains(s));
                    let Some(seconds) = seconds else {
                        return refuse(format!(
                            ".{field} must be a whole number from 1 to {MAX_WAIT}"
                        ));
                    };
                    let limit = if field == "total_seconds" {
                        &mut entry.total_ms
                    } else {
                        &mut entry.attempt_ms
                    };
                    *limit = Some(u64::from(seconds) * 1000);
                }
                "attempt_seconds" | "total_seconds" => {
                    return refuse(format!(".{field} applies only to world and world_meeting"));
                }
                _ => {
                    return refuse(
                        " has an unknown setting. Use model, endpoint, thinking or max_output_tokens"
                            .into(),
                    );
                }
            }
        }
        if let (Some(attempt), Some(total)) = (entry.attempt_ms, entry.total_ms)
            && attempt > total
        {
            return refuse(".attempt_seconds must not exceed total_seconds".into());
        }
        Ok(entry)
    }
}

/// Read an output limit given as text by an option or a variable.
pub(crate) fn output_limit(text: &str) -> Option<u32> {
    text.parse().ok().filter(|&limit| limit > 0)
}

fn tokens(value: &Value) -> Option<u32> {
    value.as_u64()?.try_into().ok()
}

fn thinking(value: &Value) -> Option<Thinking> {
    match value {
        Value::String(name) => Thinking::parse(name),
        Value::Object(fields) if fields.len() == 1 => {
            tokens(fields.get("budget_tokens")?).map(Thinking::BudgetTokens)
        }
        _ => None,
    }
}

// The URL, format and key belong to one provider. They are inherited only
// together, so one provider's key can never reach another. `at` names the
// setting in errors.
pub(crate) fn endpoint(
    at: &str,
    value: Value,
    lookup: &impl Fn(&str) -> Result<Option<String>, String>,
) -> Result<Endpoint, String> {
    let refuse = |why: &str| format!("{at}{why}");
    let Value::Object(mut fields) = value else {
        return Err(refuse(" must be an object"));
    };
    let mut take = |field: &str| match fields.remove(field) {
        Some(Value::String(text)) if valid(&text) => Ok(Some(text)),
        None => Ok(None),
        Some(_) => Err(refuse(&format!(".{field} must be text"))),
    };
    if let Some(name) = take("subscription")? {
        let provider = Provider::parse(&name).filter(|_| fields.is_empty());
        let provider = provider.ok_or_else(|| {
            refuse(
                ".subscription must be claude, chatgpt, codex, grok, grok-direct or antigravity, with no other setting",
            )
        })?;
        return subscription::settings(provider, lookup).map(Endpoint::Subscription);
    }
    let mut take = |field: &str| match fields.remove(field) {
        Some(Value::String(text)) if valid(&text) => Ok(Some(text)),
        None => Ok(None),
        Some(_) => Err(refuse(&format!(".{field} must be text"))),
    };
    let (url, format, variable, account) = (
        take("url")?,
        take("wire_format")?,
        take("api_key_env")?,
        take("account")?,
    );
    if !fields.is_empty() {
        return Err(refuse(
            " has an unknown setting. Use subscription alone, or url, wire_format, api_key_env and account",
        ));
    }
    let url = url.ok_or_else(|| refuse(".url is missing"))?;
    let protocol = format.as_deref().and_then(Protocol::parse).ok_or_else(|| {
        refuse(".wire_format must be anthropic-messages, openai-responses or openai-chat")
    })?;
    // Refusing other names keeps a pasted key out of the table and lets the
    // tool worker drop every key without knowing this configuration.
    let variable = variable
        .filter(|name| {
            name.strip_prefix(KEY_PREFIX).is_some_and(|rest| {
                !rest.is_empty()
                    && rest
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            })
        })
        .ok_or_else(|| {
            refuse(&format!(
                ".api_key_env must name an environment variable that starts with {KEY_PREFIX}"
            ))
        })?;
    let key = lookup(&variable)
        .ok()
        .flatten()
        .filter(|key| valid(key))
        .ok_or_else(|| {
            refuse(&format!(
                ".api_key_env names {variable}, which has no usable key"
            ))
        })?;
    if account.is_some() && protocol != Protocol::Chat {
        return Err(refuse(".account applies only to openai-chat"));
    }
    Ok(Endpoint::Http(Connection {
        protocol,
        url,
        key,
        account: account.unwrap_or(variable),
    }))
}

#[cfg(test)]
mod tests;
