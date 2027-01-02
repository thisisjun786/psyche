// SPDX-License-Identifier: AGPL-3.0-only
//! Where a child can run. The connections that `PSYCHE_CALL_KINDS` names and
//! every subscription signed in on this computer take part. This reads settings
//! and local files only. It signs nobody in and asks no provider.
use super::tiers::Connections;
use crate::{
    calls::{self, Endpoint, Plan},
    completion::advice::Tier,
    subscription, windows,
};
use psys_contract::core::MemberModel;
use psys_model::{Gateway, Provider, coralbricks, stencil};
use psys_outlets::capability::public_name;
use psys_runtime::{WorkerModel, WorkerSpec};
use psys_types::{CallProfile, ChildRoute, Format, Opening};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    sync::{Mutex, PoisonError},
};

const DELEGATE: &str = "delegate";
const NO_CONNECTION: &str = "connection not configured";
const BAD_EFFORT: &str = "invalid effort";
const UNOPENED: &str = "connection cannot be opened";
const RESTING: &str = "service not available now";
/// Models named for one connection. The rest still work by name.
const SHOWN: usize = 8;

/// Where the work of one role goes when the call names no model.
struct Placement {
    role: &'static str,
    /// What the role is for, as the model reads it.
    work: &'static str,
    /// The first of these that can answer takes the work.
    models: &'static [&'static str],
    effort: &'static str,
    /// Its weight when a judge suggests a role for a step. None leaves it out,
    /// because the name of a step does not show that it needs this role.
    tier: Option<Tier>,
}

const FAST: &str = stencil::CHAT_MODELS[0];

/// The kind of work and its weight choose the model. A role whose models are
/// on no connection here stays with the parent's, like every other role name.
const PLACEMENTS: [Placement; 7] = [
    Placement {
        role: "light",
        work: "simple sorting, lookups and small edits",
        models: &["gpt-6-luna"],
        effort: "medium",
        tier: Some(Tier::Lightweight),
    },
    Placement {
        role: "operator",
        work: "exact file sync, settings and shell work",
        models: &["gpt-6.2-sol"],
        effort: "medium",
        tier: Some(Tier::Lightweight),
    },
    Placement {
        role: "scout",
        work: "quick searches, many at once",
        models: &[FAST, coralbricks::VALUE],
        effort: "high",
        tier: Some(Tier::Lightweight),
    },
    Placement {
        role: "batch",
        work: "bulk work that can wait",
        models: &[coralbricks::VALUE, FAST],
        effort: "high",
        tier: Some(Tier::Lightweight),
    },
    Placement {
        role: "builder",
        work: "implementation, design and mixed or unclear work",
        models: &["claude-opus-5-6"],
        effort: "high",
        tier: Some(Tier::Complex),
    },
    Placement {
        role: "reviewer",
        work: "blind review, security, concurrency and CI",
        models: &["gpt-6.3-astra"],
        effort: "medium",
        tier: Some(Tier::Complex),
    },
    Placement {
        role: "reverser",
        work: "reverse engineering, and work that another model refused without need",
        models: &[
            "deepseek-v4.1-flash-abliterated",
            "deepseek-v4.1-flash-abliterated-value",
        ],
        effort: "high",
        tier: None,
    },
];

/// The roles that can be suggested, with what each is for.
pub(super) fn weights() -> impl Iterator<Item = (&'static str, &'static str, Tier)> {
    let weighed = |known: &Placement| Some((known.role, known.work, known.tier?));
    PLACEMENTS.iter().filter_map(weighed)
}

fn placement(role: Option<&str>) -> Option<&'static Placement> {
    let role = role?.trim();
    PLACEMENTS
        .iter()
        .find(|known| known.role.eq_ignore_ascii_case(role))
}

