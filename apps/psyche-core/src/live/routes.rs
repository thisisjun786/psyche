// SPDX-License-Identifier: AGPL-3.0-only
//! Where a child can run. The connections that `PSYCHE_CALL_KINDS` names and
//! every subscription signed in on this computer take part. This reads settings
//! and local files only. It signs nobody in and asks no provider.
use super::tiers::Connections;
use crate::{
    calls::{self, Endpoint, Plan},
    subscription, windows,
};
use psys_model::{Gateway, Provider};
use psys_outlets::thinking::EFFORTS;
use psys_runtime::{WorkerModel, WorkerSpec};
use psys_types::{ChildRoute, Format, Opening};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    sync::{Mutex, PoisonError},
};

const DELEGATE: &str = "delegate";
const NOT_CONFIGURED: &str = "model not configured";
const NO_CONNECTION: &str = "connection not configured";
const BAD_EFFORT: &str = "unsupported effort";
const UNOPENED: &str = "connection cannot be opened";
/// Models named for one connection. The rest still work by name.
const SHOWN: usize = 8;

/// One connection and the models known on it.
struct Lane {
    name: String,
    endpoint: Option<Endpoint>,
    models: BTreeSet<String>,
    /// Why nobody can use it now.
    closed: Option<&'static str>,
}

impl Lane {
    fn provider(&self) -> Option<Provider> {
        match &self.endpoint {
            Some(Endpoint::Subscription(subscription)) => Some(subscription.provider),
            _ => None,
        }
    }

    /// Whether it has this model. The list for a new session leaves out older
    /// ones and the short names of an official client.
    fn has(&self, model: &str) -> bool {
        let mut known = self.provider().into_iter().flat_map(windows::names);
        self.models.contains(model) || known.any(|name| name == model)
    }

    /// Why this model cannot answer there now, also after an earlier request
    /// met a limit.
    fn obstacle(&self, model: &str) -> Option<&'static str> {
        self.closed.or_else(|| match &self.endpoint {
            Some(Endpoint::Subscription(s)) => subscription::obstacle(s, model),
            _ => None,
        })
    }
}

/// Journals record this name, so it must never lead to another provider later.
/// A key's own name can serve several addresses. A short code of the address
/// tells them apart, also after a change of settings, and does not reveal it.
fn label(endpoint: Option<&Endpoint>) -> String {
    match endpoint {
        None => "gateway".into(),
        Some(Endpoint::Subscription(subscription)) => subscription.provider.name().into(),
        Some(Endpoint::Http(connection)) => {
            let account = &connection.account;
            let name = account.strip_prefix(calls::KEY_PREFIX).unwrap_or(account);
            let place = format!("{} {}", connection.protocol.name(), connection.url);
            let code = &Sha256::digest(place.as_bytes())[..3];
            let code: String = code.iter().map(|byte| format!("{byte:02x}")).collect();
            format!("{}-{code}", name.to_lowercase())
        }
    }
}

type Lookup = dyn Fn(&str) -> Result<Option<String>, String> + Send + Sync;

/// The conversation's own connection first, then the configured ones, then
/// every subscription, usable or not.
fn lanes(plan: &Plan, lookup: &Lookup) -> Vec<Lane> {
    let mut lanes: Vec<Lane> = Vec::new();
    let mut find = |endpoint: &Option<Endpoint>| {
        let known = lanes.iter().position(|lane| lane.endpoint == *endpoint);
        known.unwrap_or_else(|| {
            // Two keys with the same label can serve one address.
            let label = label(endpoint.as_ref());
            let taken = |name: &str| lanes.iter().any(|lane| lane.name == name);
            let name = std::iter::once(label.clone())
                .chain((2..).map(|n| format!("{label}-{n}")))
                .find(|name| !taken(name));
            lanes.push(Lane {
                name: name.expect("an endless list of names"),
                endpoint: endpoint.clone(),
                models: BTreeSet::new(),
                closed: None,
            });
            lanes.len() - 1
        })
    };
    let mut models = vec![(find(&plan.chat), None)];
    for route in plan.routes() {
        let model = Some(route.profile.model.clone()).filter(|model| !model.is_empty());
        models.push((find(&route.endpoint), model));
    }
    let mut closed = Vec::new();
    for provider in Provider::ALL {
        let Ok(settings) = subscription::settings(provider, lookup) else {
            continue;
        };
        let why = subscription::unusable(&settings, lookup);
        let at = find(&Some(Endpoint::Subscription(settings)));
        closed.push((at, why));
        for model in subscription::models(provider) {
            models.push((at, Some((*model).to_owned())));
        }
    }
    for (at, model) in models {
        lanes[at].models.extend(model);
    }
    for (at, why) in closed {
        lanes[at].closed = why;
    }
    lanes
}

