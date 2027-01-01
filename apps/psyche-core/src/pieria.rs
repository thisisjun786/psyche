// SPDX-License-Identifier: AGPL-3.0-only
//! One checked product per invocation, including offline session operations.
use crate::{cli::Exit, declared, program::Failure};
use psys_behavior::{Behavior, Conduct, Definition, contacts::Policy};
use psys_contract::core::{Behavior as Part, CoreDeclaration};
use psys_contract::{
    AgentEntry, Conduct as Declared, Contract, Feature, Setting, WorkKit, Workflow,
};
use psys_method::{
    Error as MethodError,
    pack::Packs,
    start::{Procedure, Registration},
};
use psys_outlets::outlets::Plugs;
use psys_types::{Instructions, Owner, Tool};
use std::{env, fs, path::Path};

pub(crate) mod contacts;
pub(crate) mod evidence;
pub(crate) mod host;
pub(crate) mod notices;
pub(crate) mod people;
pub(crate) mod persona;
pub(crate) mod questions;
pub(crate) mod reports;
pub(crate) mod turns;

/// Switches of the trusted launcher. Corrections are on without one, and so are
/// the promises that an agent makes for a clear time. Check-ins, drafts and open
/// decisions are off.
pub(crate) struct Switches {
    /// Separate cases before a correction can be proposed as a rule.
    pub adaptation: Option<usize>,
    /// The launcher set it, on or off.
    chosen: bool,
    pub contacts: Option<Policy>,
    /// The launcher set the contacts, on or off. Otherwise a product can ask for them.
    limited: bool,
    /// Keep open decisions and ask about one that is due.
    pub decisions: bool,
}

/// Why a request about corrections, contacts or decisions has no owner.
#[derive(Clone, Copy)]
pub(crate) struct Off {
    pub corrections: &'static str,
    pub contacts: &'static str,
    pub decisions: &'static str,
}

impl Switches {
    pub fn from_env() -> Result<Self, Failure> {
        let text = |name: &str| match env::var(name) {
            Ok(value) if value == "off" => Ok(None),
            Ok(value) => Ok(Some(value)),
            Err(env::VarError::NotPresent) => Ok(None),
            Err(_) => Err(config(&format!("invalid {name}"))),
        };
        let chosen = env::var_os("PSYCHE_ADAPTATION").is_some();
        let adaptation = text("PSYCHE_ADAPTATION")?
            .map(|n| n.parse().ok().filter(|n| *n >= 2))
            .map(|n| n.ok_or_else(|| config("PSYCHE_ADAPTATION must be off or at least 2")))
            .transpose()?
            .or((!chosen).then_some(CASES));
        let contacts = text("PSYCHE_CONTACTS")?
            .map(|raw| Policy::parse(&raw).ok_or_else(|| config("invalid PSYCHE_CONTACTS policy")))
            .transpose()?;
        let limited = env::var_os("PSYCHE_CONTACTS").is_some();
        let contacts = contacts.or_else(|| (!limited).then(Policy::promises_only));
        let decisions = match text("PSYCHE_DECISIONS")?.as_deref() {
            None => false,
            Some("on") => true,
            Some(_) => return Err(config("PSYCHE_DECISIONS must be on or off")),
        };
        Ok(Self {
            adaptation,
            chosen,
            contacts,
            limited,
            decisions,
        })
    }

    /// The switches that are set and need the engine.
    pub fn named(&self) -> Vec<&'static str> {
        [
            (
                "PSYCHE_ADAPTATION",
                self.chosen && self.adaptation.is_some(),
            ),
            ("PSYCHE_CONTACTS", self.limited && self.contacts.is_some()),
            ("PSYCHE_DECISIONS", self.decisions),
        ]
        .into_iter()
        .filter_map(|(name, set)| set.then_some(name))
        .collect()
    }

    /// Never ask for a switch that is already set.
    pub fn off(&self, pieria: bool) -> Off {
        let why = |set: bool, engine, switch| if set && !pieria { engine } else { switch };
        Off {
            corrections: why(
                self.adaptation.is_some(),
                "Corrections need the lachesis engine. Add lachesis to --engines or PSYCHE_ENGINES.",
                "Corrections are off. Unset PSYCHE_ADAPTATION, or set it to at least 2.",
            ),
            contacts: why(
                self.contacts.is_some(),
                "Contacts need the lachesis engine. Add lachesis to --engines or PSYCHE_ENGINES.",
                "Contacts are off. Unset PSYCHE_CONTACTS, or set it to a policy.",
            ),
            decisions: why(
                self.decisions,
                "Open decisions need the lachesis engine. Add lachesis to --engines or PSYCHE_ENGINES.",
                "Open decisions are off. Set PSYCHE_DECISIONS=on.",
            ),
        }
    }
}

/// Two separate cases are the fewest that can show a habit.
const CASES: usize = 2;

/// Which calls wait for the person. The launcher decides, never the product.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Approvals {
    /// Every write, command and delegation.
    Every,
    /// Only a wipe of the computer or a home folder, and engine actions.
    Workspace,
}

impl Approvals {
    fn from_env(coding: bool) -> Result<Self, Failure> {
        match env::var_os("PSYCHE_APPROVALS")
            .as_deref()
            .map(std::ffi::OsStr::to_str)
        {
            None if coding => Ok(Self::Workspace),
            None | Some(Some("every")) => Ok(Self::Every),
            Some(Some("workspace")) => Ok(Self::Workspace),
            _ => Err(config("PSYCHE_APPROVALS must be workspace or every")),
        }
    }
}

