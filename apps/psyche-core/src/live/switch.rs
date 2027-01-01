// SPDX-License-Identifier: AGPL-3.0-only
//! The connections that one session can use, and which one answers now. A
//! person can move the conversation to another provider between runs. A child
//! session stays on the connection it began on, also after a restart.
//!
//! Engines keep the connection the session opened with. When the session opens
//! again, they start on the one it moved to.
use super::*;
use crate::{
    calls::Endpoint,
    cloud::Service,
    protocol::GATEWAY,
    windows::{self, Windows},
};
use psys_model::Provider;
use psys_outlets::model::{Answering, Diagnostic, Model};
use psys_runtime::{Routes, SummaryModel};
use psys_types::{Cancel, Format, ModelError, Opening, Request, SessionKey, Wire};
use std::{collections::HashMap, sync::RwLock};

/// Wraps a connection the way the runtime has to see it.
type Wrap = dyn Fn(Arc<Gateway>) -> Arc<dyn Model> + Send + Sync;
/// The name of a route in the journal, beside each change of the model.
pub(super) const VIA: &str = "via";

/// One connection with everything that depends on it.
pub(crate) struct Route {
    pub calls: Calls,
    pub gateway: Arc<Gateway>,
    tiers: Arc<tiers::Tiers>,
    model: Arc<dyn Model>,
    summary: SummaryModel,
}

impl Route {
    pub fn provider(&self) -> Option<Provider> {
        self.calls.chat_provider()
    }

    pub fn name(&self) -> &'static str {
        match self.service() {
            Some(service) => service.name(),
            None => self.provider().map_or(GATEWAY, Provider::name),
        }
    }

    pub fn service(&self) -> Option<&Service> {
        match self.endpoint()? {
            Endpoint::Service(service) => Some(service),
            _ => None,
        }
    }

    pub fn endpoint(&self) -> Option<&Endpoint> {
        self.calls.chat_endpoint()
    }

    /// The format of a model here. At an address that says nothing about its
    /// format, the one in use stays.
    pub fn format(&self, model: &str, now: Format) -> Format {
        match self.endpoint() {
            Some(endpoint) => endpoint.protocol().format(),
            None => config::model(Some(model)).map_or(now, |c| c.format),
        }
    }
}

struct State {
    /// Every connection that was opened.
    routes: Vec<Arc<Route>>,
    /// The one that answers the conversation.
    now: Arc<Route>,
    /// Child sessions with the connection each one began on. `None` if it
    /// cannot be opened again.
    children: HashMap<SessionKey, Option<Arc<Route>>>,
}

/// Whether nothing speaks against this provider for a model of that name.
fn made_by(provider: Option<Provider>, model: &str) -> bool {
    let Some(provider) = provider else {
        return true;
    };
    windows::makers(model).is_none_or(|makers| makers.contains(&provider))
}

/// Answers a child whose own connection is gone. Another account must not get
/// its work instead.
struct Gone;

impl Model for Gone {
    fn wire(&self, _: &Request) -> Result<Wire, ModelError> {
        Err(ModelError::Fatal(GONE.into()))
    }

    fn diagnostic(&self, error: &ModelError) -> Option<Diagnostic> {
        matches!(error, ModelError::Fatal(why) if why == GONE).then_some(Diagnostic {
            text: GONE,
            resumes: None,
        })
    }

    fn send<'a>(
        &'a self,
        _: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async { Err(ModelError::Fatal(GONE.into())) })
    }
}

const GONE: &str = "The provider this agent began on is not available on this computer any more.";

pub(crate) struct Switch {
    /// The settings of the environment, whatever answers now.
    env: Calls,
    /// The person chose the gateway, so the session keeps to it.
    pinned: bool,
    affinity: String,
    windows: Windows,
    wrap: Box<Wrap>,
    /// Supplies the output limit for later connections.
    opening: Opening,
    state: RwLock<State>,
}

