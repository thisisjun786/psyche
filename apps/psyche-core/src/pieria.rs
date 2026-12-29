// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One checked product per invocation, including offline session operations.
use crate::{cli::Exit, program::Failure};
use psyche_behavior::{Behavior, Conduct, Definition};
use psyche_contract::{AgentEntry, Contract, Feature, Setting};
use psyche_method::start::{Procedure, Registration};
use psyche_outlets::outlets::Plugs;
use psyche_types::{Instructions, Owner, Tool};
use sha2::{Digest, Sha256};
use std::{env, fs, path::Path};

pub(crate) mod contacts;
pub(crate) mod evidence;
mod log;
pub(crate) mod questions;
pub(crate) mod rules;

/// Switches of the trusted launcher. Everything here is off without them.
pub(crate) struct Switches {
    /// Separate cases before a correction can be proposed as a rule.
    pub adaptation: Option<usize>,
    pub contacts: Option<contacts::Policy>,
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
        let adaptation = text("PSYCHE_ADAPTATION")?
            .map(|n| n.parse().ok().filter(|n| *n >= 2))
            .map(|n| n.ok_or_else(|| config("PSYCHE_ADAPTATION must be off or at least 2")))
            .transpose()?;
        let contacts = text("PSYCHE_CONTACTS")?
            .map(|raw| {
                contacts::Policy::parse(&raw)
                    .ok_or_else(|| config("invalid PSYCHE_CONTACTS policy"))
            })
            .transpose()?;
        let decisions = match text("PSYCHE_DECISIONS")?.as_deref() {
            None => false,
            Some("on") => true,
            Some(_) => return Err(config("PSYCHE_DECISIONS must be on or off")),
        };
        Ok(Self {
            adaptation,
            contacts,
            decisions,
        })
    }

    /// The switches that are set and need the engine.
    pub fn named(&self) -> Vec<&'static str> {
        [
            ("PSYCHE_ADAPTATION", self.adaptation.is_some()),
            ("PSYCHE_CONTACTS", self.contacts.is_some()),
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
                "Corrections need the pieria engine. Add pieria to --engines or PSYCHE_ENGINES.",
                "Corrections are off. Set PSYCHE_ADAPTATION.",
            ),
            contacts: why(
                self.contacts.is_some(),
                "Contacts need the pieria engine. Add pieria to --engines or PSYCHE_ENGINES.",
                "Contacts are off. Set PSYCHE_CONTACTS.",
            ),
            decisions: why(
                self.decisions,
                "Open decisions need the pieria engine. Add pieria to --engines or PSYCHE_ENGINES.",
                "Open decisions are off. Set PSYCHE_DECISIONS=on.",
            ),
        }
    }
}