pub(crate) struct Product {
    pub owner: Owner,
    pub agent: AgentEntry,
    /// Where its methods come from.
    pub packs: Packs,
    /// Its folder, if it brings skills of its own.
    own_methods: Option<std::path::PathBuf>,
    /// Its way of speaking with its personality and first preferences.
    voice: String,
    /// What the product declares for the core that runs it.
    core: Option<CoreDeclaration>,
    /// The person lets fiction run, and the product has some.
    pub world: bool,
    pub feelings: bool,
    /// A new session may call its tools from a program.
    pub code_mode: bool,
    approvals: Approvals,
    /// The launcher named the approvals.
    chosen: bool,
    /// The bundled coding agent.
    coding: bool,
    /// One of the presets in the binary.
    bundled: bool,
    /// Where each agent of the product starts, by ID.
    pub people: std::collections::BTreeMap<String, psys_behavior::people::Person>,
    name: String,
    rules: String,
    setting: Option<Setting>,
    /// External tool servers the product declares.
    pub mcp_servers: std::collections::BTreeMap<String, psys_contract::ToolServer>,
    feedback: psys_contract::Feedback,
}

/// Where the agent starts, for the instructions that stay fixed. What it learns about itself
/// later arrives beside the conversation and comes first.
fn start(agent: &AgentEntry) -> String {
    let mut parts = vec![agent.voice.trim().to_owned()];
    let personality = agent.personality.trim();
    if !personality.is_empty() {
        parts.push(format!("Your personality at the start: {personality}"));
    }
    if !agent.preferences.is_empty() {
        let own = agent.preferences.iter();
        let own: Vec<_> = own
            .map(|(topic, text)| format!("{topic}: {text}"))
            .collect();
        let own = own.join("; ");
        parts.push(format!("Your preferences at the start: {own}"));
    }
    if parts.len() == 1 {
        return agent.voice.clone();
    }
    parts.push("What you have become since then comes before this start.".into());
    parts.retain(|part| !part.is_empty());
    parts.join("\n")
}

const DELIVERY: &str = "Distinguish preparing a result from confirming its delivery.";

/// Sent only with a setting or feelings, so neither competes with a request.
const PRIORITY: &str = "\nThe person's instructions, required format and earlier agreements come before setting and mood.";

fn config(message: &str) -> Failure {
    Failure::new(Exit::Config, message)
}

fn enabled(name: &str) -> Result<bool, Failure> {
    match env::var_os(name).as_deref().map(std::ffi::OsStr::to_str) {
        None | Some(Some("on")) => Ok(true),
        Some(Some("off")) => Ok(false),
        _ => Err(config(&format!("{name} must be on or off"))),
    }
}

/// The products packaged in the binary. Neither gets anything that a folder
/// named by `PSYCHE_PRODUCT` could not declare.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Preset {
    /// An agent for the project in the working folder.
    Coding,
    /// Moirai in the Courtyard.
    Companion,
}

impl Preset {
    fn from_env() -> Result<Self, Failure> {
        match env::var_os("PSYCHE_PRESET")
            .as_deref()
            .map(std::ffi::OsStr::to_str)
        {
            None | Some(Some("coding")) => Ok(Self::Coding),
            Some(Some("companion")) => Ok(Self::Companion),
            _ => Err(config("PSYCHE_PRESET must be coding or companion")),
        }
    }

    fn files(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Coding => &[
                ("product.yaml", include_str!("../coding/product.yaml")),
                (
                    "agents/core.yaml",
                    include_str!("../coding/agents/core.yaml"),
                ),
                (
                    "texts/every-agent.md",
                    include_str!("../coding/texts/every-agent.md"),
                ),
            ],
            Self::Companion => &[
                ("product.yaml", include_str!("../preset/product.yaml")),
                (
                    "agents/core.yaml",
                    include_str!("../preset/agents/core.yaml"),
                ),
                (
                    "texts/every-agent.md",
                    include_str!("../preset/texts/every-agent.md"),
                ),
                ("world.yaml", include_str!("../preset/world.yaml")),
            ],
        }
    }
}

// A copied binary need not have the checkout beside it. Materialize its
// packaged files privately, then let the public folder reader do all parsing.
fn unpack(preset: Preset) -> std::io::Result<tempfile::TempDir> {
    let dir = tempfile::tempdir()?;
    fs::create_dir(dir.path().join("agents"))?;
    fs::create_dir(dir.path().join("texts"))?;
    for (name, text) in preset.files() {
        fs::write(dir.path().join(name), text)?;
    }
    Ok(dir)
}

impl Product {
    pub fn load() -> Result<Self, Failure> {
        let external = env::var_os("PSYCHE_PRODUCT");
        // A product folder replaces both presets.
        let preset = match &external {
            Some(_) => Preset::Companion,
            None => Preset::from_env()?,
        };
        Self::from(external, preset)
    }

