// SPDX-License-Identifier: AGPL-3.0-only
//! Bind one session to explicit foreground and background model routes.
use super::{routes::Routes, spare::Backed, *};
use crate::calls::{self, Endpoint, Plan, Route};
use crate::windows::Windows;
use psys_contract::core::{MemberModel, Space};
use psys_model::{judgment::ModelJudge, meter::Meter};
use psys_outlets::{budget::Task, store::Files, usage::MeasuredModel};
use psys_runtime::{
    SummaryModel, WorkerModel,
    drive::receipts::{FileReceipts, Recorded, Source},
    host::{
        line::{Line, Rank},
        private::PrivateHost,
    },
};
use psys_types::{CallProfile, ChildRoute, Owner};
use std::{collections::BTreeMap, ffi::OsString, sync::atomic::AtomicBool};

/// Kinds served by the memory engines' shared host.
pub(super) const MEMORY: [CallKind; 4] = [
    CallKind::Extract,
    CallKind::Organize,
    CallKind::Dreamer,
    CallKind::Reaction,
];

pub(crate) struct Tiers {
    pub meter: Arc<Meter>,
    /// Where the work of every space waits for its turn.
    pub line: Line,
    /// What every send of this session used, for good.
    pub receipts: Arc<FileReceipts>,
    plan: Plan,
    connections: Connections,
    routes: Arc<Routes>,
    /// Whether the owner heard that a service is away.
    told: Arc<AtomicBool>,
}

/// The models that single members of the spaces speak with.
#[derive(Default)]
pub(crate) struct Members {
    /// By the ID of the space, then by that of the member.
    profiles: BTreeMap<String, BTreeMap<String, CallProfile>>,
    /// The name in those profiles, the one it has on its connection, and that connection.
    sources: Vec<(String, String, Arc<dyn MeasuredModel>)>,
}

impl Members {
    pub fn of(&self, space: &str) -> BTreeMap<String, CallProfile> {
        self.profiles.get(space).cloned().unwrap_or_default()
    }
}

/// One gateway for each distinct connection. Calls to it share its sockets.
pub(super) struct Connections {
    /// `ICARUS_BASE_URL`, unless every call has its own endpoint.
    shared: Option<Gateway>,
    endpoints: Vec<(Endpoint, Gateway)>,
}

impl Connections {
    #[cfg(test)]
    pub fn none() -> Self {
        Self {
            shared: None,
            endpoints: Vec::new(),
        }
    }

    fn open(plan: &Plan, affinity: &str) -> Result<Self, Failure> {
        // The connection explains which setting to change, without its value.
        let invalid = |error| {
            let why = match error {
                psys_types::ModelError::Fatal(why) => format!(": {why}"),
                _ => String::new(),
            };
            Failure::new(Exit::Config, format!("invalid gateway configuration{why}"))
        };
        let routes = || {
            CallKind::ALL
                .into_iter()
                .filter(|call| *call != CallKind::Chat)
                .map(|call| plan.route(call))
                .chain([&plan.background])
                .flat_map(|route| {
                    let spare = route.spare.as_ref().map(|spare| &spare.endpoint);
                    std::iter::once(&route.endpoint).chain(spare)
                })
                .chain([&plan.chat])
        };
        let shared = if routes().any(Option::is_none) {
            let clock = Arc::new(Wall);
            let gateway = Gateway::from_env(plan.format, affinity.into(), clock, |_| {});
            Some(gateway.map_err(invalid)?.named(crate::protocol::GATEWAY))
        } else {
            None
        };
        let mut endpoints: Vec<(Endpoint, Gateway)> = Vec::new();
        for endpoint in routes().flatten() {
            if endpoints.iter().all(|(known, _)| known != endpoint) {
                let gateway = endpoint.open(affinity).map_err(invalid)?;
                endpoints.push((endpoint.clone(), gateway));
            }
        }
        Ok(Self { shared, endpoints })
    }

    fn get(&self, endpoint: &Option<Endpoint>) -> &Gateway {
        self.find(endpoint)
            .expect("every planned connection is open")
    }