/// Which calls wait for the person. The launcher decides, never the product.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Approvals {
    /// Every write, command and delegation.
    Every,
    /// Only calls that cross the edge of the working folder.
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
    pub world: bool,
    pub feelings: bool,
    approvals: Approvals,
    /// The launcher named the approvals.
    chosen: bool,
    /// The bundled coding agent.
    coding: bool,
    name: String,
    rules: String,
    setting: Option<Setting>,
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
        let selected = env::var_os("PSYCHE_AGENT");
        let agent = contract
            .agents
            .into_iter()
            .find(|a| selected.as_ref().is_none_or(|id| id == a.id.as_str()))
            .ok_or_else(|| config("no agent in product or unknown PSYCHE_AGENT"))?;
        // Preserve the original local journal namespace. External product
        // names cannot contain ':' in a Pieria definition.
        let product = match external {
            None => "psyche",
            Some(_) if contract.name == "psyche" => "external:psyche",
            Some(_) => &contract.name,
        };
        let owner = Owner::new(product, "local", &agent.id)
            .ok_or_else(|| config("invalid product or agent identifier"))?;
        let world = enabled("PSYCHE_WORLD")? && contract.features.contains(&Feature::World);
        let feelings =
            enabled("PSYCHE_FEELINGS")? && contract.features.contains(&Feature::Feelings);
        let product = Self {
            owner,
            agent,
            world,
            feelings,
            approvals,
            chosen,
            coding,
            name: contract.name,
            rules: contract.texts.every_agent.unwrap_or_default(),
            setting: contract.world,
        };
        // Offline commands and work records share the same owner. Validate
        // the selection even when no session plug will be installed.
        let tools = crate::hands::tools(psyche_tools::Access::Confined);
        product
            .definition(product.conduct(), &product.manner(world, feelings))
            .compile_as(product.conduct(), &names(&tools), "")
            .map_err(|error| product.invalid(&error))?;
        Ok(product)
    }

    /// Whether this product's agent opened the conversation. Both presets
    /// share one owner. Without instructions only the tools tell them apart.
    pub fn opened(&self, opening: &psyche_types::Opening) -> bool {
        let agent = self.definition(self.conduct(), "");
        let own = format!("You are {}, a {} agent.", agent.name, agent.product);
        let workspace = crate::hands::Reach::Workspace.tools();
        opening.fixed.contains(&own)
            || (self.coding
                && !opening.fixed.contains("You are ")
                && opening
                    .tools
                    .iter()
                    .any(|tool| tool.name == "shell" && workspace.contains(tool)))
    }

    /// The approvals for a conversation, new or saved. One that another agent
    /// opened keeps asking unless the launcher chose otherwise.
    pub fn approvals_for(&self, items: &[psyche_types::Item]) -> Approvals {
        match items.first().map(|item| &item.event) {
            Some(psyche_types::Entry::Opened(opening)) if !self.chosen && !self.opened(opening) => {
                Approvals::Every
            }
            _ => self.approvals,
        }
    }

    fn invalid(&self, error: &psyche_behavior::Invalid) -> Failure {
        config(&format!(
            "invalid Pieria definition of agent {}: {error}",
            self.agent.id
        ))
    }

    /// Work rules belong to an agent whose product gives it work. Any other
    /// agent is a character to talk with, and its own voice leads.
    fn conduct(&self) -> Conduct {
        let agent = &self.agent;
        if agent.capabilities.is_empty()
            && agent.conversation.is_none()
            && agent.goal.is_none()
            && agent.worker.is_none()
        {
            Conduct::Conversation
        } else {
            Conduct::Work
        }
    }

    /// The method for a new session. A character has no result to deliver.
    fn manner(&self, world: bool, feelings: bool) -> String {
        let method = self.method(world, feelings);
        match self.conduct() {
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

    /// The method as sessions saved it before the priority line existed.
    fn legacy_method(&self, world: bool, feelings: bool) -> String {
        self.method(world, feelings).replacen(PRIORITY, "", 1)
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
            voice: default(
                &self.agent.voice,
                "Answer clearly in the person's language.",
            ),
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

        let registration = Registration {
            procedure: if goal {
                Procedure::Goal(&workflow.how, &workflow.what)
            } else {
                Procedure::Conversation(&workflow.how, &workflow.what)
            },
            capability: &workflow.capability,
            tools: &workflow.tools,
            instructions: &workflow.instructions,
        };
        registration
            .pin(&self.agent.capabilities, tools)
            .map(Option::unwrap_or_default)
            .map_err(|_| config("invalid Larnax workflow"))
    }

    pub fn behavior(&self, inventory: &[Tool], goal: bool) -> Result<Behavior, Failure> {
        let tools = names(inventory);
        Behavior::with_conduct(
            self.owner.clone(),
            self.definition(self.conduct(), &self.manner(self.world, self.feelings)),
            self.conduct(),
            &tools,
            &self.specialist(&tools, goal)?,
        )
        .map_err(|error| self.invalid(&error))
    }

    pub fn worker(&self, inventory: &[Tool]) -> Result<psyche_runtime::Worker, Failure> {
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
            let registration = Registration {
                procedure: Procedure::Worker(&kit.kind),
                capability: &kit.capability,
                tools: &kit.tools,
                instructions: &kit.instructions,
            };
            match registration
                .pin(&self.agent.capabilities, &available)
                .map_err(|_| config("invalid Larnax worker kit"))?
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
        Ok(psyche_runtime::Worker { fixed, kit_tools })
    }

    /// Only compare the complete addition. Never re-select a procedure on resume.
    pub fn matches_legacy_additions(&self, saved: &str, additions: &str) -> bool {
        let Some(prefix) = saved
            .strip_suffix(additions)
            .and_then(|s| s.strip_suffix('\n'))
        else {
            return false;
        };
        // Earlier releases did not separate additions from the bundled preset.
        matches!(
            base16ct::lower::encode_string(&Sha256::digest(prefix)).as_str(),
            "19ee202d90764b0c1a500898165f1e38f2784dd36b37736ff6b707cdbe41c906"
                    | "978b9b136ad95a7dbf755ff04729ba283a97ef4af0e1d83ca16d862032e11acd"
                    // Five-door Courtyard with feelings on or off.
                    | "c37018ff645b821d795b94cca84e5df24233f5dc5b53d5009360238b9be62af3"
                    | "530490c9d31137b8c1c688a120475de55c69a006458be2ea5902be445a9f62c9"
                    // Last six-line floor, with all combinations of world and feelings.
                    | "57429ccbd0a1346b93914ef6a9ee58b67c785cbe1bf5dc5d882f2e0239645fe7"
                    | "d43c262c7f908700ed9e3303e3a957f4cd17f2965cc40844e590f4e77b955167"
                    | "7c0bd6a749aea68f40eb8dfca703352e079e4f21a758852fd9662f96a92849c1"
                    | "fc751be26734a8758cb1bc8e1368e330991edd95636b463249e403b129075845"
        ) || self.legacy_product(prefix)
    }

    // Match the complete earlier external definition, including an embedded
    // common block, without using that text to assemble any new session.
    fn legacy_product(&self, prefix: &str) -> bool {
        const OLD_FLOOR_BYTES: usize = 602;
        let rules = self.rules.trim();
        let (before, after) = rules.split_once("{{shared}}").unwrap_or(("", rules));
        let Some((old, rest)) = prefix
            .strip_prefix(before)
            .and_then(|s| s.split_at_checked(OLD_FLOOR_BYTES))
        else {
            return false;
        };
        if base16ct::lower::encode_string(&Sha256::digest(old))
            != "1162564f49383abfded5039ba43ca112823990bc84c0ae203fd57fd875f5685f"
        {
            return false;
        }
        let separator = if !rules.is_empty() && !rules.contains("{{shared}}") {
            "\n\n"
        } else {
            ""
        };
        [(true, true), (true, false), (false, true), (false, false)]
            .into_iter()
            .any(|(world, feelings)| {
                let method = self.legacy_method(world, feelings).replacen(
                    "Distinguish preparing a result",
                    "Work within the available tools and permissions. Distinguish creating a file",
                    1,
                );
                let d = self.definition(Conduct::Work, &method);
                rest == format!(
                    "{separator}{after}\n\nYou are {}, a {} agent.\nYour domain: {}\n\n{}\n{}",
                    d.name,
                    d.product,
                    d.duties.trim(),
                    d.voice.trim(),
                    method.trim()
                )
            })
    }
}

/// The number of the message being answered. The host records a repeated note
/// once, which leaves it behind as the conversation goes on. A reminder that
/// must stand beside each message names the one it is for.
fn message_number(
    db: &psyche_record::Sessions,
    key: &psyche_types::SessionKey,
) -> Result<usize, String> {
    let entries = db
        .entries(key)
        .map_err(|e| format!("cannot read this conversation: {e:?}"))?;
    let words = |item: &&psyche_types::Item| matches!(item.event, psyche_types::Entry::Words(_));
    Ok(entries.items.iter().filter(words).count())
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
    use psyche_kit::assembly;
    use psyche_outlets::outlets::{Cx, OpeningIn};
    use psyche_types::{At, Cancel};

    fn companion() -> Product {
        Product::from(None, Preset::Companion).unwrap()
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
                .behavior(&hands::tools(psyche_tools::Access::Confined), false)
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
        assert!(first.fixed.contains("You are Moirai, a Psyche agent."));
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
        let product = companion();
        let front = opening(&options, "/work").await;
        assert!(front.fixed.ends_with("\none\n two\n"));
        options.instructions = Some("custom".into());
        let replaced = opening(&options, "/work").await;
        assert_eq!(replaced.fixed, "custom\none\n two\n");
        assert_eq!(replaced.session, front.session);
        assert!(!product.matches_legacy_additions(&replaced.fixed, "one\n two\n"));
    }

    #[test]
    fn additions_to_an_earlier_default_are_recognized() {
        let product = companion();
        // A session from before contract loading. No legacy definition is
        // available for opening a new conversation.
        let saved = include_str!("../tests/fixtures/previous-opening.txt")
            .trim_end()
            .to_owned()
            + "\none";
        assert!(product.matches_legacy_additions(&saved, "one"));
        assert!(!product.matches_legacy_additions(&saved, "two"));
    }

    #[test]
    fn legacy_external_additions_must_match_in_full() {
        let mut product = companion();
        product.rules = "Chart tides.{{shared}}Be precise.".into();
        product.name = "Harbor".into();
        product.agent.name = "Mara".into();
        product.agent.voice = "Be brief.".into();
        product.agent.specialty = "Sailing".into();
        let old = include_str!("../tests/fixtures/previous-opening.txt")
            .split_once("\n\n")
            .unwrap()
            .0;
        let saved = format!(
            "Chart tides.{old}Be precise.\n\nYou are Mara, a Harbor agent.\nYour domain: Sailing\n\nBe brief.\nWork within the available tools and permissions. Distinguish creating a file from confirming its delivery.\nMetric\n\n# Additional instructions\nUnits"
        );
        assert!(
            product.matches_legacy_additions(&saved, "Metric\n\n# Additional instructions\nUnits")
        );
        assert!(!product.matches_legacy_additions(&saved, "Units"));
    }

    /// Beside a Korean copula the name lost its last syllable, so it has to
    /// stand alone in quotes.
    #[tokio::test]
    async fn the_bundled_agent_states_its_korean_name_on_its_own() {
        let fixed = opening(&Options::default(), "/work").await.fixed;
        assert!(fixed.contains("You are Moirai, a Psyche agent."));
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
            let method = product.manner(world, feelings);
            assert_eq!(method.matches(PRIORITY).count(), 1);
            // The priority is read before the setting it limits.
            let courtyard = method.find("Seven doors");
            assert_eq!(courtyard.is_some(), world);
            assert!(courtyard.is_none_or(|at| method.find(PRIORITY).unwrap() < at));
        }
        // Without a background there is nothing to put second.
        assert_eq!(product.manner(false, false), DELIVERY);
        // The previous text took 1,058 bytes.
        let background = product.manner(true, true).len() - DELIVERY.len();
        assert!(background < 850, "{background} bytes");

        // A world without a setting adds no words.
        product.setting = None;
        assert_eq!(product.manner(true, false), DELIVERY);
    }

    #[test]
    fn an_earlier_external_product_matches_with_its_setting_and_feelings() {
        let mut product = companion();
        product.rules = "Chart tides.{{shared}}".into();
        product.name = "Harbor".into();
        product.agent.name = "Mara".into();
        product.agent.voice = "Be brief.".into();
        product.agent.specialty = "Sailing".into();
        product.setting = Some(Setting {
            setting: "A small harbor.".into(),
            places: vec!["the net loft".into()],
        });
        let old = include_str!("../tests/fixtures/previous-opening.txt")
            .split_once("\n\n")
            .unwrap()
            .0;
        let saved = format!(
            "Chart tides.{old}\n\nYou are Mara, a Harbor agent.\nYour domain: Sailing\n\nBe brief.\nWork within the available tools and permissions. Distinguish creating a file from confirming its delivery.\nLet your own perspective and feelings show quietly when relevant. Never claim to remember an experience without a source.\n\nA small harbor.\n- the net loft\nMetric"
        );
        assert!(product.matches_legacy_additions(&saved, "Metric"));
        assert!(!product.matches_legacy_additions(&saved, "Imperial"));
    }

    #[test]
    fn additions_to_the_previous_product_still_match() {
        let mut product = companion();
        // Those sessions saved the name inside the sentence.
        product.agent.specialty = product
            .agent
            .specialty
            .replace("Your Korean name is '모이라이' (Moirai). ", "")
            .replace("실행하는 동반자다.", "실행하는 동반자 모이라이다.");
        product.setting = Some(Setting {
            setting: include_str!("../tests/fixtures/previous-setting.txt")
                .trim_end()
                .into(),
            places: vec![],
        });
        let previous = include_str!("../tests/fixtures/previous-opening.txt")
            .split_once("\n\n")
            .unwrap()
            .0;
        for world in [true, false] {
            for feelings in [true, false] {
                // The last door as those sessions saved it.
                let method = product
                    .legacy_method(world, feelings)
                    .replace(
                        "Distinguish preparing a result",
                        "Work within the available tools and permissions. Distinguish creating a file",
                    )
                    .replace(
                        "where a call takes the route the core chose, by default an external gateway",
                        "the planned route to model providers. This build uses an external gateway.",
                    );
                let old_rules = product.rules.split_once("In a group,").unwrap().0.trim();
                let saved = format!(
                    "{previous}\n\n{old_rules}\n\nYou are Moirai, a Psyche agent.\nYour domain: {}\n\n{}\n{method}\nMetric",
                    product.agent.specialty, product.agent.voice
                );
                assert!(product.matches_legacy_additions(&saved, "Metric"));
                assert!(!product.matches_legacy_additions(&saved, "Imperial"));
                if world {
                    let five = saved
                        .split_once("\n- The Studio (Pieria)")
                        .unwrap()
                        .0
                        .replace("Seven doors", "Five doors")
                        + "\nMetric";
                    assert!(product.matches_legacy_additions(&five, "Metric"));
                }
            }
        }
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
        let tools = hands::tools(psyche_tools::Access::Confined);
        for goal in [false, true] {
            let work = product.specialist(&names(&tools), goal).unwrap();
            assert!(work.contains("# Working with code"), "{work}");
        }
        let words = Preset::Coding.files().iter().map(|(_, text)| *text);
        let words = words.collect::<String>() + &product.manner(product.world, product.feelings);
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
}