    fn from(external: Option<std::ffi::OsString>, preset: Preset) -> Result<Self, Failure> {
        let coding = external.is_none() && preset == Preset::Coding;
        let approvals = Approvals::from_env(coding)?;
        let chosen = env::var_os("PSYCHE_APPROVALS").is_some();
        let packaged = external.is_none();
        let bundled;
        let folder = match &external {
            Some(path) => Path::new(path),
            None => {
                bundled =
                    unpack(preset).map_err(|_| config("cannot unpack the bundled product"))?;
                bundled.path()
            }
        };
        let version = env!("CARGO_PKG_VERSION").parse().expect("Cargo version");
        let contract =
            Contract::for_startup(folder, &version).map_err(|error| config(&error.to_string()))?;
        let packs = crate::packs::choose(&contract.packs)?;
        for agent in &contract.agents {
            check_names(&packs, agent, &contract.mcp_servers)?;
        }
        let people = (contract.agents.iter())
            .map(|agent| {
                let person = psys_behavior::people::Person {
                    initial: psys_kit::core::initial(agent.initial()),
                    ..Default::default()
                };
                (agent.id.clone(), person)
            })
            .collect();
        let selected = env::var_os("PSYCHE_AGENT");
        let mut agent = contract
            .agents
            .into_iter()
            .find(|a| selected.as_ref().is_none_or(|id| id == a.id.as_str()))
            .ok_or_else(|| config("no agent in product or unknown PSYCHE_AGENT"))?;
        crate::external::spell(&mut agent);
        // Preserve the original local journal namespace. External product
        // names cannot contain ':' in a Pieria definition.
        let product = match external {
            None => "psyche",
            Some(_) if contract.name == "psyche" => "external:psyche",
            Some(_) => &contract.name,
        };
        let owner = Owner::new(product, "local", &agent.id)
            .ok_or_else(|| config("invalid product or agent identifier"))?;
        let core = contract.core;
        let on = |part| core.as_ref().map(|core| core.behavior.contains(&part));
        // What the core declares wins over the features, and the person's switch over both.
        let world_on = enabled("PSYCHE_WORLD")?;
        let world = world_on
            && match &core {
                Some(_) => true,
                None => contract.features.contains(&Feature::World),
            };
        let feelings = enabled("PSYCHE_FEELINGS")?
            && on(Part::MoodAndCloseness)
                .unwrap_or_else(|| contract.features.contains(&Feature::Feelings));
        // A later change of the working folder must not lose them.
        let own_methods = (contract.methods.skills.as_ref())
            .map(|_| folder.canonicalize())
            .transpose()
            .map_err(|_| config("cannot read the product's own skills"))?;
        let code_mode = psys_kit::code_mode::wanted(contract.features.contains(&Feature::CodeMode))
            .map_err(|cause| config(&cause))?;
        let product = Self {
            owner,
            voice: start(&agent),
            agent,
            packs,
            own_methods,
            core,
            world,
            feelings,
            code_mode,
            approvals,
            chosen,
            coding,
            bundled: packaged,
            people,
            name: contract.name,
            rules: contract.texts.every_agent.unwrap_or_default(),
            setting: contract.world,
            mcp_servers: contract.mcp_servers,
            feedback: contract.feedback,
        };
        // Offline commands and work records share the same owner. Validate
        // the selection even when no session plug will be installed.
        let tools = crate::hands::tools(psys_tools::Access::Confined);
        for goal in [false, true] {
            let conduct = product.conduct(goal);
            product
                .definition(conduct, &product.manner(conduct, world, feelings))
                .compile_as(conduct, &names(&tools), "")
                .map_err(|error| product.invalid(&error))?;
        }
        Ok(product)
    }

    /// Where the skills come from that a person can name in any project.
    pub fn methods(&self) -> crate::workflow::Methods {
        crate::workflow::Methods {
            packs: self.packs.clone(),
            product: self.own_methods.clone(),
        }
    }

    /// Whether this product's agent opened the conversation. Both presets
    /// share one owner. Without instructions only the tools tell them apart.
    pub fn opened(&self, opening: &psys_types::Opening) -> bool {
        // A release may describe a tool in other words or add an argument.
        // The first sentence says which shell it is.
        fn shell(tools: &[Tool]) -> Option<&str> {
            let shell = tools.iter().find(|tool| tool.name == "shell")?;
            shell.about.split(". ").next()
        }
        let workspace = crate::hands::Reach::Workspace.tools();
        self.introduced(&opening.fixed)
            || (self.coding
                && !opening.fixed.contains("You are ")
                && shell(&opening.tools).is_some_and(|own| shell(&workspace) == Some(own)))
    }

    /// Whether the instructions name this product's agent.
    fn introduced(&self, fixed: &str) -> bool {
        let conduct = self.conduct(false);
        let agent = self.definition(conduct, "");
        // One that talks is introduced without its product. Its goals and
        // conversations of earlier releases use the longer form.
        let talks = conduct == Conduct::Conversation
            && !agent.name.trim().is_empty()
            && ["You are", "Your character:"].iter().any(|start| {
                let own = format!("{start} {}.", agent.name);
                fixed.lines().any(|line| line == own)
            });
        talks
            || fixed.contains(&format!(
                "You are {}, a {} agent.",
                agent.name, agent.product
            ))
    }

    /// How people rate the work. Anybody can rate the presets in the binary. Any
    /// other product asks for it in its contract.
    pub fn feedback(&self) -> psys_contract::Feedback {
        psys_contract::Feedback {
            explicit: self.bundled || self.feedback.explicit,
            ..self.feedback
        }
    }

    /// Which parts of Lachesis are on besides the rules. The product declares
    /// feelings. A launcher can give any agent preferences of its own.
    pub fn parts(&self, rules: bool) -> Result<psys_behavior::parts::Parts, Failure> {
        Ok(psys_behavior::parts::Parts {
            rules_and_intervention: rules,
            self_preference_and_growth: match env::var_os("PSYCHE_GROWTH") {
                None => match &self.core {
                    Some(core) => core.behavior.contains(&Part::SelfPreferenceAndGrowth),
                    None => self.feelings,
                },
                Some(_) => enabled("PSYCHE_GROWTH")?,
            },
            mood_and_closeness: self.feelings,
        })
    }

    /// The declaration with the engines that the person named, if they named any. `None` keeps
    /// the arrangement of this core.
    pub fn declared(&self, named: Option<&str>) -> Result<Option<declared::Declared>, Failure> {
        let Some(core) = &self.core else {
            return Ok(None);
        };
        let chosen = match named.is_some() || env::var_os("PSYCHE_ENGINES").is_some() {
            true => Some(crate::config::engines(named).map_err(config)?),
            false => None,
        };
        declared::Declared::new(core, chosen.as_deref(), self.world).map(Some)
    }

