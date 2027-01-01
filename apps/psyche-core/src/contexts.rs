// SPDX-License-Identifier: AGPL-3.0-only
//! The kits an agent moves between. Themis supplies their text, the kit crate
//! the tool that opens one, and this file joins them to a session.
use crate::{cli::Exit, external, hands, memory, pieria::Product, program::Failure};
use psys_contract::{AgentEntry, Conduct, Contract, ToolServer, WorkKit as Dedicated};
use psys_kit::contexts;
use psys_method::{
    Error as MethodError,
    compose::{Declared, Kits},
    format::Tier,
    pack::Packs,
};
use psys_outlets::thinking::EFFORTS;
use psys_runtime::{ChildModel, Worker};
use psys_session_journal::tools::Tools;
use psys_types::{Opening, Tool};
use std::{collections::BTreeMap, path::Path, sync::Arc};

/// Capability of the worker openings made here. No product declares it.
const DEDICATED: &str = "dedicated kit";

fn config(message: String) -> Failure {
    Failure::new(Exit::Config, message)
}

fn kits(packs: &Packs, agent: &AgentEntry) -> Result<Kits, Failure> {
    let declared = agent.kits.iter().map(|kit| Declared {
        kind: &kit.kind,
        about: &kit.about,
        tools: &kit.tools,
        instructions: &kit.instructions,
        effort: kit.effort.as_deref(),
    });
    Kits::read(packs, declared).map_err(|error| {
        let why = match &error {
            MethodError::Unknown("kit", kind) => crate::packs::left_out(packs, kind),
            _ => None,
        };
        let why = why.unwrap_or_else(|| error.to_string());
        config(format!("agent {}: {why}", agent.id))
    })
}

/// Refuse a kit that does not exist, or that needs a tool this core never has.
/// One whose tools are only missing in a session is not offered there.
fn check(
    packs: &Packs,
    agent: &AgentEntry,
    servers: &BTreeMap<String, ToolServer>,
) -> Result<(), Failure> {
    let tools = hands::tools(psys_tools::Access::Full);
    // The browser kit of the general pack describes the tool of another host. The names of its
    // actions differ from `psys_kit::browser`, so it stays refused.
    let known = |name: &str| {
        memory::TOOLS.contains(&name)
            || [
                psys_kit::status::STATUS,
                psys_kit::guide::GUIDE,
                psys_kit::persona::PERSONA,
                psys_kit::forge::TOOL,
                psys_kit::originals::TOOL,
            ]
            .contains(&name)
            || tools.iter().any(|t| t.name == name)
            || external::known(name, servers)
    };
    for kit in kits(packs, agent)?.iter() {
        if let Some(tool) = kit.needs.iter().find(|tool| !known(tool)) {
            return Err(config(format!(
                "agent {}: kit {:?} needs the unknown tool {tool:?}",
                agent.id, kit.kind
            )));
        }
    }
    Ok(())
}

/// The folders of a product's methods that hold something nobody here reads yet.
fn idle(methods: &psys_contract::Methods) -> impl Iterator<Item = &'static str> {
    [("kits", &methods.kits), ("scenarios", &methods.scenarios)]
        .into_iter()
        .filter_map(|(name, folder)| folder.as_ref().map(|_| name))
}

/// Load the selected product and check the kits of all its agents, as startup
/// does for their tools and methods.
pub(crate) fn product() -> Result<Product, Failure> {
    let product = Product::load()?;
    let Some(folder) = std::env::var_os("PSYCHE_PRODUCT") else {
        check(&product.packs, &product.agent, &product.mcp_servers)?;
        return Ok(product);
    };
    let version = env!("CARGO_PKG_VERSION").parse().expect("Cargo version");
    let contract = Contract::for_startup(Path::new(&folder), &version)
        .map_err(|error| config(error.to_string()))?;
    for name in idle(&contract.methods) {
        eprintln!(
            "psyche: The product's methods/{name} is not used. Psyche Core reads only \
             methods/skills. Declare kits in the agent's file."
        );
    }
    let servers = &contract.mcp_servers;
    let mut agents = contract.agents.iter();
    agents.try_for_each(|agent| check(&product.packs, agent, servers))?;
    Ok(product)
}

/// How a session opens.
enum Shape {
    /// Nothing to choose, so no byte is added.
    Plain,
    /// The agent's only kind of work stands in its instructions.
    Single(String),
    /// A line for each of these. The model opens one when a task calls for it.
    Several(Kits),
}

pub(crate) struct Contexts {
    kits: Kits,
    /// Themis's hint of how hard a dedicated run thinks, by kind.
    efforts: BTreeMap<String, &'static str>,
}

impl Contexts {
    pub fn new(packs: &Packs, agent: &AgentEntry) -> Result<Self, Failure> {
        let kits = kits(packs, agent)?;
        let word = |tier| match tier {
            Tier::Low => "low",
            Tier::Medium => "medium",
            Tier::High => "high",
        };
        let efforts = kits
            .iter()
            .filter_map(|kit| Some((kit.kind.clone(), word(kit.tiers.run?))))
            .collect();
        Ok(Self { kits, efforts })
    }

