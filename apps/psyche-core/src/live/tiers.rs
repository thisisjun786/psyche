// SPDX-License-Identifier: AGPL-3.0-only
//! Bind one session to explicit foreground and background model routes.
use super::{routes::Routes, spare::Backed, *};
use crate::calls::{self, Endpoint, Plan, Route};
use crate::windows::Windows;
use psys_model::{
    budget::{Budget, Limits},
    judgment::ModelJudge,
};
use psys_outlets::{budget::Task, usage::MeasuredModel};
use psys_runtime::{
    SummaryModel,
    drive::receipts::{FileReceipts, Recorded, Source},
    host::private::PrivateHost,
};
use psys_types::{CallProfile, Owner};
use std::{
    ffi::OsString,
    num::NonZeroU64,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

/// Kinds served by the memory engines' shared host.
pub(super) const MEMORY: [CallKind; 4] = [
    CallKind::Extract,
    CallKind::Organize,
    CallKind::Dreamer,
    CallKind::Reaction,
];

pub(super) struct Tiers {
    pub budget: Arc<Budget>,
    plan: Plan,
    connections: Connections,
    routes: Arc<Routes>,
    receipts: Arc<FileReceipts>,
    /// Whether the owner heard that a service is away.
    told: Arc<AtomicBool>,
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

/// One day of background work for one session. Extraction and comparison of a
/// long conversation fit, and a loop that never settles still stops here.
const WINDOW_SECONDS: u64 = 24 * 60 * 60;
const WINDOW_TOKENS: u64 = 2_000_000;
const WINDOW_CALLS: u64 = 512;

fn limits(get: impl Fn(&str) -> Option<OsString>) -> Result<Limits, Failure> {
    let set = |name| amount(name, get(name));
    Ok(Limits {
        // Zero keeps one allowance for the lifetime of the session.
        window_seconds: NonZeroU64::new(
            set("PSYCHE_BACKGROUND_WINDOW_SECONDS")?.unwrap_or(WINDOW_SECONDS),
        ),
        tokens: set("PSYCHE_BACKGROUND_TOKENS")?.unwrap_or(WINDOW_TOKENS),
        cost_micros: set("PSYCHE_BACKGROUND_COST_MICROS")?,
        calls: set("PSYCHE_BACKGROUND_CALLS")?.unwrap_or(WINDOW_CALLS),
        retries: set("PSYCHE_BACKGROUND_RETRIES")?.unwrap_or(2),
    })
}

fn capped(limits: Limits, calls: u64) -> Limits {
    Limits {
        window_seconds: None,
        calls: calls.min(limits.calls),
        ..limits
    }
}

fn amount(name: &str, value: Option<OsString>) -> Result<Option<u64>, Failure> {
    value
        .map(|value| {
            value.to_str().and_then(|n| n.parse().ok()).ok_or_else(|| {
                Failure::new(
                    Exit::Config,
                    format!("{name} must be a nonnegative integer"),
                )
            })
        })
        .transpose()
}

pub(crate) fn budget_name(key: &SessionKey) -> String {
    let mut digest = Sha256::new();
    for part in [
        key.owner.product(),
        key.owner.person(),
        key.owner.agent(),
        &key.name,
    ] {
        digest.update((part.len() as u64).to_le_bytes());
        digest.update(part.as_bytes());
    }
    let name = base16ct::lower::encode_string(&digest.finalize());
    format!("budget-{name}.ledger")
}

/// A name no other judgment of this product has, in this process or another.
fn question() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("judgment/{}-{}-{next}", Wall.now().0, std::process::id())
}

impl Tiers {
    pub fn open(dir: &Path, key: &SessionKey, plan: Plan, affinity: &str) -> Result<Self, Failure> {
        Self::open_up_to(dir, key, plan, affinity, None)
    }

    /// `calls` lowers the number of background sends, retries included, and holds for as long as
    /// the ledger does. No new day renews it.
    pub fn open_up_to(
        dir: &Path,
        key: &SessionKey,
        plan: Plan,
        affinity: &str,
        calls: Option<u64>,
    ) -> Result<Self, Failure> {
        let connections = Connections::open(&plan, affinity)?;
        let file = dir.join(budget_name(key));
        let mut limits = limits(|name| std::env::var_os(name))?;
        if let Some(calls) = calls {
            limits = capped(limits, calls);
        }
        let budget = Budget::open(&file, limits)
            .map_err(|_| Failure::new(Exit::Session, "cannot confirm the session model budget"))?;
        Ok(Self {
            budget: Arc::new(budget),
            plan,
            connections,
            routes: Arc::new(Routes::new(affinity)),
            receipts: Arc::new(FileReceipts::at(dir)),
            told: Arc::default(),
        })
    }

    /// The same session on another connection. It keeps the budget and receipts.
    pub fn beside(&self, plan: Plan, affinity: &str) -> Result<Self, Failure> {
        Ok(Self {
            budget: self.budget.clone(),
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

    /// The recorded connection of a worker, charged to this session's budget,
    /// with the context size of its model there.
    pub fn worker_connection(
        &self,
        route: &psys_types::ChildRoute,
        windows: &Windows,
    ) -> Result<(Arc<Gateway>, Option<u64>), &'static str> {
        let (endpoint, gateway) = self.routes.connect(&self.plan, &self.connections, route)?;
        let window = windows.through(endpoint.as_ref()).of(&route.model);
        let gateway = gateway.metered(self.budget.clone(), Task::Foreground, &route.model);
        Ok((Arc::new(gateway), window))
    }

    pub fn foreground(&self, model: &str) -> Arc<Gateway> {
        let gateway = self.connections.get(&self.plan.chat);
        Arc::new(gateway.metered(self.budget.clone(), Task::Foreground, model))
    }

    fn metered(&self, task: Task, route: &Route) -> Arc<dyn MeasuredModel> {
        let open = |route: &Route| -> Arc<dyn MeasuredModel> {
            let gateway = self.connections.get(&route.endpoint);
            Arc::new(gateway.metered(self.budget.clone(), task, &route.profile.model))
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
                step: question(),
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

    pub fn memory(&self) -> Arc<PrivateHost> {
        self.host(Task::Memory, calls::MEMORY, &MEMORY)
    }

    pub fn world(&self) -> Arc<PrivateHost> {
        let kinds = [CallKind::World, CallKind::WorldMeeting];
        self.host(Task::World, calls::WORLD, &kinds)
    }

    /// Work deserves the model of the conversation, on its connection. The calls still count as
    /// background work, so they have its allowance and end where it ends.
    pub fn advisory(&self, model: &str) -> Arc<PrivateHost> {
        let gateway = self.connections.get(&self.plan.chat);
        let model = gateway.metered(self.budget.clone(), Task::World, model);
        let host = PrivateHost::recording(Arc::new(model), calls::WORLD, self.receipts.clone());
        Arc::new(host)
    }

    fn host(&self, task: Task, max_output: u32, kinds: &[CallKind]) -> Arc<PrivateHost> {
        let host = PrivateHost::recording(
            self.metered(task, &self.plan.background),
            max_output,
            self.receipts.clone(),
        );
        Arc::new(kinds.iter().fold(host, |host, &call| {
            host.with_route(call, self.metered(task, self.plan.route(call)))
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_outlets::budget::{Charge, Completion, Deferred};

    fn open(path: &Path, values: &[(&str, &str)]) -> Arc<Budget> {
        let limits = limits(|name| {
            let (_, value) = values.iter().find(|(key, _)| *key == name)?;
            Some(value.into())
        });
        Arc::new(Budget::open(path, limits.ok().unwrap()).unwrap())
    }

    fn spend(budget: &Arc<Budget>, task: Task, tokens: u64) -> Result<(), Deferred> {
        let charge = Charge {
            tokens,
            ..Charge::default()
        };
        budget.begin(task)?.finish(charge, Completion::Completed);
        Ok(())
    }

    #[test]
    fn a_call_limit_is_not_renewed_by_the_next_window() {
        let dir = tempfile::tempdir().unwrap();
        let short = limits(|name| (name == "PSYCHE_BACKGROUND_WINDOW_SECONDS").then(|| "1".into()));
        let limits = capped(short.ok().unwrap(), 2);
        let budget = Arc::new(Budget::open(&dir.path().join("ledger"), limits).unwrap());
        for _ in 0..2 {
            spend(&budget, Task::World, 5).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(1_100));
        }
        let used = budget.totals(Task::World);
        assert_eq!((used.calls, used.tokens), (2, 10));
        assert_eq!(spend(&budget, Task::World, 5), Err(Deferred::Calls));
    }

    #[test]
    fn memory_continues_past_the_old_limits_and_a_loop_still_stops() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger");
        // Reopening must neither reset nor shorten the allowance.
        for _ in 0..2 {
            let budget = open(&path, &[]);
            for _ in 0..50 {
                spend(&budget, Task::Memory, 2_000).unwrap();
            }
        }
        let budget = open(&path, &[]);
        let used = budget.totals(Task::Memory);
        assert_eq!((used.calls, used.tokens), (100, 200_000));
        // One large receipt reaches the token limit of this window.
        spend(&budget, Task::Memory, WINDOW_TOKENS).unwrap();
        assert_eq!(spend(&budget, Task::Memory, 1), Err(Deferred::Tokens));
        assert_eq!(budget.window_seconds(), NonZeroU64::new(WINDOW_SECONDS));
    }

    #[test]
    fn memory_leaves_half_of_the_window_to_a_judgment_route() {
        let dir = tempfile::tempdir().unwrap();
        let budget = open(&dir.path().join("ledger"), &[]);
        budget.reserve_judgments();
        spend(&budget, Task::Memory, WINDOW_TOKENS / 2).unwrap();
        assert_eq!(spend(&budget, Task::Memory, 1), Err(Deferred::Tokens));
        spend(&budget, Task::Judgment, 1).unwrap();
    }

    #[test]
    fn the_call_limit_and_a_lifetime_allowance_can_be_set() {
        let dir = tempfile::tempdir().unwrap();
        let values = [
            ("PSYCHE_BACKGROUND_WINDOW_SECONDS", "0"),
            ("PSYCHE_BACKGROUND_CALLS", "2"),
        ];
        let budget = open(&dir.path().join("ledger"), &values);
        assert_eq!(budget.window_seconds(), None);
        for _ in 0..2 {
            spend(&budget, Task::Memory, 0).unwrap();
        }
        assert_eq!(spend(&budget, Task::Memory, 0), Err(Deferred::Calls));
        assert!(limits(|_| Some("many".into())).is_err());
    }
}
