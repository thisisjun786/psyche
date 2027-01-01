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
use std::{collections::BTreeMap, env, sync::Arc};

pub(crate) const SETTING: &str = "PSYCHE_CALL_KINDS";
/// Tool processes never receive variables with this prefix.
pub(crate) const KEY_PREFIX: &str = "PSYCHE_KEY_";
const BACKGROUND: &str = "background";
const MODEL: &str = "PSYCHE_BACKGROUND_MODEL";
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

const ONLY_LEVELS: &str = "This provider's official client takes only thinking levels. Use low or default instead of off or a token budget.";

const NO_LEVEL: &str = "This provider's official client does not offer this thinking level for the model. Use low, medium, high or default.";

/// Known limits of a model on its connection. `None` is the shared address,
/// which speaks `shared`. An official client adapts its own requests.
fn check_model(
    endpoint: Option<&Endpoint>,
    shared: Protocol,
    model: &str,
    (effort, object): (&str, Option<&Json>),
) -> Result<(), &'static str> {
    match endpoint {
        Some(Endpoint::Subscription(s)) if s.provider == Provider::ChatGpt => {
            psys_model::chatgpt::check_effort(model, effort)
        }
        // These clients have no switch to turn thinking off and take no budget,
        // so they refuse both before anything is sent.
        Some(Endpoint::Subscription(s))
            if matches!(s.provider, Provider::Antigravity | Provider::Grok)
                && (effort == "none" || object.is_some()) =>
        {
            Err(ONLY_LEVELS)
        }
        Some(Endpoint::Subscription(s)) if s.provider == Provider::Antigravity => {
            let highest = model.starts_with("gemini-") && model != "gemini-4-carbon";
            match effort {
                "" | "low" | "medium" | "high" => Ok(()),
                "xhigh" if highest => Ok(()),
                _ => Err(NO_LEVEL),
            }
        }
        Some(Endpoint::Subscription(s))
            if s.provider == Provider::Claude && effort == "minimal" =>
        {
            Err(NO_LEVEL)
        }
        Some(Endpoint::Subscription(_)) => Ok(()),
        endpoint if endpoint.map_or(shared, Endpoint::protocol) == Protocol::Messages => {
            thinking::check_claude(model, effort, object)
        }
        _ => Ok(()),
    }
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

    /// The request form recorded for a connection. `None` is the shared one.
    pub fn format_of(&self, endpoint: &Option<Endpoint>) -> Format {
        endpoint
            .as_ref()
            .map_or(self.format, |endpoint| endpoint.protocol().format())
    }

    /// Whether a connection takes these settings for a model.
    pub fn takes(
        &self,
        endpoint: &Option<Endpoint>,
        model: &str,
        effort: &str,
        thinking: Option<&Json>,
    ) -> bool {
        let fits = match endpoint {
            Some(Endpoint::Subscription(s)) if s.provider == Provider::Codex => {
                psys_model::chatgpt::check_effort(model, effort).is_ok()
            }
            Some(Endpoint::Service(Service::Coral(_))) => thinking.is_none(),
            _ => true,
        };
        fits && check_model(endpoint.as_ref(), self.shared, model, (effort, thinking)).is_ok()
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

/// Thinking and output tokens when nobody chose them.
fn built_in(call: CallKind, chat: u32) -> (Thinking, u32) {
    let effort = |level: &str| Thinking::Effort(level.into());
    match call {
        CallKind::Chat => (Thinking::Default, chat),
        CallKind::Summary => (effort("low"), chat),
        CallKind::Extract => (Thinking::Off, MEMORY),
        CallKind::Organize => (effort("low"), MEMORY),
        CallKind::Dreamer | CallKind::Reaction => (effort("high"), MEMORY),
        CallKind::World | CallKind::WorldMeeting => (effort("low"), WORLD),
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

    /// Resolve every kind and reject settings its connection cannot carry.
    /// Use the resolved session settings, including any recorded model change.
    pub fn plan(
        &self,
        format: Format,
        model: &str,
        effort: &str,
        recorded: Option<&Json>,
        max_output: u32,
    ) -> Result<Plan, String> {
        let selected = env::var("PSYCHE_FORMAT").ok();
        let riya = env::var("PSYCHE_GATEWAY").is_ok_and(|v| v == "RIYA" || v == "riya");
        self.plan_with(
            format,
            model,
            (effort, recorded),
            max_output,
            selected.as_deref(),
            riya,
        )
    }

    pub(crate) fn plan_with(
        &self,
        session: Format,
        model: &str,
        (effort, recorded): (&str, Option<&Json>),
        max_output: u32,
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
        let speaks =
            |endpoint: &Option<Endpoint>| endpoint.as_ref().map_or(shared, Endpoint::protocol);
        let refuse = |name: &str, why: String| format!("{SETTING}: {name}: {why}");

        let protocol = speaks(&chat);
        if protocol.format() != session {
            return Err(format!(
                "{SETTING}: chat.endpoint uses a different wire format than this session. Start a new session or restore the endpoint"
            ));
        }
        if effort != "none"
            && let Some(tokens) = thinking::budget(recorded)
        {
            Thinking::BudgetTokens(tokens)
                .check(protocol, max_output)
                .map_err(|why| refuse("chat", why))?;
        }
        // A changed model takes this setting under the session's own limit.
        if let Some(chosen) = self.chat().and_then(|entry| entry.thinking.as_ref()) {
            chosen
                .check(protocol, max_output)
                .map_err(|why| refuse("chat", why))?;
        }

        check_model(chat.as_ref(), shared, model, (effort, recorded))
            .map_err(|why| refuse("chat", why.into()))?;

        let most = |endpoint: &Option<Endpoint>| match endpoint {
            Some(Endpoint::Service(service)) => service.max_output(),
            _ => None,
        };
        let fits = |name: &str, endpoint: &Option<Endpoint>, asked: u32| match most(endpoint) {
            Some(most) if asked > most => {
                let why = format!("this connection takes at most {most} output tokens");
                Err(refuse(name, why))
            }
            _ => Ok(()),
        };
        fits("chat", &chat, max_output)?;

        let resolve = |name: &str,
                       entry: &Entry,
                       (usual, standing_in): (&Entry, bool),
                       built: (Thinking, u32)| {
            let ((default, limit), protocol, shared) = (built, shared, usual);
            let endpoint = entry
                .endpoint
                .as_ref()
                .or(shared.endpoint.as_ref())
                .cloned();
            let chosen = entry.thinking.as_ref().or(shared.thinking.as_ref());
            let max_output = entry.max_output.or(shared.max_output);
            let thinking = chosen.unwrap_or(&default);
            thinking
                .check(speaks(&endpoint), max_output.unwrap_or(limit))
                .map_err(|why| refuse(name, why))?;
            fits(name, &endpoint, max_output.unwrap_or(limit))?;
            let model = entry
                .model
                .as_ref()
                .or(shared.model.as_ref())
                .cloned()
                .unwrap_or_default();
            let (mut effort, mut object) = thinking.settings();
            let settings = (effort.as_str(), object.as_ref());
            if let Err(why) = check_model(endpoint.as_ref(), protocol, &model, settings) {
                // The owner chose the setting for the service in front of a
                // spare. Only that choice may stop the session.
                if chosen.is_some() && !standing_in {
                    return Err(refuse(name, why.into()));
                }
                (effort, object) = ("low".into(), None);
            }
            // The service holds a request back until it has room.
            let queues =
                matches!(&endpoint, Some(Endpoint::Service(s)) if s.background_model().is_some());
            let wait = |own: Option<u64>, other: Option<u64>, least| {
                own.or((queues && other.is_none()).then_some(least))
            };
            Ok::<_, String>(Route {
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
            })
        };
        let spare = self.spare.as_ref().map(|spare| Entry {
            thinking: self.background.thinking.clone(),
            max_output: self.background.max_output,
            ..spare.clone()
        });
        let resolve = |name: &str, entry: &Entry, built: (Thinking, u32)| {
            let mut route = resolve(name, entry, (&self.background, false), built.clone())?;
            if let Some(spare) = spare.as_ref().filter(|_| entry.endpoint.is_none()) {
                route.spare = Some(Box::new(resolve(name, entry, (spare, true), built)?));
            }
            Ok::<_, String>(route)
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
            let route = resolve(call.name(), &entry, built_in(call, max_output))?;
            kinds.insert(call, route);
        }
        // Whether to speak first and whether a correction holds in general.
        // The host sends its other checks with settings of their own.
        let light = (Thinking::Effort("low".into()), max_output);
        let background = resolve(BACKGROUND, &Entry::default(), light)?;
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
                            ".thinking must be default, off, {} or {{\"budget_tokens\": N}}",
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