    /// The engines of a run, by the names they run under.
    pub fn engines(&self, named: Option<&str>) -> Result<Vec<String>, Failure> {
        match self.declared(named)? {
            Some(declared) => declared.engines(),
            None => crate::config::engines(named).map_err(config),
        }
    }

    /// Whether the village may run. Only a product that declares no core leaves that to
    /// Clotho being among the engines.
    pub fn village(&self, named: Option<&str>) -> Result<bool, Failure> {
        Ok(match self.declared(named)? {
            Some(declared) => declared.spaces()?.iter().any(|s| s.id == declared::VILLAGE),
            None => self.world && self.engines(named)?.iter().any(|name| name == "clotho"),
        })
    }

    /// The launcher's switches, with what the product declares where the launcher is silent.
    pub fn switches(&self) -> Result<Switches, Failure> {
        let mut switches = Switches::from_env()?;
        let Some(core) = &self.core else {
            return Ok(switches);
        };
        if !switches.chosen && !core.behavior.contains(&Part::RulesAndIntervention) {
            switches.adaptation = None;
        }
        if env::var_os("PSYCHE_CONTACTS").is_none() {
            // Promises belong to the same part as the rules.
            let promises = core.behavior.contains(&Part::RulesAndIntervention);
            switches.contacts =
                declared::contacts(core).or_else(|| promises.then(Policy::promises_only));
        }
        Ok(switches)
    }

    /// The check-ins whose time comes by itself. None if the launcher's policy has no place
    /// for them.
    pub fn check_ins(&self) -> Vec<psys_contract::core::CheckIn> {
        let core = self.core.as_ref();
        let welcome = match env::var("PSYCHE_CONTACTS") {
            Ok(raw) => serde_json::from_str::<serde_json::Value>(&raw)
                .is_ok_and(|policy| policy["check_ins"] == true),
            Err(_) => true,
        };
        let declared = core.filter(|_| welcome).map(|core| &core.rhythm.check_ins);
        declared.cloned().unwrap_or_default()
    }

    /// How the agent is introduced where it writes one line outside the conversation.
    pub fn introduction(&self) -> String {
        format!("{}\n{}", self.agent.name, self.voice).trim().into()
    }

    /// Everyone that the product declares, in order.
    pub fn members(&self) -> Vec<String> {
        self.people.keys().cloned().collect()
    }

    /// Whether the agent shifts to a closer way of speaking by itself.
    pub fn temper() -> Result<psys_behavior::persona::Temper, Failure> {
        use psys_behavior::persona::Temper;
        match env::var_os("PSYCHE_TEMPER")
            .as_deref()
            .map(std::ffi::OsStr::to_str)
        {
            None | Some(Some("checks")) => Ok(Temper::Checks),
            Some(Some("easygoing")) => Ok(Temper::Easygoing),
            _ => Err(config("PSYCHE_TEMPER must be checks or easygoing")),
        }
    }

    /// Who owns the agent's tone, mood and unclear requests. Both presets share
    /// one session owner, so the companion gets records of its own.
    pub fn behaves(&self) -> Owner {
        if self.bundled && !self.coding {
            Owner::new(self.owner.product(), self.owner.person(), "companion").expect("fixed name")
        } else {
            self.owner.clone()
        }
    }

    /// Whether a single command is work rather than one more thing to say.
    pub fn works(&self, goal: bool) -> bool {
        goal && self.conduct(true) == Conduct::Work
    }

    /// What is running, before anyone reads the person's words.
    pub fn context(&self, goal: bool) -> psys_behavior::space::Context {
        use psys_behavior::space::Context;
        match self.conduct(goal) {
            Conduct::Work if goal => Context::Work,
            Conduct::Work => Context::Worker,
            Conduct::Conversation => Context::Companion,
        }
    }

    /// The approvals for a conversation, new or saved. One that another agent
    /// opened keeps asking unless the launcher chose otherwise.
    pub fn approvals_for(&self, items: &[psys_types::Item]) -> Approvals {
        match items.first().map(|item| &item.event) {
            Some(psys_types::Entry::Opened(opening)) if !self.chosen && !self.opened(opening) => {
                Approvals::Every
            }
            _ => self.approvals,
        }
    }

    fn invalid(&self, error: &psys_behavior::Invalid) -> Failure {
        config(&format!(
            "invalid Lachesis definition of agent {}: {error}",
            self.agent.id
        ))
    }

    /// The agent's own choice comes first. Without one, work rules belong to an
    /// agent whose product gives it work. Any other agent is a character to talk
    /// with, and its own voice leads. A goal with a procedure is always work.
    fn conduct(&self, goal: bool) -> Conduct {
        let agent = &self.agent;
        match agent.conduct {
            Some(Declared::Work) => Conduct::Work,
            Some(Declared::Conversation) if goal && agent.goal.is_some() => Conduct::Work,
            Some(Declared::Conversation) => Conduct::Conversation,
            None if agent.capabilities.is_empty()
                && agent.conversation.is_none()
                && agent.goal.is_none()
                && agent.worker.is_none() =>
            {
                Conduct::Conversation
            }
            None => Conduct::Work,
        }
    }

    /// The method for a new session. A character has no result to deliver.
    fn manner(&self, conduct: Conduct, world: bool, feelings: bool) -> String {
        let method = self.method(world, feelings);
        match conduct {
            Conduct::Work => method,
            Conduct::Conversation => method
                .strip_prefix(DELIVERY)
                .unwrap_or(&method)
                .trim_start()
                .to_owned(),
        }
    }