/// What the model reads about its choices. The same setup always gives the
/// same text, and a saved session keeps the one it opened with.
fn catalog(lanes: &[Lane], own: &str) -> String {
    let list = |models: &BTreeSet<String>| {
        let shown: Vec<_> = models.iter().take(SHOWN).map(String::as_str).collect();
        shown.join(", ")
    };
    let [chat, others @ ..] = lanes else {
        return String::new();
    };
    let mut near = chat.models.clone();
    near.insert(own.into());
    let mut open: Vec<&Lane> = Vec::new();
    for lane in others.iter().filter(|lane| lane.closed.is_none()) {
        // A second way to the same subscription is no further choice.
        let again = |known: &&Lane| {
            let models = |lane: &Lane| lane.provider().map(subscription::models);
            models(lane).is_some() && models(lane) == models(known)
        };
        if !lane.models.is_empty() && !std::iter::once(&chat).chain(&open).any(again) {
            open.push(lane);
        }
    }
    open.sort_by(|a, b| a.name.cmp(&b.name));
    let mut text = format!("\nModels here: {}.", list(&near));
    if !open.is_empty() {
        text.push_str(" On other connections, as model or connection/model:");
        for lane in open {
            text.push_str(&format!("\n{}: {}", lane.name, list(&lane.models)));
        }
    }
    text
}

/// Tell a new session which models its children can have.
pub(super) fn describe(plan: &Plan, opening: &mut Opening) {
    let own = &opening.model;
    if let Some(tool) = opening.tools.iter_mut().find(|t| t.name == DELEGATE) {
        tool.about
            .push_str(&catalog(&lanes(plan, &subscription::variable), own));
    }
}

/// Resolves hints for the children of one session.
pub(super) struct Routes {
    lookup: Box<Lookup>,
    affinity: String,
    /// Subscriptions that a child already used, with their running clients.
    opened: Mutex<Vec<(Endpoint, Gateway)>>,
}

impl Routes {
    pub fn new(affinity: &str) -> Self {
        Self {
            lookup: Box::new(subscription::variable),
            affinity: affinity.into(),
            opened: Mutex::default(),
        }
    }

    /// The host decides here what a hint may reach. A bare name prefers the
    /// conversation's own connection.
    pub fn choose(
        &self,
        plan: &Plan,
        parent: &Opening,
        spec: &WorkerSpec,
    ) -> Result<WorkerModel, &'static str> {
        let lanes = lanes(plan, &*self.lookup);
        let asked = spec.model.as_deref().map_or(&*parent.model, str::trim);
        let named = lanes
            .iter()
            .enumerate()
            .filter(|(at, lane)| (*at == 0 && asked == parent.model) || lane.has(asked))
            .map(|(at, lane)| (at, lane, asked));
        // A model name can hold a slash of its own, so the whole name goes first.
        let split = asked.split_once('/');
        let qualified = lanes.iter().enumerate().filter_map(|(at, lane)| {
            let (name, model) = split?;
            let known = lane.has(model) || (at == 0 && model == parent.model);
            (lane.name == name && known).then_some((at, lane, model))
        });
        let mut refused = None;
        for (at, lane, model) in named.chain(qualified) {
            // The conversation itself finds out about its own connection.
            if at > 0
                && let Some(why) = lane.obstacle(model)
            {
                refused.get_or_insert(why);
                continue;
            }
            let takes =
                |effort: &str, thinking| plan.takes(&lane.endpoint, model, effort, thinking);
            let (effort, thinking) = match spec.effort.as_deref().map(str::trim) {
                Some(effort) if EFFORTS.contains(&effort) && takes(effort, None) => (effort, None),
                Some(_) => return Err(BAD_EFFORT),
                // Another provider need not know the parent's own setting.
                None => {
                    let thinking = parent.thinking.as_ref().filter(|_| at == 0);
                    if takes(&parent.effort, thinking) {
                        (&*parent.effort, thinking)
                    } else {
                        ("", None)
                    }
                }
            };
            return Ok(WorkerModel {
                format: plan.format_of(&lane.endpoint),
                model: model.into(),
                effort: effort.into(),
                thinking: thinking.cloned(),
                connection: (at > 0).then(|| lane.name.clone()),
            });
        }
        // A sign-in without this model says nothing about the others.
        Err(refused.unwrap_or(NOT_CONFIGURED))
    }

    /// The connection that a recorded route names, and never another one.
    pub fn connect(
        &self,
        plan: &Plan,
        connections: &Connections,
        route: &ChildRoute,
    ) -> Result<(Option<Endpoint>, Gateway), &'static str> {
        let speaks = |lane: &Lane, format: Format| plan.format_of(&lane.endpoint) == format;
        let lane = lanes(plan, &*self.lookup)
            .into_iter()
            .find(|lane| Some(&lane.name) == route.connection.as_ref())
            .filter(|lane| speaks(lane, route.format))
            .ok_or(NO_CONNECTION)?;
        if let Some(why) = lane.obstacle(&route.model) {
            return Err(why);
        }
        if let Some(gateway) = connections.find(&lane.endpoint) {
            return Ok((lane.endpoint, gateway.clone()));
        }
        let endpoint = lane.endpoint.ok_or(NO_CONNECTION)?;
        let mut opened = self.opened.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, gateway)) = opened.iter().find(|(known, _)| *known == endpoint) {
            return Ok((Some(endpoint), gateway.clone()));
        }
        let gateway = endpoint.open(&self.affinity).map_err(|_| UNOPENED)?;
        opened.push((endpoint.clone(), gateway.clone()));
        Ok((Some(endpoint), gateway))
    }
}

#[cfg(test)]
#[path = "routes_tests.rs"]
mod tests;
