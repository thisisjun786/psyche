// SPDX-License-Identifier: AGPL-3.0-only
//! The connections that one session can use, and which one answers now. A
//! person can move the conversation to another provider between runs. Workers
//! keep the model they opened with, so an earlier connection stays reachable.
//!
//! Engines keep the connection the session opened with. When the session opens
//! again, they start on the one it moved to.
use super::*;
use crate::{
    calls::Endpoint,
    protocol::GATEWAY,
    windows::{self, Windows},
};
use psys_model::{Provider, Subscription};
use psys_runtime::{Routes, SummaryModel};
use psys_types::{Format, Opening};
use std::sync::RwLock;

/// Wraps a connection the way the runtime has to see it.
type Wrap = dyn Fn(Arc<Gateway>) -> Arc<dyn psys_outlets::model::Model> + Send + Sync;
/// The name of a route in the journal, beside each change of the model.
pub(super) const VIA: &str = "via";

/// One connection with everything that depends on it.
pub(crate) struct Route {
    pub calls: Calls,
    pub gateway: Arc<Gateway>,
    tiers: Arc<tiers::Tiers>,
    model: Arc<dyn psys_outlets::model::Model>,
    summary: SummaryModel,
}

impl Route {
    pub fn provider(&self) -> Option<Provider> {
        self.calls.chat_provider()
    }

    pub fn name(&self) -> &'static str {
        self.provider().map_or(GATEWAY, Provider::name)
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
    routes: Vec<Arc<Route>>,
    /// Which route each model of this session was chosen on, the latest last.
    names: Vec<(String, usize)>,
    now: usize,
}

impl State {
    /// Requests carry only the model's name. A name that nobody chose here,
    /// as a host can set for a worker, goes to a provider that makes it.
    fn serving(&self, model: &str) -> &Arc<Route> {
        let chosen = self.names.iter().rev().find(|(name, _)| name == model);
        let now = &self.routes[self.now];
        if let Some((_, at)) = chosen {
            return &self.routes[*at];
        }
        let makes = |route: &Arc<Route>| made_by(route.provider(), model);
        if makes(now) {
            return now;
        }
        self.routes
            .iter()
            .rev()
            .find(|r| r.provider().is_some() && makes(r))
            .unwrap_or(now)
    }
}

/// Whether nothing speaks against this provider for a model of that name.
fn made_by(provider: Option<Provider>, model: &str) -> bool {
    let Some(provider) = provider else {
        return true;
    };
    windows::makers(model).is_none_or(|makers| makers.contains(&provider))
}

/// The state before a change, to go back to if it is not recorded.
pub(crate) struct Before(Vec<(String, usize)>, usize);

pub(crate) struct Switch {
    /// The settings of the environment, whatever answers now.
    env: Calls,
    /// The person chose the gateway, so the session keeps to it.
    pinned: bool,
    affinity: String,
    windows: Windows,
    wrap: Box<Wrap>,
    state: RwLock<State>,
}