    pub fn find(&self, endpoint: &Option<Endpoint>) -> Option<&Gateway> {
        match endpoint {
            None => self.shared.as_ref(),
            Some(endpoint) => self
                .endpoints
                .iter()
                .find_map(|(known, gateway)| (known == endpoint).then_some(gateway)),
        }
    }
}

/// How often a background task may fail in a row before it rests.
const RETRIES: &str = "PSYCHE_BACKGROUND_RETRIES";

fn meter(retries: Option<OsString>) -> Result<Meter, Failure> {
    let Some(retries) = retries else {
        return Ok(Meter::default());
    };
    let count = retries.to_str().and_then(|n| n.parse().ok());
    count.map(Meter::new).ok_or_else(|| {
        let why = format!("{RETRIES} must be a nonnegative integer");
        Failure::new(Exit::Config, why)
    })
}

impl Tiers {
    pub fn open(dir: &Path, plan: Plan, affinity: &str) -> Result<Self, Failure> {
        Ok(Self {
            connections: Connections::open(&plan, affinity)?,
            meter: Arc::new(meter(std::env::var_os(RETRIES))?),
            line: Line::default(),
            plan,
            routes: Arc::new(Routes::new(affinity)),
            receipts: Arc::new(FileReceipts::at(dir)),
            told: Arc::default(),
        })
    }

    /// The same session on another connection. It keeps the count and the receipts.
    pub fn beside(&self, plan: Plan, affinity: &str) -> Result<Self, Failure> {
        Ok(Self {
            meter: self.meter.clone(),
            line: self.line.clone(),
            connections: Connections::open(&plan, affinity)?,
            plan,
            routes: self.routes.clone(),
            receipts: self.receipts.clone(),
            told: self.told.clone(),
        })
    }

    /// A worker may use any connection that the host configured or that is
    /// signed in on this computer. Anything else falls back to the parent's
    /// with a reason.
    pub fn worker_model(self: &Arc<Self>) -> Arc<psys_runtime::ChildModel> {
        let tiers = self.clone();
        Arc::new(move |parent, worker| tiers.routes.choose(&tiers.plan, parent, worker))
    }