impl Switch {
    pub(super) fn new(
        (env, calls): (Calls, Calls),
        tiers: Arc<tiers::Tiers>,
        opening: &Opening,
        affinity: &str,
        windows: Windows,
        wrap: Box<Wrap>,
    ) -> Self {
        let first = Self::route(calls, tiers, &opening.model, &windows, &wrap);
        let first = Arc::new(first);
        Self {
            env,
            pinned: pinned(),
            affinity: affinity.into(),
            windows,
            wrap,
            opening: opening.clone(),
            state: RwLock::new(State {
                routes: vec![first.clone()],
                now: first,
                children: HashMap::new(),
            }),
        }
    }

    fn route(
        calls: Calls,
        tiers: Arc<tiers::Tiers>,
        model: &str,
        windows: &Windows,
        wrap: &Wrap,
    ) -> Route {
        let gateway = tiers.foreground(model);
        Route {
            model: wrap(gateway.clone()),
            summary: tiers.summary(windows),
            calls,
            gateway,
            tiers,
        }
    }

    fn state(&self) -> std::sync::RwLockReadGuard<'_, State> {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn change(&self) -> std::sync::RwLockWriteGuard<'_, State> {
        self.state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The connection that answers the conversation.
    pub fn now(&self) -> Arc<Route> {
        self.state().now.clone()
    }

    /// The connection of a session. Only a child can have lost its own.
    fn of(&self, session: &SessionKey) -> Option<Arc<Route>> {
        let state = self.state();
        let child = state.children.get(session).cloned();
        child.unwrap_or_else(|| Some(state.now.clone()))
    }

    /// Keep a child on the route its journal names, or for a new one on the
    /// route in use. Returns the name to record.
    pub fn bind(
        &self,
        child: &SessionKey,
        recorded: Option<(String, Option<String>)>,
    ) -> &'static str {
        let now = self.now();
        let route = match recorded {
            Some((model, Some(via))) if !self.pinned && via != now.name() => {
                let calls = self.named(&via);
                calls
                    .and_then(|calls| self.open(calls, &model, &self.opening))
                    .ok()
            }
            _ => Some(now.clone()),
        };
        let name = route.as_ref().map_or(now.name(), |route| route.name());
        self.change().children.insert(child.clone(), route);
        name
    }

    pub fn pinned(&self) -> bool {
        self.pinned
    }

    /// The gateway of the environment, unless that is a subscription or an
    /// optional service.
    pub fn address(&self) -> Option<&Calls> {
        addressed(&self.env).then_some(&self.env)
    }

    /// The optional services with a key.
    pub fn services(&self) -> &[Service] {
        self.env.services()
    }

    /// The settings for a conversation on this connection.
    pub fn through(&self, endpoint: Endpoint) -> Calls {
        through(&self.env, endpoint)
    }

    /// Open the connection, or find it open. This sends nothing.
    pub fn open(&self, calls: Calls, model: &str, now: &Opening) -> Result<Arc<Route>, String> {
        let same = |route: &&Arc<Route>| route.endpoint() == calls.chat_endpoint();
        if let Some(open) = self.state().routes.iter().find(same) {
            return Ok(open.clone());
        }
        if let Some(Endpoint::Subscription(s)) = calls.chat_endpoint()
            && !subscription::installed(s)
        {
            return Err(subscription::missing(s.provider));
        }
        let format = match calls.chat_format() {
            Some(format) => format,
            None => config::model(Some(model)).map_err(str::to_owned)?.format,
        };
        let plan = calls.plan(format, model, "", None, now.max_output)?;
        let base = self.state().routes[0].tiers.clone();
        let tiers = base
            .beside(plan, &self.affinity)
            .map_err(|Failure(_, why)| why)?;
        let route = Self::route(calls, Arc::new(tiers), model, &self.windows, &self.wrap);
        let route = Arc::new(route);
        self.change().routes.push(route.clone());
        Ok(route)
    }