impl Switch {
    pub(super) fn new(
        (env, calls): (Calls, Calls),
        tiers: Arc<tiers::Tiers>,
        model: &str,
        affinity: &str,
        windows: Windows,
        wrap: Box<Wrap>,
    ) -> Self {
        let first = Self::route(calls, tiers, model, &windows, &wrap);
        Self {
            env,
            pinned: pinned(),
            affinity: affinity.into(),
            windows,
            wrap,
            state: RwLock::new(State {
                routes: vec![Arc::new(first)],
                names: vec![(model.into(), 0)],
                now: 0,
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
        let state = self.state();
        state.routes[state.now].clone()
    }

    /// The connection that serves a model of this session.
    pub fn serving(&self, model: &str) -> Arc<Route> {
        self.state().serving(model).clone()
    }

    pub fn pinned(&self) -> bool {
        self.pinned
    }

    /// The gateway of the environment, unless that is a subscription.
    pub fn address(&self) -> Option<&Calls> {
        (self.env.chat_provider().is_none()).then_some(&self.env)
    }

    /// The settings for a conversation on this subscription.
    pub fn through(&self, subscription: Subscription) -> Calls {
        through(&self.env, subscription)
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
        let known = |name: &str| name == GATEWAY || Provider::parse(name).is_some();
        let (provider, model) = match model.split_once(':') {
            Some((name, rest)) if provider.is_none() && known(name) && !rest.is_empty() => {
                (Some(name.to_owned()), rest.to_owned())
            }
            _ => (provider.map(str::to_owned), model),
        };
        let provider = match provider {
            Some(name) if name == here.name() => return Ok((here, model)),
            Some(name) => name,
            // An address can serve a model of any name.
            None if self.pinned || here.provider().is_none() => return Ok((here, model)),
            None if made_by(here.provider(), &model) || listed(&here, &model) => {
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
        if self.pinned {
            return Err(format!(
                "PSYCHE_GATEWAY keeps this session on {}. Unset it to choose a model of another provider",
                crate::protocol::provider_title(here.name())
            ));
        }
        let calls = if provider == GATEWAY {
            let address = self.address().filter(|_| config::gateway().is_ok());
            address
                .ok_or("no model gateway is configured. Set ICARUS_BASE_URL and ICARUS_API_KEY")?
                .clone()
        } else {
            let provider = Provider::parse(&provider).ok_or("unknown provider")?;
            let settings = subscription::settings(provider, subscription::variable)?;
            self.through(settings)
        };
        Ok((self.open(calls, &model, now)?, model))
    }

    /// Answer the next requests for this model on this route.
    pub fn enter(&self, route: &Arc<Route>, model: &str) -> Before {
        let mut state = self.change();
        let before = Before(state.names.clone(), state.now);
        let at = state.routes.iter().position(|one| Arc::ptr_eq(one, route));
        state.now = at.unwrap_or(state.now);
        let now = state.now;
        state.names.retain(|(name, _)| name != model);
        state.names.push((model.into(), now));
        before
    }

    pub fn back(&self, before: Before) {
        let mut state = self.change();
        (state.names, state.now) = (before.0, before.1);
    }

    /// Find the connections of earlier models again, for workers that began
    /// on one. One that is gone fails only if it is asked for.
    pub fn recall(&self, recorded: &[(String, Option<Provider>)], opening: &Opening) {
        for (model, provider) in recorded {
            if self.pinned || *model == opening.model {
                continue;
            }
            let Some(provider) = *provider else { continue };
            let settings = subscription::settings(provider, subscription::variable);
            let route = settings.and_then(|s| self.open(self.through(s), model, opening));
            let Ok(route) = route else { continue };
            let mut state = self.change();
            let at = state.routes.iter().position(|one| Arc::ptr_eq(one, &route));
            state.names.retain(|(name, _)| name != model);
            // The model in use stays the latest.
            state
                .names
                .insert(0, (model.clone(), at.unwrap_or_default()));
        }
    }

    pub fn worker_model(self: &Arc<Self>) -> Arc<psys_runtime::ChildModel> {
        let switch = self.clone();
        Arc::new(move |parent, worker| {
            let tiers = switch.serving(&parent.model).tiers.clone();
            tiers.worker_model()(parent, worker)
        })
    }
}

impl Routes for Switch {
    fn model(&self, name: &str) -> Arc<dyn psys_outlets::model::Model> {
        self.state().serving(name).model.clone()
    }

    fn summary(&self, name: &str) -> SummaryModel {
        self.state().serving(name).summary.clone()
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

fn through(env: &Calls, subscription: Subscription) -> Calls {
    if env.chat_provider() == Some(subscription.provider) {
        env.clone()
    } else {
        env.through(subscription)
    }
}

/// The settings for a session that opens. A new one goes to the provider that
/// makes its model. An earlier one goes back to where it was.
pub(super) fn opening(env: &Calls, model: &str, recorded: Option<&str>) -> Result<Calls, Failure> {
    let first = env.chat_provider();
    if pinned() || recorded == Some(GATEWAY) && first.is_none() {
        return Ok(env.clone());
    }
    let wrong = |why: String| Failure(Exit::Config, why);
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
        return Ok(through(env, settings));
    }
    if made_by(first, model) {
        return Ok(env.clone());
    }
    let makers = windows::makers(model).unwrap_or_default();
    let mut found = subscription::discovered(&subscription::variable).into_iter();
    let found = found.find(|s| makers.contains(&s.provider) && subscription::installed(s));
    Ok(found.map_or_else(|| env.clone(), |settings| through(env, settings)))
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

    /// Every model of a journal in order, with the route it was chosen on.
    pub fn recorded(lines: &[Json]) -> Vec<(String, Option<String>)> {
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
        lines.iter().filter(marked).filter_map(read).collect()
    }
}
