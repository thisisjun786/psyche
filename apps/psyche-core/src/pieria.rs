// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One checked product per invocation, including offline session operations.
use crate::{cli::Exit, program::Failure};
use psyche_behavior::{Behavior, Definition};
use psyche_contract::{AgentEntry, Contract, Feature, Setting};
use psyche_outlets::outlets::Plugs;
use psyche_types::{Instructions, Owner, Tool};
use sha2::{Digest, Sha256};
use std::{env, fs, path::Path};

pub(crate) struct Product {
    pub owner: Owner,
    pub agent: AgentEntry,
    pub world: bool,
    name: String,
    rules: String,
    setting: Option<Setting>,
    feelings: bool,
}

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

// A copied binary need not have the checkout beside it. Materialize its
// packaged files privately, then let the public folder reader do all parsing.
fn preset() -> std::io::Result<tempfile::TempDir> {
    let dir = tempfile::tempdir()?;
    fs::create_dir(dir.path().join("agents"))?;
    fs::create_dir(dir.path().join("texts"))?;
    for (name, text) in [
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
    ] {
        fs::write(dir.path().join(name), text)?;
    }
    Ok(dir)
}

impl Product {
    pub fn load() -> Result<Self, Failure> {
        let external = env::var_os("PSYCHE_PRODUCT");
        let bundled;
        let folder = match &external {
            Some(path) => Path::new(path),
            None => {
                bundled = preset().map_err(|_| config("cannot unpack the bundled product"))?;
                bundled.path()
            }
        };
        let version = env!("CARGO_PKG_VERSION").parse().expect("Cargo version");
        let contract = Contract::read(folder, &version)
            .map_err(|_| config("invalid product contract or incompatible made_for version"))?;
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
            name: contract.name,
            rules: contract.texts.every_agent.unwrap_or_default(),
            setting: contract.world,
            feelings,
        };
        // Offline commands and work records share the same owner. Validate
        // the selection even when no session plug will be installed.
        product.behavior(&crate::hands::tools())?;
        Ok(product)
    }

    fn method(&self, world: bool, feelings: bool) -> String {
        let mut method = String::from(
            "Work within the available tools and permissions. Distinguish creating a file from confirming its delivery.",
        );
        if feelings {
            method.push_str("\nLet your own perspective and feelings show quietly when relevant. Never claim to remember an experience without a source.");
        }
        if world && let Some(setting) = &self.setting {
            method.push_str("\n\n");
            method.push_str(&setting.setting);
            for place in &setting.places {
                method.push_str("\n- ");
                method.push_str(place);
            }
        }
        method
    }

    fn definition<'a>(&'a self, method: &'a str) -> Definition<'a> {
        fn default<'a>(text: &'a str, fallback: &'a str) -> &'a str {
            if text.trim().is_empty() {
                fallback
            } else {
                text
            }
        }
        Definition {
            product: &self.name,
            name: &self.agent.name,
            rules: &self.rules,
            voice: default(
                &self.agent.voice,
                "Answer clearly in the person's language.",
            ),
            duties: default(&self.agent.specialty, "Help the person with their request."),
            method,
            needs: &["read"],
        }
    }

    pub fn behavior(&self, tools: &[Tool]) -> Result<Behavior, Failure> {
        Behavior::new(
            self.owner.clone(),
            self.definition(&self.method(self.world, self.feelings)),
            &names(tools),
        )
        .map_err(|_| config("invalid Pieria definition or missing tool"))
    }

    /// Repeating additions is allowed only after the exact product prefix
    /// or a historical fixed prefix. Never reapply an old prefix.
    pub fn matches_additions(&self, saved: &str, tools: &[Tool], additions: &str) -> bool {
        let Some(prefix) = saved
            .strip_suffix(additions)
            .and_then(|s| s.strip_suffix('\n'))
        else {
            return false;
        };
        // A saved session keeps its own features, even after a switch
        // changes. Compare whole possible prefixes, never an arbitrary suffix.
        let tools = names(tools);
        [(true, true), (true, false), (false, true), (false, false)]
            .into_iter()
            .any(|(world, feelings)| {
                self.definition(&self.method(world, feelings))
                    .compile(&tools)
                    .is_ok_and(|fixed| prefix == fixed)
            })
            || matches!(
                base16ct::lower::encode_string(&Sha256::digest(prefix)).as_str(),
                "19ee202d90764b0c1a500898165f1e38f2784dd36b37736ff6b707cdbe41c906"
                    | "978b9b136ad95a7dbf755ff04729ba283a97ef4af0e1d83ca16d862032e11acd"
                    // Five-door Courtyard with feelings on or off.
                    | "c37018ff645b821d795b94cca84e5df24233f5dc5b53d5009360238b9be62af3"
                    | "530490c9d31137b8c1c688a120475de55c69a006458be2ea5902be445a9f62c9"
            )
    }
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
    use crate::{assembly, cli::Options, hands, index, input};
    use psyche_outlets::outlets::{Cx, OpeningIn};
    use psyche_types::{At, Cancel};

    async fn opening(options: &Options, folder: &str) -> Instructions {
        let mut caller = input::instructions(options, "", folder);
        let mut plugs = Plugs::default();
        let input = OpeningIn {
            owner: index::owner(),
            session: "test".into(),
        };
        if options.instructions.is_none() {
            let product = Product::load().unwrap();
            let behavior = product.behavior(&hands::tools()).unwrap();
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
        let product = Product::load().unwrap();
        let tools = hands::tools();
        let front = opening(&options, "/work").await;
        assert!(product.matches_additions(&front.fixed, &tools, "one\n two\n"));
        assert!(!product.matches_additions(&front.fixed, &tools, " two\n"));
        options.instructions = Some("custom".into());
        let replaced = opening(&options, "/work").await;
        assert_eq!(replaced.fixed, "custom\none\n two\n");
        assert_eq!(replaced.session, front.session);
        assert!(!product.matches_additions(&replaced.fixed, &tools, "one\n two\n"));
    }

    #[test]
    fn additions_to_an_earlier_default_are_recognized() {
        let product = Product::load().unwrap();
        let tools = hands::tools();
        // A session from before contract loading. No legacy definition is
        // available for opening a new conversation.
        let saved = include_str!("../tests/fixtures/previous-opening.txt")
            .trim_end()
            .to_owned()
            + "\none";
        assert!(product.matches_additions(&saved, &tools, "one"));
        assert!(!product.matches_additions(&saved, &tools, "two"));
    }

    #[test]
    fn additions_to_the_five_door_courtyard_still_match() {
        let product = Product::load().unwrap();
        let tools = hands::tools();
        for feelings in [true, false] {
            let method = product.method(true, feelings);
            let old = method
                .split_once("\n- The Studio (Pieria)")
                .unwrap()
                .0
                .replace("Seven doors", "Five doors");
            let saved = product.definition(&old).compile(&names(&tools)).unwrap() + "\nMetric";
            assert!(product.matches_additions(&saved, &tools, "Metric"));
            assert!(!product.matches_additions(&saved, &tools, "Imperial"));
        }
    }

    #[test]
    fn missing_required_tool_is_rejected_before_registration() {
        assert!(Product::load().unwrap().behavior(&[]).is_err());
    }
}