    /// Where a change of the model leads. `provider` names a route. A model can
    /// name it too, as in `claude:opus`. Otherwise its own name decides, and one
    /// that says nothing stays on the connection in use.
    pub fn find(
        &self,
        model: String,
        provider: Option<&str>,
        now: &Opening,
    ) -> Result<(Arc<Route>, String), String> {
        let here = self.now();
        let known = |name: &str| {
            let service = crate::cloud::title_of(name).is_some();
            service || name == GATEWAY || Provider::parse(name).is_some()
        };
        let (provider, model) = match model.split_once(':') {
            Some((name, rest)) if provider.is_none() && known(name) && !rest.is_empty() => {
                (Some(name.to_owned()), rest.to_owned())
            }
            _ => (provider.map(str::to_owned), model),
        };
        let provider = match provider {
            Some(name) => name,
            // Its own model, also without the maker.
            None if here.service().is_some_and(|s| s.serves(&model).is_some()) => {
                here.name().to_owned()
            }
            // An address can serve a model of any name.
            None if self.pinned || here.name() == GATEWAY => return Ok((here, model)),
            None if let Some(service) = serving(self.services(), &model) => service.name().into(),
            // No maker uses such a name, so nothing else could know it.
            None if here.service().is_some() && windows::makers(&model).is_none() => {
                return Ok((here, model));
            }
            None if here.service().is_none()
                && (made_by(here.provider(), &model) || listed(&here, &model)) =>
            {
                return Ok((here, model));
            }
            None => {
                let makers = windows::makers(&model).unwrap_or_default();
                let found = subscription::discovered(&subscription::variable);
                match found.iter().find(|s| makers.contains(&s.provider)) {
                    Some(settings) => settings.provider.name().to_owned(),
                    // This client also serves models of other makers.
                    None if here.provider() == Some(Provider::Antigravity) => {
                        return Ok((here, model));
                    }
                    None => {
                        let maker = makers.first().copied().unwrap_or(Provider::Claude);
                        return Err(format!(
                            "{model} needs {}, which is not signed in on this computer. Use /login {}, or /model {}:{model} to send the name to the connection in use",
                            subscription::title(maker),
                            maker.name(),
                            here.name()
                        ));
                    }
                }
            }
        };
        let service = self.services().iter().find(|s| s.name() == provider);
        let model = match service.and_then(|service| service.serves(&model)) {
            Some(own) => own.to_owned(),
            None => model,
        };
        if provider == here.name() {
            return Ok((here, model));
        }
        if self.pinned {
            return Err(format!(
                "PSYCHE_GATEWAY keeps this session on {}. Unset it to choose a model of another provider",
                crate::protocol::provider_title(here.name())
            ));
        }
        Ok((self.open(self.named(&provider)?, &model, now)?, model))
    }

    /// The settings of a route by its name.
    fn named(&self, route: &str) -> Result<Calls, String> {
        if route == GATEWAY {
            let address = self.address().filter(|_| config::gateway().is_ok());
            return Ok(address
                .ok_or("no model gateway is configured. Set ICARUS_BASE_URL and ICARUS_API_KEY")?
                .clone());
        }
        if let Some(title) = crate::cloud::title_of(route) {
            let service = self.services().iter().find(|s| s.name() == route);
            let service = service.ok_or_else(|| format!("{title} has no usable key"))?;
            return Ok(self.through(Endpoint::Service(service.clone())));
        }
        let provider = Provider::parse(route).ok_or("unknown provider")?;
        let settings = subscription::settings(provider, subscription::variable)?;
        Ok(self.through(Endpoint::Subscription(settings)))
    }

    /// Answer the conversation on this route. Returns the one before, to go
    /// back to if the change is not recorded.
    pub fn enter(&self, route: Arc<Route>) -> Arc<Route> {
        std::mem::replace(&mut self.change().now, route)
    }

    pub fn worker_model(self: &Arc<Self>) -> Arc<psys_runtime::ChildModel> {
        let switch = self.clone();
        Arc::new(move |parent, worker| switch.now().tiers.worker_model()(parent, worker))
    }

    /// Another connection for one child, wrapped like the conversation's own.
    pub fn child_connection(self: &Arc<Self>) -> Arc<psys_runtime::ChildConnections> {
        let switch = self.clone();
        Arc::new(move |route| {
            let tiers = switch.now().tiers.clone();
            let (gateway, window) = tiers.worker_connection(route, &switch.windows)?;
            Ok(psys_runtime::ChildConnection {
                model: (switch.wrap)(gateway),
                window,
            })
        })
    }
}

impl Routes for Switch {
    fn model(&self, session: &SessionKey) -> Arc<dyn Model> {
        let route = self.of(session);
        route.map_or_else(|| Arc::new(Gone) as _, |route| route.model.clone())
    }