    /// The recorded connection of a worker, counted for this session,
    /// with the context size of its model there.
    pub fn worker_connection(
        &self,
        route: &ChildRoute,
        windows: &Windows,
    ) -> Result<(Arc<Gateway>, Option<u64>), &'static str> {
        let (endpoint, gateway) = self.routes.connect(&self.plan, &self.connections, route)?;
        let window = windows.through(endpoint.as_ref()).of(&route.model);
        let gateway = gateway.metered(self.meter.clone(), Task::Foreground, &route.model);
        Ok((Arc::new(gateway), window))
    }

    pub fn foreground(&self, model: &str) -> Arc<Gateway> {
        let gateway = self.connections.get(&self.plan.chat);
        Arc::new(gateway.metered(self.meter.clone(), Task::Foreground, model))
    }

    fn metered(&self, task: Task, route: &Route) -> Arc<dyn MeasuredModel> {
        let open = |route: &Route| -> Arc<dyn MeasuredModel> {
            let gateway = self.connections.get(&route.endpoint);
            Arc::new(gateway.metered(self.meter.clone(), task, &route.profile.model))
        };
        match (&route.spare, &route.endpoint) {
            (Some(spare), Some(Endpoint::Service(service))) => Arc::new(Backed {
                first: open(route),
                spare: open(spare),
                service: service.clone(),
                model: route.profile.model.clone(),
                profile: spare.profile.clone(),
                told: self.told.clone(),
            }),
            _ => open(route),
        }
    }

    pub fn profile(&self, call: CallKind) -> CallProfile {
        self.plan.route(call).profile.clone()
    }

    /// The original Moirai draw thinks at low effort unless told otherwise.
    pub fn drawing(&self) -> CallProfile {
        self.plan.route(CallKind::Extract).profile_or("low")
    }

    pub fn summary(&self, windows: &Windows) -> SummaryModel {
        let route = self.plan.route(CallKind::Summary);
        SummaryModel {
            profile: route.profile.clone(),
            window: windows
                .through(route.endpoint.as_ref())
                .of(&route.profile.model),
            model: self.metered(Task::Summary, route),
            separate: (route.endpoint != self.plan.chat).then(|| {
                route
                    .endpoint
                    .as_ref()
                    .map_or(self.plan.format, |endpoint| endpoint.protocol().format())
            }),
        }
    }

    /// Checks the host makes outside the named kinds.
    pub fn periodic(&self) -> Arc<dyn MeasuredModel> {
        self.metered(Task::Periodic, &self.plan.background)
    }

    /// Rare questions of the app itself. The session's model answers them
    /// unless the background has one of its own. The same goes for the output
    /// limit, which has to hold any thinking before the short answer. They have
    /// the slot of judgments, so neither running memory work nor failures of an
    /// earlier outage keep them from being asked. Only Pieria asks them, so
    /// their receipts stand under its name.
    pub fn judge(&self, owner: &Owner, model: &str, max_output: u32) -> Arc<ModelJudge> {
        let mut route = self.plan.background.clone();
        if route.profile.model.is_empty() {
            route.profile.model = model.into();
        }
        let gateway = self.metered(Task::Judgment, &route);
        let (owner, receipts) = (owner.clone(), self.receipts.clone());
        let open = move || {
            let source = Source {
                owner: owner.clone(),
                engine: "pieria".into(),
                step: books::step("judgment"),
            };
            let missing = |lost| {
                crate::report()(&format!("missing {lost} usage receipts for a judgment"));
            };
            let model = Recorded::new(
                gateway.as_ref(),
                source,
                receipts.clone(),
                Arc::new(missing),
            );
            Arc::new(model) as _
        };
        let via = route
            .endpoint
            .as_ref()
            .map_or(crate::protocol::GATEWAY, Endpoint::name);
        Arc::new(ModelJudge::opening(open, route.profile, max_output).named(via))
    }

    /// Short texts asked for outside any engine step. Each send leaves its
    /// receipt under the name of Pieria, which alone asks for them.
    pub fn beside_steps(&self, owner: &Owner) -> Arc<PrivateHost> {
        let source = Source {
            owner: owner.clone(),
            engine: "pieria".into(),
            step: books::step("notice"),
        };
        let missing = |lost| {
            crate::report()(&format!("missing {lost} usage receipts for spoken news"));
        };
        let gateway = self.metered(Task::Memory, self.plan.route(CallKind::Reaction));
        let receipts = self.receipts.clone();
        let model = Recorded::new(gateway.as_ref(), source, receipts, Arc::new(missing));
        Arc::new(PrivateHost::new(Arc::new(model), calls::MEMORY))
    }

    /// Who words the title of a conversation, the preferred one first. That is the
    /// background model, if somebody named one. Otherwise a plain gateway is asked
    /// for a tier that fits such a small job, and then for its usual model. No slot
    /// of background work is taken, so nothing there waits for a title.
    pub fn titles(&self, owner: &Owner, usual: impl Fn(&str) -> bool) -> Vec<titles::Writer> {
        let route = &self.plan.background;
        let plain = matches!(route.endpoint, None | Some(Endpoint::Http(_)));
        let mut routes = vec![route.clone()];
        if plain && usual(&route.profile.model) {
            let mut small = route.clone();
            small.profile.model = psys_model::coralbricks::VALUE.into();
            routes.insert(0, small);
        }
        let writer = |route: Route| {
            let source = Source {
                owner: owner.clone(),
                engine: "title".into(),
                step: books::step("title"),
            };
            let missing = |lost| {
                crate::report()(&format!("missing {lost} usage receipts for a title"));
            };
            let gateway = self.metered(Task::Foreground, &route);
            let receipts = self.receipts.clone();
            let model = Recorded::new(gateway.as_ref(), source, receipts, Arc::new(missing));
            let host = PrivateHost::new(Arc::new(model), calls::MEMORY);
            (Arc::new(host), route.profile)
        };
        routes.into_iter().map(writer).collect()
    }

    pub fn memory(&self) -> Arc<PrivateHost> {
        Arc::new(self.host(Task::Memory, calls::MEMORY, &MEMORY))
    }

    /// For a step that the person runs by hand, which waits for nobody.
    pub fn world(&self) -> Arc<PrivateHost> {
        Arc::new(self.worlds())
    }

    /// For one space that lives beside a conversation. It waits in the line with all others.
    /// `files` are what its questions show.
    pub fn space(
        &self,
        rank: Rank,
        id: &str,
        files: Arc<dyn Files>,
        members: &Members,
    ) -> Arc<PrivateHost> {
        let sources = members.sources.iter();
        let host = sources.fold(self.worlds(), |host, (name, known, source)| {
            host.with_model(name, known, source.clone())
        });
        let host = host.with_files(files);
        Arc::new(host.in_line(self.line.clone(), rank, id))
    }

    /// Finds the connection of every model that a member has of its own. One that nobody can
    /// use here is reported, and the member speaks with the model of the space.
    pub fn members(&self, spaces: &[Space]) -> Members {
        let mut all = Members::default();
        for space in spaces {
            let usual = self.profile(CallKind::World);
            for (id, one) in &space.models {
                let found = self.member(one, &usual.effort);
                let (route, source) = match found {
                    Ok(found) => found,
                    Err(why) => {
                        let (space, model) = (&space.id, &one.model);
                        crate::report()(&format!(
                            "{id} cannot speak with {model} in the space {space} ({why}), \
                             so the model of the space answers"
                        ));
                        continue;
                    }
                };
                let profile = CallProfile {
                    model: one.model.clone(),
                    effort: route.effort,
                    thinking: route.thinking,
                    ..usual.clone()
                };
                let here = all.profiles.entry(space.id.clone()).or_default();
                here.insert(id.clone(), profile);
                if all.sources.iter().all(|(name, ..)| *name != one.model) {
                    all.sources.push((one.model.clone(), route.model, source));
                }
            }
        }
        all
    }

    fn member(
        &self,
        one: &MemberModel,
        usual: &str,
    ) -> Result<(WorkerModel, Arc<dyn MeasuredModel>), &'static str> {
        let found = self.routes.member(&self.plan, one, usual)?;
        let gateway = match &found.connection {
            None => self.connections.get(&self.plan.chat).clone(),
            Some(name) => {
                let route = ChildRoute {
                    format: found.format,
                    model: found.model.clone(),
                    effort: found.effort.clone(),
                    thinking: found.thinking.clone(),
                    connection: Some(name.clone()),
                    fallback: None,
                };
                let connected = self.routes.connect(&self.plan, &self.connections, &route);
                connected?.1
            }
        };
        let gateway = gateway.metered(self.meter.clone(), Task::World, &found.model);
        Ok((found, Arc::new(gateway)))
    }

    fn worlds(&self) -> PrivateHost {
        let kinds = [CallKind::World, CallKind::WorldMeeting];
        self.host(Task::World, calls::WORLD, &kinds)
    }

    /// Work deserves the model of the conversation, on its connection. The calls are counted
    /// as background work.
    pub fn advisory(&self, model: &str) -> Arc<PrivateHost> {
        let gateway = self.connections.get(&self.plan.chat);
        let model = gateway.metered(self.meter.clone(), Task::World, model);
        let host = PrivateHost::recording(Arc::new(model), calls::WORLD, self.receipts.clone());
        Arc::new(host)
    }

    fn host(&self, task: Task, max_output: u32, kinds: &[CallKind]) -> PrivateHost {
        let host = PrivateHost::recording(
            self.metered(task, &self.plan.background),
            max_output,
            self.receipts.clone(),
        );
        kinds.iter().fold(host, |host, &call| {
            host.with_route(call, self.metered(task, self.plan.route(call)))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_outlets::budget::{Charge, Completion, Deferred};

    #[test]
    fn only_the_number_of_failures_in_a_row_can_be_set() {
        let meter = Arc::new(meter(Some("0".into())).ok().unwrap());
        let send = |end| {
            let permit = meter.begin(Task::Memory)?;
            permit.finish(Charge::default(), end);
            Ok::<_, Deferred>(())
        };
        send(Completion::Completed).unwrap();
        send(Completion::Failed).unwrap();
        assert_eq!(send(Completion::Completed), Err(Deferred::Retries));
        assert!(super::meter(Some("many".into())).is_err());
    }
}