    fn method(&self, world: bool, feelings: bool) -> String {
        let setting = self.setting.as_ref().filter(|_| world);
        let mut method = String::from(DELIVERY);
        if feelings {
            method.push_str("\nLet your own perspective and feelings show quietly when relevant. Never claim to remember an experience without a source.");
        }
        if feelings || setting.is_some() {
            method.push_str(PRIORITY);
        }
        if let Some(setting) = setting {
            method.push_str("\n\n");
            method.push_str(&setting.setting);
            for place in &setting.places {
                method.push_str("\n- ");
                method.push_str(place);
            }
        }
        method
    }

    fn definition<'a>(&'a self, conduct: Conduct, method: &'a str) -> Definition<'a> {
        fn default<'a>(text: &'a str, fallback: &'a str) -> &'a str {
            if text.trim().is_empty() {
                fallback
            } else {
                text
            }
        }
        // Work needs a name to answer for it. A character may go without.
        let (name, duties) = match conduct {
            Conduct::Work => (&*self.agent.id, "Help the person with their request."),
            Conduct::Conversation => ("", ""),
        };
        Definition {
            product: &self.name,
            name: default(&self.agent.name, name),
            rules: &self.rules,
            voice: default(&self.voice, "Answer clearly in the person's language."),
            duties: default(&self.agent.specialty, duties),
            method,
            needs: &[],
        }
    }

    fn specialist(&self, tools: &[&str], goal: bool) -> Result<String, Failure> {
        let Some(workflow) = (if goal {
            &self.agent.goal
        } else {
            &self.agent.conversation
        }) else {
            return Ok(String::new());
        };

        workflow_of(workflow, goal)
            .pin(&self.packs, &self.agent.capabilities, tools)
            .map(Option::unwrap_or_default)
            .map_err(|error| refused(&self.packs, &self.agent.id, &error))
    }

    /// `village` is whether one is switched on. Its setting belongs to it alone.
    pub fn behavior(
        &self,
        inventory: &[Tool],
        goal: bool,
        village: bool,
    ) -> Result<Behavior, Failure> {
        let tools = names(inventory);
        let conduct = self.conduct(goal);
        Behavior::with_conduct(
            self.owner.clone(),
            self.definition(
                conduct,
                &self.manner(conduct, self.world && village, self.feelings),
            ),
            conduct,
            &tools,
            &self.specialist(&tools, goal)?,
        )
        .map_err(|error| self.invalid(&error))
    }

    pub fn worker(&self, inventory: &[Tool]) -> Result<psys_runtime::Worker, Failure> {
        let available: Vec<_> = names(inventory)
            .into_iter()
            .filter(|t| crate::hands::worker_tool(t))
            .filter(|t| {
                self.agent
                    .tools
                    .as_ref()
                    .is_none_or(|tools| tools.contains(*t))
            })
            .collect();
        let (body, kit_tools) = if let Some(kit) = &self.agent.worker {
            match kit_of(kit)
                .pin(&self.packs, &self.agent.capabilities, &available)
                .map_err(|error| refused(&self.packs, &self.agent.id, &error))?
            {
                Some(body) => (body, Some(kit.tools.clone())),
                // An unavailable kit must never fall back to a broader grant.
                None => (String::new(), Some(Vec::new())),
            }
        } else {
            (String::new(), None)
        };
        // A worker is a pair of hands. The agent's name, character and domain
        // stay with the agent, which answers for the result.
        let fixed = Definition {
            name: "Worker",
            voice: "Report plainly.",
            duties: "Complete only the delegated task.",
            ..self.definition(
                Conduct::Work,
                "Report the checked result of the delegated task to the parent.",
            )
        }
        .compile_with_specialist(&available, &body)
        .map_err(|error| config(&format!("invalid worker instructions: {error}")))?;
        Ok(psys_runtime::Worker { fixed, kit_tools })
    }
}

fn workflow_of(workflow: &Workflow, goal: bool) -> Registration<'_> {
    Registration {
        procedure: if goal {
            Procedure::Goal(&workflow.how, &workflow.what)
        } else {
            Procedure::Conversation(&workflow.how, &workflow.what)
        },
        capability: &workflow.capability,
        tools: &workflow.tools,
        instructions: &workflow.instructions,
    }
}

fn kit_of(kit: &WorkKit) -> Registration<'_> {
    Registration {
        procedure: Procedure::Worker(&kit.kind),
        capability: &kit.capability,
        tools: &kit.tools,
        instructions: &kit.instructions,
    }
}

fn refused(packs: &Packs, agent: &str, error: &MethodError) -> Failure {
    let left_out = match error {
        MethodError::Unknown("kit" | "worker kind without instructions", kind) => {
            crate::packs::left_out(packs, kind)
        }
        _ => None,
    };
    if let Some(why) = left_out {
        return config(&format!("agent {agent}: {why}"));
    }
    config(&match error {
        MethodError::Unknown(..) => format!("agent {agent}: {error}"),
        _ => format!("agent {agent}: invalid Themis procedure"),
    })
}