    fn summary(&self, session: &SessionKey) -> SummaryModel {
        self.of(session).map_or_else(
            || SummaryModel::new(String::new(), Arc::new(Gone)),
            |route| route.summary.clone(),
        )
    }

    fn window(&self, session: &SessionKey, model: &str) -> Option<u64> {
        let route = self.of(session)?;
        self.windows.through(route.endpoint()).of(model)
    }
}

/// Whether the client of this route lists the model for the account.
fn listed(route: &Route, model: &str) -> bool {
    let Some(Endpoint::Subscription(settings)) = route.endpoint() else {
        return false;
    };
    crate::catalog::saved(settings).is_some_and(|all| all.iter().any(|one| one.id == model))
}

pub(super) fn pinned() -> bool {
    subscription::pinned(|name| std::env::var(name).ok())
}

fn through(env: &Calls, endpoint: Endpoint) -> Calls {
    let same = match &endpoint {
        Endpoint::Subscription(s) => env.chat_provider() == Some(s.provider),
        endpoint => env.chat_endpoint() == Some(endpoint),
    };
    if same {
        env.clone()
    } else {
        env.through(endpoint)
    }
}

/// Whether these settings name an address of the person's own.
fn addressed(env: &Calls) -> bool {
    !matches!(
        env.chat_endpoint(),
        Some(Endpoint::Subscription(_) | Endpoint::Service(_))
    )
}

/// The first optional service with this model.
fn serving<'a>(services: &'a [Service], model: &str) -> Option<&'a Service> {
    services.iter().find(|one| one.serves(model).is_some())
}

/// The settings for a session that opens. A new one goes to the provider that
/// makes its model. An earlier one goes back to where it was.
pub(super) fn opening(env: &Calls, model: &str, recorded: Option<&str>) -> Result<Calls, Failure> {
    let first = env.chat_provider();
    if pinned() || recorded == Some(GATEWAY) && addressed(env) {
        return Ok(env.clone());
    }
    let wrong = |why: String| Failure(Exit::Config, why);
    if let Some((name, title)) = recorded.and_then(|n| Some((n, crate::cloud::title_of(n)?))) {
        let service = env.services().iter().find(|s| s.name() == name);
        let service = service.ok_or_else(|| {
            wrong(format!(
                "this conversation last used {title}, which has no usable key now"
            ))
        })?;
        return Ok(through(env, Endpoint::Service(service.clone())));
    }
    if let Some(provider) = recorded.and_then(Provider::parse) {
        if first == Some(provider) {
            return Ok(env.clone());
        }
        let settings = subscription::settings(provider, subscription::variable).map_err(wrong)?;
        if !subscription::installed(&settings) {
            return Err(wrong(format!(
                "this conversation last used {}, but {}",
                subscription::title(provider),
                subscription::missing(provider)
            )));
        }
        return Ok(through(env, Endpoint::Subscription(settings)));
    }
    if recorded.is_none()
        && !addressed(env)
        && let Some(service) = serving(env.services(), model)
    {
        return Ok(through(env, Endpoint::Service(service.clone())));
    }
    let on_service = matches!(env.chat_endpoint(), Some(Endpoint::Service(_)));
    if made_by(first, model) && !(on_service && windows::makers(model).is_some()) {
        return Ok(env.clone());
    }
    let makers = windows::makers(model).unwrap_or_default();
    let mut found = subscription::discovered(&subscription::variable).into_iter();
    let found = found.find(|s| makers.contains(&s.provider) && subscription::installed(s));
    Ok(found.map_or_else(
        || env.clone(),
        |settings| through(env, Endpoint::Subscription(settings)),
    ))
}

