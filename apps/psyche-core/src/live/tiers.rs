// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Bind one session to explicit foreground and background model routes.
use super::*;
use crate::calls::{self, Plan, Route};
use psyche_model::{
    Connection,
    budget::{Budget, Limits, Task},
};
use psyche_runtime::{SummaryModel, drive::receipts::FileReceipts, host::private::PrivateHost};
use psyche_types::CallProfile;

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
    receipts: Arc<FileReceipts>,
    pub(super) hidden: Vec<String>,
}

/// One gateway for each distinct connection. Calls to it share its sockets.
struct Connections {
    /// `ICARUS_BASE_URL`, unless every call has its own endpoint.
    shared: Option<Gateway>,
    endpoints: Vec<(Connection, Gateway)>,
}

impl Connections {
    fn open(plan: &Plan, affinity: &str) -> Result<Self, Failure> {
        let invalid = |_| Failure::new(Exit::Config, "invalid gateway configuration");
        let routes = || {
            CallKind::ALL
                .into_iter()
                .filter(|call| *call != CallKind::Chat)
                .map(|call| &plan.route(call).endpoint)
                .chain([&plan.background.endpoint, &plan.chat])
        };
        let shared = if routes().any(Option::is_none) {
            let clock = Arc::new(Wall);
            Some(Gateway::from_env(plan.format, affinity.into(), clock, |_| {}).map_err(invalid)?)
        } else {
            None
        };
        let mut endpoints: Vec<(Connection, Gateway)> = Vec::new();
        for endpoint in routes().flatten() {
            if endpoints.iter().all(|(known, _)| known != endpoint) {
                let gateway =
                    Gateway::open_connection(endpoint, affinity.into(), Arc::new(Wall), |_| {})
                        .map_err(invalid)?;
                endpoints.push((endpoint.clone(), gateway));
            }
        }
        Ok(Self { shared, endpoints })
    }

    fn get(&self, endpoint: &Option<Connection>) -> &Gateway {
        match endpoint {
            None => self.shared.as_ref(),
            Some(endpoint) => self
                .endpoints
                .iter()
                .find_map(|(known, gateway)| (known == endpoint).then_some(gateway)),
        }
        .expect("every planned connection is open")
    }
}

fn amount(name: &str) -> Result<Option<u64>, Failure> {
    std::env::var_os(name)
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

impl Tiers {
    pub fn open(
        dir: &Path,
        key: &SessionKey,
        plan: Plan,
        affinity: &str,
        hidden: &[String],
    ) -> Result<Self, Failure> {
        if plan
            .models()
            .any(|model| hidden.iter().any(|value| model.contains(value)))
        {
            return Err(Failure::new(
                Exit::Config,
                "invalid background model: its name contains a hidden value",
            ));
        }
        let connections = Connections::open(&plan, affinity)?;
        let limits = Limits {
            window_seconds: amount("PSYCHE_BACKGROUND_WINDOW_SECONDS")?
                .map(|n| {
                    std::num::NonZeroU64::new(n).ok_or_else(|| {
                        Failure::new(
                            Exit::Config,
                            "PSYCHE_BACKGROUND_WINDOW_SECONDS must be positive",
                        )
                    })
                })
                .transpose()?,
            tokens: amount("PSYCHE_BACKGROUND_TOKENS")?.unwrap_or(100_000),
            cost_micros: amount("PSYCHE_BACKGROUND_COST_MICROS")?,
            calls: amount("PSYCHE_BACKGROUND_CALLS")?.unwrap_or(64),
            retries: amount("PSYCHE_BACKGROUND_RETRIES")?.unwrap_or(2),
        };
        let file = dir.join(budget_name(key));
        let budget = Budget::open(&file, limits)
            .map_err(|_| Failure::new(Exit::Session, "cannot confirm the session model budget"))?;
        Ok(Self {
            budget: Arc::new(budget),
            plan,
            connections,
            receipts: Arc::new(FileReceipts::at(dir)),
            hidden: hidden.to_vec(),
        })
    }

    pub fn foreground(&self, model: &str) -> Arc<Gateway> {
        let gateway = self.connections.get(&self.plan.chat);
        Arc::new(gateway.metered(self.budget.clone(), Task::Foreground, model))
    }

    fn metered(&self, task: Task, route: &Route) -> Arc<Gateway> {
        let gateway = self.connections.get(&route.endpoint);
        Arc::new(gateway.metered(self.budget.clone(), task, &route.profile.model))
    }

    pub fn profile(&self, call: CallKind) -> CallProfile {
        self.plan.route(call).profile.clone()
    }

    /// The original Moirai draw thinks at low effort unless told otherwise.
    pub fn drawing(&self) -> CallProfile {
        self.plan.route(CallKind::Extract).profile_or("low")
    }

    pub fn summary(&self) -> SummaryModel {
        let route = self.plan.route(CallKind::Summary);
        SummaryModel {
            profile: route.profile.clone(),
            model: self.metered(Task::Summary, route),
            separate: (route.endpoint != self.plan.chat).then(|| {
                route
                    .endpoint
                    .as_ref()
                    .map_or(self.plan.format, |endpoint| endpoint.protocol.format())
            }),
        }
    }

    /// Checks the host makes outside the named kinds.
    pub fn periodic(&self) -> Arc<Gateway> {
        self.metered(Task::Periodic, &self.plan.background)
    }

    pub fn memory(&self) -> Arc<PrivateHost> {
        self.host(Task::Memory, calls::MEMORY, &MEMORY)
    }

    pub fn world(&self) -> Arc<PrivateHost> {
        self.host(Task::World, calls::SHORT, &[CallKind::World])
    }

    fn host(&self, task: Task, max_output: u32, kinds: &[CallKind]) -> Arc<PrivateHost> {
        let host = PrivateHost::recording(
            self.metered(task, &self.plan.background),
            max_output,
            self.receipts.clone(),
        )
        .with_hidden(self.hidden.clone());
        Arc::new(kinds.iter().fold(host, |host, &call| {
            host.with_route(call, self.metered(task, self.plan.route(call)))
        }))
    }
}