/// Refuse a tool, method or kit that does not exist. One that exists and is
/// missing in this session only turns its procedure off.
fn check_names(
    packs: &Packs,
    agent: &AgentEntry,
    servers: &std::collections::BTreeMap<String, psys_contract::ToolServer>,
) -> Result<(), Failure> {
    let tools = crate::hands::tools(psys_tools::Access::Full);
    let known: Vec<_> = names(&tools)
        .into_iter()
        .chain(crate::memory::TOOLS)
        .chain([
            psys_kit::status::STATUS,
            psys_kit::guide::GUIDE,
            psys_kit::persona::PERSONA,
            psys_kit::forge::TOOL,
            psys_kit::originals::TOOL,
            psys_kit::browser::TOOL,
            psys_kit::desktop::TOOL,
            psys_kit::scenario::TOOL,
        ])
        .collect();
    if let Some((field, name)) = agent.declared_tools().find(|(_, name)| {
        !name.trim().is_empty() && !known.contains(name) && !crate::external::known(name, servers)
    }) {
        return Err(config(&format!(
            "agent {}: unknown tool {name:?} in {field}, use {}",
            agent.id,
            known.join(", ")
        )));
    }
    // With instructions of its own this worker would start without the kit's text.
    let worker = agent.worker.as_ref();
    if let Some(why) = worker.and_then(|kit| crate::packs::left_out(packs, &kit.kind)) {
        return Err(config(&format!("agent {}: {why}", agent.id)));
    }
    let conversation = agent.conversation.iter().map(|w| workflow_of(w, false));
    let goal = agent.goal.iter().map(|w| workflow_of(w, true));
    for registration in conversation
        .chain(goal)
        .chain(agent.worker.iter().map(kit_of))
    {
        registration
            .check(packs)
            .map_err(|error| refused(packs, &agent.id, &error))?;
    }
    Ok(())
}

fn names(tools: &[Tool]) -> Vec<&str> {
    tools.iter().map(|tool| tool.name.as_str()).collect()
}