/// The name of the route to write beside the next change of the model.
#[derive(Clone, Default)]
pub(crate) struct Via(Arc<std::sync::Mutex<Option<&'static str>>>);

impl Via {
    pub fn set(&self, name: &'static str) {
        *self.0.lock().unwrap_or_else(|lock| lock.into_inner()) = Some(name);
    }

    pub fn attach(&self, envelope: &mut serde_json::Value) {
        let name = *self.0.lock().unwrap_or_else(|lock| lock.into_inner());
        let kind = envelope["item"]["kind"].as_str();
        if let (Some(name), Some("opened" | "model_changed")) = (name, kind) {
            envelope[VIA] = name.into();
        }
    }

    /// The model a journal ends with, and the route it was chosen on.
    pub fn recorded(lines: &[Json]) -> Option<(String, Option<String>)> {
        let marked = |line: &&Json| {
            let text = &line.0;
            text.contains(r#""model_changed""#) || text.contains(r#""opened""#)
        };
        let read = |line: &Json| {
            let line: serde_json::Value = serde_json::from_str(&line.0).ok()?;
            let item = &line["item"];
            matches!(item["kind"].as_str(), Some("opened" | "model_changed")).then_some(())?;
            Some((
                item["data"]["model"].as_str()?.to_owned(),
                line[VIA].as_str().map(str::to_owned),
            ))
        };
        lines.iter().rev().filter(marked).find_map(read)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_model::Subscription;

    fn subscription(provider: Provider, folder: &Path) -> Subscription {
        Subscription {
            provider,
            sign_ins: vec![psys_model::SignIn {
                account: "work".into(),
                directory: Some(folder.into()),
                managed: false,
            }],
            pin: None,
            order: vec![],
            program: Some(std::env::current_exe().unwrap()),
            state: None,
            oauth: None,
            cutoff: Default::default(),
        }
    }

    #[test]
    fn a_child_keeps_the_connection_it_began_on() {
        let dir = tempfile::tempdir().unwrap();
        let key = |name: &str| SessionKey {
            owner: psys_types::Owner::new("product", "person", "agent").unwrap(),
            name: name.into(),
        };
        let opening = Opening {
            // Both connections can serve a model of this name.
            model: "shared".into(),
            max_output: 1000,
            affinity: key("talk"),
            format: Format::Messages,
            effort: String::new(),
            thinking: None,
            lane: Lane("chat".into()),
            fixed: String::new(),
            tail: String::new(),
            tools: vec![],
            shape: None,
            parent: None,
            grant: ChildGrant {
                tools: vec![],
                folder: ".".into(),
                limits: Limits {
                    turns: 2,
                    retries: 1,
                    deaths: 1,
                    all_deaths: 1,
                    ms: 1000,
                },
            },
        };
        let env = Calls::read(|_| Ok(None)).unwrap();
        let env = env.through(Endpoint::Subscription(subscription(
            Provider::ChatGpt,
            dir.path(),
        )));
        let plan = env
            .plan(Format::Responses, "shared", "", None, opening.max_output)
            .unwrap();
        let tiers = tiers::Tiers::open(dir.path(), &key("talk"), plan, "a")
            .ok()
            .unwrap();
        let mut switch = Switch::new(
            (env.clone(), env),
            Arc::new(tiers),
            &opening,
            "a",
            Windows::default(),
            Box::new(|gateway| gateway),
        );
        switch.pinned = false;
        let name =
            |switch: &Switch, session: &str| switch.of(&key(session)).map(|route| route.name());
        assert_eq!(switch.bind(&key("first"), None), "chatgpt");
        let claude = switch.through(Endpoint::Subscription(subscription(
            Provider::Claude,
            dir.path(),
        )));
        let claude = switch.open(claude, "shared", &opening).unwrap();
        let before = switch.enter(claude);
        assert_eq!(name(&switch, "talk"), Some("claude"));
        assert_eq!(name(&switch, "first"), Some("chatgpt"));
        assert_eq!(switch.bind(&key("second"), None), "claude");
        // A record from before routes were written names none.
        let old = Some(("shared".to_owned(), None));
        assert_eq!(switch.bind(&key("old"), old), "claude");
        // Nobody else gets the work of a child whose connection is gone.
        let gone = Some(("shared".to_owned(), Some("nobody".to_owned())));
        switch.bind(&key("gone"), gone);
        assert_eq!(name(&switch, "gone"), None);
        assert_eq!(Routes::window(&switch, &key("gone"), "shared"), None);
        switch.enter(before);
        assert_eq!(name(&switch, "talk"), Some("chatgpt"));
        assert_eq!(name(&switch, "second"), Some("claude"));
    }
}