    fn shape(&self, agent: &AgentEntry, tools: &[Tool], goal: bool) -> Shape {
        // A goal with its own procedure is one kind of work from start to end.
        if goal && agent.goal.is_some() {
            return Shape::Plain;
        }
        let open = agent
            .conversation
            .as_ref()
            .filter(|w| w.how == "work-on" && w.what == "code")
            .map(|_| "code");
        let offered = self.kits.offered(&names(tools), open);
        let works = agent.conduct == Some(Conduct::Work) && agent.conversation.is_none();
        match self.kits.single() {
            Some(only) if works => match offered.single() {
                Some(_) => Shape::Single(only.opening().into()),
                None => Shape::Plain,
            },
            _ if offered.is_empty() => Shape::Plain,
            _ => Shape::Several(offered),
        }
    }

    /// Complete the opening of a new session. The result is the text that belongs
    /// in its instructions, for an agent with a single kind of work.
    pub fn open(
        &self,
        agent: &AgentEntry,
        opening: &mut Opening,
        workers: &BTreeMap<String, Worker>,
        goal: bool,
    ) -> Option<contexts::Fixed> {
        match self.shape(agent, &opening.tools, goal) {
            Shape::Plain => None,
            Shape::Single(text) => Some(contexts::Fixed(text)),
            Shape::Several(offered) => {
                let kinds: Vec<_> = offered.iter().map(|kit| kit.kind.as_str()).collect();
                let delegates: Vec<_> = workers.keys().map(String::as_str).collect();
                let contents = offered.contents().unwrap_or_default();
                contexts::offer(opening, &contents, &kinds, &delegates);
                None
            }
        }
    }

    /// What a child reads of the kit that its conversation opened.
    pub fn page(&self, kind: &str) -> Option<psys_harness::Page> {
        self.kits.get(kind).map(|kit| psys_harness::Page {
            name: format!("Kit {kind}"),
            revision: crate::workflow::revision(kit.opening()),
            text: kit.opening().into(),
        })
    }

    /// An opening of its own for each kit whose tools a child can have. It holds
    /// the whole kit, and the conversation that asked for it keeps its own.
    pub fn workers(
        &self,
        tools: &[Tool],
        pieria: bool,
    ) -> Result<BTreeMap<String, Worker>, Failure> {
        let mut workers = BTreeMap::new();
        if self.kits.is_empty() {
            return Ok(workers);
        }
        // The same product with its worker kit replaced by each of these.
        let mut product = Product::load()?;
        product.agent.capabilities = vec![DEDICATED.into()];
        let allowed = product.agent.tools.clone();
        let available: Vec<_> = names(tools)
            .into_iter()
            .filter(|tool| hands::worker_tool(tool))
            .filter(|tool| allowed.as_ref().is_none_or(|names| names.contains(*tool)))
            .collect();
        for kit in self.kits.iter() {
            let Some(own) = kit.tools(&available).filter(|own| !own.is_empty()) else {
                continue;
            };
            let worker = if pieria {
                product.agent.worker = Some(Dedicated {
                    kind: DEDICATED.into(),
                    capability: DEDICATED.into(),
                    tools: own,
                    instructions: kit.run().into(),
                });
                product.worker(tools)?
            } else {
                Worker {
                    fixed: kit.run().into(),
                    kit_tools: Some(own),
                }
            };
            workers.insert(kit.kind.clone(), worker);
        }
        Ok(workers)
    }

    /// The tool stays bound for a saved session that recorded it.
    pub fn wrap(&self, tools: Arc<dyn Tools>) -> Arc<dyn Tools> {
        if self.kits.is_empty() {
            return tools;
        }
        let guidance = self
            .kits
            .iter()
            .map(|kit| (kit.kind.clone(), kit.guidance()))
            .collect();
        contexts::wrap(tools, guidance)
    }

    /// The tools the launcher's gate lets through, with the one added here.
    pub fn allowed(&self, agent: &AgentEntry) -> Option<std::collections::BTreeSet<String>> {
        let mut tools = agent.tools.clone()?;
        // A program reaches nothing beyond these tools.
        tools.insert(psys_runtime::CODE_TOOL.into());
        if !self.kits.is_empty() {
            tools.insert(contexts::OPEN.into());
        }
        Some(tools)
    }

    /// Raise the effort of a dedicated run to its kit's hint. An effort in the
    /// call wins, and a session that already thinks harder keeps its own.
    pub fn efforts(&self, choose: Arc<ChildModel>) -> Arc<ChildModel> {
        if self.efforts.is_empty() {
            return choose;
        }
        let efforts = self.efforts.clone();
        Arc::new(move |parent, spec| {
            let hint = spec.kit.as_ref().and_then(|kit| efforts.get(kit));
            if let Some(&hint) = hint
                && spec.effort.is_none()
                && parent.thinking.is_none()
                && rank(&parent.effort) < rank(hint)
            {
                let mut raised = spec.clone();
                raised.effort = Some(hint.into());
                if let Ok(chosen) = choose(parent, &raised) {
                    return Ok(chosen);
                }
            }
            choose(parent, spec)
        })
    }
}

/// An unset effort ranks lowest. An unknown word belongs to one provider and
/// cannot be compared, so it stays.
fn rank(effort: &str) -> usize {
    if effort.is_empty() {
        return 0;
    }
    let known = EFFORTS.iter().position(|known| *known == effort);
    known.map_or(usize::MAX, |at| at + 1)
}

fn names(tools: &[Tool]) -> Vec<&str> {
    tools.iter().map(|tool| tool.name.as_str()).collect()
}