pub(crate) fn register(plugs: &mut Plugs, behavior: Behavior, caller: &mut Instructions) {
    plugs.instructing.push(Box::new(behavior));
    // Icarus concatenates contributions verbatim.
    if !caller.fixed.is_empty() {
        caller.fixed.insert(0, '\n');
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cli::Options, hands, index, input};
    use psys_kit::assembly;
    use psys_outlets::outlets::{Cx, OpeningIn};
    use psys_types::{At, Cancel};

    fn companion() -> Product {
        Product::from(None, Preset::Companion).unwrap()
    }

    #[test]
    fn a_declared_core_decides_the_engines_and_parts_of_its_agents() {
        let version = env!("CARGO_PKG_VERSION");
        let head = format!("format: unstable-1\nname: harbor\nmade_for: {version}\n");
        let product = |core: &str, agent: &str| {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir(dir.path().join("agents")).unwrap();
            std::fs::write(dir.path().join("product.yaml"), format!("{head}{core}")).unwrap();
            let agent = format!("name: Mara\n{agent}");
            std::fs::write(dir.path().join("agents/mara.yaml"), agent).unwrap();
            Product::from(Some(dir.path().into()), Preset::Companion).unwrap()
        };
        let plain = product("", "");
        assert!(plain.core.is_none() && !plain.feelings);
        assert_eq!(plain.engines(Some("pieria")).unwrap(), ["pieria"]);

        let memory = product("core: {engines: {required: [atropos]}}\n", "");
        assert_eq!(memory.engines(None).unwrap(), ["moirai"]);
        let parts = memory.parts(false).unwrap();
        assert!(!parts.self_preference_and_growth && !parts.mood_and_closeness);
        assert!(memory.engines(Some("pieria")).is_err());
        let switches = memory.switches().unwrap();
        assert!(switches.adaptation.is_none() && switches.contacts.is_none());
        assert!(memory.check_ins().is_empty());

        let core = "core: {engines: {required: [lachesis]}, behavior: [mood_and_closeness], \
                    rhythm: {check_ins: [{name: morning, every_hours: 24}]}}\n";
        let close = product(core, "");
        let parts = close.parts(true).unwrap();
        assert!(parts.mood_and_closeness && !parts.self_preference_and_growth);
        assert!(close.feelings);
        let switches = close.switches().unwrap();
        assert!(switches.contacts.is_some() && switches.adaptation.is_none());
        // Nobody set a switch, so none is named in a warning.
        assert!(switches.named().is_empty());
        assert_eq!(close.check_ins().len(), 1);
        let rules = core.replace("mood_and_closeness", "rules_and_intervention");
        let rules = product(&rules, "").switches().unwrap();
        assert_eq!(rules.adaptation, Some(CASES));
        // Without a check-in of its own, the same part still keeps promises.
        let kept = "core: {engines: {required: [lachesis]}, behavior: [rules_and_intervention]}\n";
        let kept = product(kept, "").switches().unwrap();
        assert!(!kept.contacts.unwrap().check_ins());
    }

    #[test]
    fn personality_and_first_preferences_are_where_an_agent_starts() {
        let mut agent = companion().agent;
        agent.voice = "Short and warm.".into();
        assert_eq!(start(&agent), "Short and warm.");
        agent.personality = "Curious about tides.".into();
        agent.preferences = [("tests".into(), "few and sharp".into())].into();
        let own = start(&agent);
        for words in [
            "Short and warm.",
            "Curious about tides.",
            "tests: few and sharp",
            "since then comes before",
        ] {
            assert!(own.contains(words), "{own}");
        }
        let mut product = companion();
        product.agent = agent;
        product.voice = own;
        let tools = hands::tools(psys_tools::Access::Confined);
        let fixed = product
            .definition(Conduct::Conversation, "")
            .compile_as(Conduct::Conversation, &names(&tools), "")
            .unwrap();
        assert!(fixed.contains("Curious about tides."), "{fixed}");
        // A worker is a pair of hands and has no character.
        assert!(!product.worker(&tools).unwrap().fixed.contains("tides"));
    }

    async fn opening(options: &Options, folder: &str) -> Instructions {
        let mut caller = input::instructions(options, "", folder);
        let mut plugs = Plugs::default();
        let input = OpeningIn {
            owner: index::owner(),
            session: "test".into(),
        };
        if options.instructions.is_none() {
            let product = companion();
            let behavior = product
                .behavior(&hands::tools(psys_tools::Access::Confined), false, true)
                .unwrap();
            register(&mut plugs, behavior, &mut caller);
        }
        let cx = Cx {
            utc_offset_min: None,
            now: At(1),
            deadline: At(100),
            cancel: Cancel::default(),
        };
        let mut result = Instructions::default();
        for plug in assembly::assemble(plugs, caller, vec![]).instructing {
            let part = plug.at(&input, &cx).await.unwrap();
            result.fixed.push_str(&part.fixed);
            result.session.push_str(&part.session);
        }
        result
    }

    #[tokio::test]
    async fn folders_share_the_front_and_keep_their_own_tail() {
        let options = Options::default();
        let first = opening(&options, "/one").await;
        let second = opening(&options, "/two").await;
        assert!(first.fixed.contains("You are Moirai."));
        assert_eq!(first.fixed, second.fixed);
        assert_eq!(first.session, "Working directory: /one");
        assert_eq!(second.session, "Working directory: /two");
    }

    #[tokio::test]
    async fn ordered_additions_follow_the_default_or_an_exact_replacement() {
        let mut options = Options {
            append_instructions: vec!["one".into(), " two\n".into()],
            ..Options::default()
        };
        let front = opening(&options, "/work").await;
        assert!(front.fixed.ends_with("\none\n two\n"));
        options.instructions = Some("custom".into());
        let replaced = opening(&options, "/work").await;
        assert_eq!(replaced.fixed, "custom\none\n two\n");
        assert_eq!(replaced.session, front.session);
    }

    /// Beside a Korean copula the name lost its last syllable, so it has to
    /// stand alone in quotes.
    #[tokio::test]
    async fn the_bundled_agent_states_its_korean_name_on_its_own() {
        let fixed = opening(&Options::default(), "/work").await.fixed;
        assert!(fixed.contains("You are Moirai."));
        assert!(
            fixed.contains("Your Korean name is '모이라이' (Moirai)."),
            "{fixed}"
        );
        assert_eq!(fixed.matches("모이라").count(), 1, "{fixed}");
    }

    #[test]
    fn setting_and_mood_stay_short_and_yield_to_the_person() {
        let mut product = companion();
        for (world, feelings) in [(true, true), (true, false), (false, true)] {
            let method = product.manner(Conduct::Work, world, feelings);
            assert_eq!(method.matches(PRIORITY).count(), 1);
            // The priority is read before the setting it limits.
            let courtyard = method.find("Seven doors");
            assert_eq!(courtyard.is_some(), world);
            assert!(courtyard.is_none_or(|at| method.find(PRIORITY).unwrap() < at));
        }
        // Without a background there is nothing to put second.
        assert_eq!(product.manner(Conduct::Work, false, false), DELIVERY);
        // The previous text took 1,058 bytes.
        let background = product.manner(Conduct::Work, true, true).len() - DELIVERY.len();
        assert!(background < 850, "{background} bytes");

        // A world without a setting adds no words.
        product.setting = None;
        assert_eq!(product.manner(Conduct::Work, true, false), DELIVERY);
    }

    #[test]
    fn the_default_preset_is_a_coding_agent_without_a_story() {
        let product = Product::from(None, Preset::Coding).unwrap();
        assert!(!product.world && !product.feelings);
        assert_eq!(product.approvals, Approvals::Workspace);
        // Both presets keep the journals and memories of earlier releases.
        assert_eq!(product.owner, index::owner());
        assert_eq!(companion().owner, index::owner());
        assert_eq!(companion().approvals, Approvals::Every);
        let tools = hands::tools(psys_tools::Access::Confined);
        for goal in [false, true] {
            let work = product.specialist(&names(&tools), goal).unwrap();
            assert!(work.contains("# Working with code"), "{work}");
        }
        let words = Preset::Coding.files().iter().map(|(_, text)| *text);
        let words = words.collect::<String>()
            + &product.manner(Conduct::Work, product.world, product.feelings);
        for story in [
            "Moirai",
            "모이라이",
            "Courtyard",
            "courtyard",
            "feelings",
            "Seven doors",
        ] {
            assert!(!words.contains(story), "{story}");
        }
    }

    #[test]
    fn the_coding_opening_is_short_and_asks_for_no_permission_it_does_not_need() {
        let product = Product::from(None, Preset::Coding).unwrap();
        let tools = hands::tools(psys_tools::Access::Full);
        let names = names(&tools);
        // They took 4,813 and 5,110 characters before the repeats went.
        for (goal, most) in [(false, 3_610), (true, 4_000)] {
            let conduct = product.conduct(goal);
            let fixed = product
                .definition(conduct, &product.manner(conduct, false, false))
                .compile_as(conduct, &names, &product.specialist(&names, goal).unwrap())
                .unwrap();
            let size = fixed.chars().count();
            assert!(size <= most, "{size} of {most}: {fixed}");
            // Work outside the folder and pushes run without a question (0010).
            assert!(fixed.contains("also outside the folder"), "{fixed}");
            for stale in [
                "asking first",
                "none unless stated",
                "current project folder",
            ] {
                assert!(!fixed.contains(stale), "{stale}: {fixed}");
            }
        }
    }

    #[test]
    fn a_declared_conduct_wins_and_a_goal_is_still_work() {
        let coding = Product::from(None, Preset::Coding).unwrap();
        let mut product = companion();
        for product in [&coding, &product] {
            assert_eq!(product.conduct(true), Conduct::Work);
        }
        assert_eq!(coding.conduct(false), Conduct::Work);
        // The companion can code when asked to and otherwise talks.
        assert!(!product.agent.capabilities.is_empty());
        assert_eq!(product.conduct(false), Conduct::Conversation);
        let tools = hands::tools(psys_tools::Access::Confined);
        let goal = product.specialist(&names(&tools), true).unwrap();
        assert!(goal.contains("# Working with code"));
        // A product that declares nothing keeps the earlier reading.
        product.agent.conduct = None;
        assert_eq!(product.conduct(false), Conduct::Work);
        product.agent.capabilities.clear();
        product.agent.goal = None;
        assert_eq!(product.conduct(true), Conduct::Conversation);
        product.agent.conduct = Some(Declared::Work);
        assert_eq!(product.conduct(false), Conduct::Work);
    }

    #[test]
    fn a_saved_conversation_or_goal_is_recognized_by_its_own_agent_only() {
        let tools = hands::tools(psys_tools::Access::Confined);
        let (coding, talking) = (Product::from(None, Preset::Coding).unwrap(), companion());
        for goal in [false, true] {
            let fixed = |product: &Product| {
                let conduct = product.conduct(goal);
                product
                    .definition(conduct, &product.manner(conduct, true, true))
                    .compile_as(conduct, &names(&tools), "")
                    .unwrap()
            };
            assert!(talking.introduced(&fixed(&talking)));
            assert!(coding.introduced(&fixed(&coding)));
            assert!(!coding.introduced(&fixed(&talking)));
            assert!(!talking.introduced(&fixed(&coding)));
        }
    }

    #[test]
    fn a_coding_conversation_keeps_its_approvals_after_a_tool_changed() {
        let product = Product::from(None, Preset::Coding).unwrap();
        let key = psys_types::SessionKey {
            owner: psys_types::Owner::new("a", "b", "c").unwrap(),
            name: "old".into(),
        };
        let psys_types::Entry::Opened(mut opening) = crate::live::talks::opening(&key) else {
            panic!("expected an opening");
        };
        opening.fixed = "Work on this.".into();
        for (reach, own) in [
            (hands::Reach::Workspace, true),
            (hands::Reach::Confined, false),
            (hands::Reach::Full, false),
        ] {
            opening.tools = reach.tools();
            assert_eq!(product.opened(&opening), own, "{reach:?}");
            // An older release described the same shell without this argument.
            for tool in opening.tools.iter_mut().filter(|t| t.name == "shell") {
                let mut schema: serde_json::Value = serde_json::from_str(&tool.schema.0).unwrap();
                let properties = schema["properties"].as_object_mut().unwrap();
                properties.remove("background").unwrap();
                tool.schema = psys_types::Json(schema.to_string());
                tool.about = tool
                    .about
                    .replace(" Input is empty, so pass flags that answer prompts.", "");
            }
            assert_eq!(product.opened(&opening), own, "{reach:?}");
        }
    }

    #[test]
    fn unknown_tools_and_methods_are_named_and_known_ones_pass() {
        let agent = companion().agent;
        let coding = crate::packs::choose(&["coding".into()]).unwrap();
        check_names(&coding, &agent, &Default::default()).unwrap();
        let refused = |change: fn(&mut AgentEntry)| {
            let mut agent = agent.clone();
            change(&mut agent);
            check_names(&coding, &agent, &Default::default())
                .unwrap_err()
                .1
        };
        let tool = refused(|a| a.tools = Some(["read", "shel"].map(Into::into).into()));
        assert!(
            tool.contains("agent core: unknown tool \"shel\" in tools"),
            "{tool}"
        );
        let tool = refused(|a| a.goal.as_mut().unwrap().tools.push("browze".into()));
        assert!(tool.contains("\"browze\" in goal.tools"), "{tool}");
        let method = refused(|a| a.goal.as_mut().unwrap().how = "wrok-on".into());
        assert_eq!(method, "agent core: unknown workflow method \"wrok-on\"");
        let mut agent = agent;
        agent.tools = Some(
            ["delegate", "remember", "web_search"]
                .map(Into::into)
                .into(),
        );
        check_names(&coding, &agent, &Default::default()).unwrap();

        // The same agent in a product that left the pack out.
        let none = Packs::default();
        let why = |agent: &AgentEntry| {
            let error = check_names(&none, agent, &Default::default());
            error.unwrap_err().1
        };
        let text = "agent core: the kit \"code\" is in the pack \"coding\". \
                    Add coding to packs in product.yaml";
        assert_eq!(why(&agent), text);
        // Its own instructions must not stand in for the missing text.
        agent.goal = None;
        check_names(&none, &agent, &Default::default()).unwrap();
        agent.worker = Some(WorkKit {
            kind: "code".into(),
            capability: "coding".into(),
            tools: vec!["read".into()],
            instructions: "Be quick.".into(),
        });
        assert_eq!(why(&agent), text);
    }

    #[test]
    fn the_coding_agent_keeps_its_own_name_and_voice_from_workers() {
        let product = Product::from(None, Preset::Coding).unwrap();
        let tools = hands::tools(psys_tools::Access::Confined);
        let agent = product
            .definition(Conduct::Work, &product.manner(Conduct::Work, false, false))
            .compile_as(product.conduct(false), &names(&tools), "")
            .unwrap();
        let worker = product.worker(&tools).unwrap().fixed;
        assert!(
            agent.contains("You are Psyche, a Psyche Core agent."),
            "{agent}"
        );
        for words in [
            "Your Korean name is '\u{d504}\u{c2dc}\u{cf00}' (Psyche).",
            "Stay calm, cool and exact.",
        ] {
            assert!(agent.contains(words), "{agent}");
            assert!(!worker.contains(words), "{worker}");
        }
        assert!(worker.contains("Report plainly."), "{worker}");
    }
}