/// Whether a role may choose a connection. Somebody who chose the address or
/// the provider wants every child there, unless a call names another model.
fn placing(lookup: &Lookup) -> bool {
    let set = |name: &str| lookup(name).ok().flatten();
    set("ICARUS_BASE_URL").is_none() && !subscription::pinned(set)
}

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

    /// Its own name for this model, if it has it. The list for a new session
    /// leaves out older ones and the short names of an official client.
    fn named<'a>(&self, model: &'a str) -> Option<&'a str> {
        if let Some(Endpoint::Service(service)) = &self.endpoint
            && let Some(full) = service.serves(model)
        {
            return Some(full);
        }
        let mut known = self.provider().into_iter().flat_map(windows::names);
        (self.models.contains(model) || known.any(|name| name == model)).then_some(model)
    }

    /// Why this model cannot answer there now, also after an earlier request
    /// met a limit.
    fn obstacle(&self, model: &str) -> Option<&'static str> {
        self.closed.or_else(|| match &self.endpoint {
            Some(Endpoint::Subscription(s)) => subscription::obstacle(s, model),
            Some(Endpoint::Service(service)) => service.resting().then_some(RESTING),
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
        Some(Endpoint::Service(service)) => service.name().into(),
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
/// every subscription, usable or not, and the optional services with a key.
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
    for service in &plan.services {
        let at = find(&Some(Endpoint::Service(service.clone())));
        for model in service.models() {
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
fn catalog(lanes: &[Lane], own: &str, placing: bool) -> String {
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
    let here = |model: &&&str| {
        let mut open = lanes.iter().filter(|lane| lane.closed.is_none());
        open.any(|lane| lane.named(model).is_some())
    };
    let placed: Vec<_> = PLACEMENTS
        .iter()
        .filter(|_| placing)
        .filter_map(|known| Some((known, known.models.iter().find(here)?)))
        .collect();
    if !placed.is_empty() {
        text.push_str("\nWithout a model, these roles choose one:");
        for (known, model) in placed {
            text.push_str(&format!("\n{} ({}): {model}", known.role, known.work));
        }
    }
    text
}

/// Tell a new session which models its children can have.
pub(super) fn describe(plan: &Plan, opening: &mut Opening) {
    let own = &opening.model;
    let lookup = &subscription::variable;
    if let Some(tool) = opening.tools.iter_mut().find(|t| t.name == DELEGATE) {
        tool.about
            .push_str(&catalog(&lanes(plan, lookup), own, placing(lookup)));
    }
}

/// The level that a call names, as requests record it. The provider says
/// whether its model takes it.
fn level(named: &str) -> Result<&str, &'static str> {
    match named.trim() {
        "default" => Ok(""),
        "off" => Ok("none"),
        level if public_name(level) => Ok(level),
        _ => Err(BAD_EFFORT),
    }
}

/// The connection of one model and its settings there. `usual` is the effort
/// for a model that is not the parent's, if the call names none.
///
/// A model that no list here knows still goes out under the name it was given:
/// to the connection that the call names, to one of its maker, or else to the
/// conversation's own, unless that belongs to another maker.
fn reach(
    plan: &Plan,
    lanes: &[Lane],
    parent: &CallProfile,
    asked: &str,
    effort: Option<&str>,
    usual: Option<&str>,
) -> Result<WorkerModel, &'static str> {
    let own = |at: usize, model: &str| at == 0 && model == parent.model;
    let named = lanes.iter().enumerate().filter_map(|(at, lane)| {
        let model = own(at, asked)
            .then_some(asked)
            .or_else(|| lane.named(asked));
        Some((at, lane, model?))
    });
    // A model name can hold a slash of its own, so the whole name goes first.
    let split = asked.split_once('/');
    let qualified = lanes.iter().enumerate().filter_map(|(at, lane)| {
        let (_, model) = split.filter(|(name, _)| *name == lane.name)?;
        Some((at, lane, lane.named(model).unwrap_or(model)))
    });
    let makers = windows::makers(asked).unwrap_or_default();
    let maker = lanes.iter().enumerate().filter_map(|(at, lane)| {
        let made = lane.provider().is_some_and(|one| makers.contains(&one));
        made.then_some((at, lane, asked))
    });
    let mut refused = None;
    let listed: Vec<_> = named.chain(qualified).collect();
    let chat = lanes.first().map(|lane| (0, lane, asked));
    let chat = chat.filter(|(_, lane, _)| makers.is_empty() || lane.provider().is_none());
    let unlisted = maker.chain(chat);
    let unlisted = unlisted.filter(|_| listed.is_empty());
    for (at, lane, model) in listed.iter().copied().chain(unlisted) {
        // The conversation itself finds out about its own connection.
        if at > 0
            && let Some(why) = lane.obstacle(model)
        {
            refused.get_or_insert(why);
            continue;
        }
        let suits = |effort: &str, thinking| plan.suits(&lane.endpoint, model, effort, thinking);
        let (effort, thinking) = match effort {
            Some(effort) => (level(effort)?, None),
            None if own(at, model) => (&*parent.effort, parent.thinking.as_ref()),
            // Nobody chose a setting for this model, so one that is known not
            // to work there gives way to the provider's default.
            None if usual.is_some_and(|usual| suits(usual, None)) => {
                (usual.unwrap_or_default(), None)
            }
            None => {
                let thinking = parent.thinking.as_ref().filter(|_| at == 0);
                if suits(&parent.effort, thinking) {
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
    Err(refused.unwrap_or(NO_CONNECTION))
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
    /// conversation's own connection. A model that the call names comes before
    /// the one of its role. If no model of the role can answer now, the reason
    /// goes back, so that the parent's never takes its place unsaid.
    pub fn choose(
        &self,
        plan: &Plan,
        parent: &Opening,
        spec: &WorkerSpec,
    ) -> Result<WorkerModel, &'static str> {
        let lanes = lanes(plan, &*self.lookup);
        let parent = &CallProfile {
            thinking: parent.thinking.clone(),
            ..CallProfile::new(&*parent.model, &*parent.effort)
        };
        let Some(placement) = placement(spec.role.as_deref())
            .filter(|_| spec.model.is_none() && placing(&*self.lookup))
        else {
            let asked = spec.model.as_deref().map_or(&*parent.model, str::trim);
            return reach(plan, &lanes, parent, asked, spec.effort.as_deref(), None);
        };
        let mut refused = None;
        for model in placement.models {
            let here = |lane: &Lane| lane.closed.is_none() && lane.named(model).is_some();
            if *model != parent.model && !lanes.iter().any(here) {
                continue;
            }
            let (asked, usual) = (spec.effort.as_deref(), Some(placement.effort));
            match reach(plan, &lanes, parent, model, asked, usual) {
                Ok(chosen) => return Ok(chosen),
                Err(why) => _ = refused.get_or_insert(why),
            }
        }
        match refused {
            Some(why) => Err(why),
            None => reach(
                plan,
                &lanes,
                parent,
                &parent.model,
                spec.effort.as_deref(),
                None,
            ),
        }
    }

    /// Where the model of one member of a space is, and its settings there. An effort that
    /// nobody chose for this model gives way if it is known not to work with it.
    pub fn member(
        &self,
        plan: &Plan,
        one: &MemberModel,
        usual: &str,
    ) -> Result<WorkerModel, &'static str> {
        let lanes = lanes(plan, &*self.lookup);
        let (asked, effort) = (one.model.trim(), one.effort.as_deref());
        let nobody = CallProfile::new("", "");
        reach(plan, &lanes, &nobody, asked, effort, Some(usual))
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
