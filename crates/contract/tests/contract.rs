// SPDX-License-Identifier: AGPL-3.0-only
//! Reading a product's contract, through the files a product writes.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use psys_contract::{Conduct, Contract, Feature, Feedback, Unreadable};
use semver::Version;

/// A folder of its own for one test, removed with the value.
struct Folder(PathBuf);

impl Folder {
    fn new(files: &[(&str, &str)]) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("contract-{}-{next}", std::process::id()));
        for (file, text) in files {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        Self(root)
    }

    fn read(&self) -> Result<Contract, Unreadable> {
        Contract::read(&self.0, &running("0.1.0-alpha.2"))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const PRODUCT: &str = "format: unstable-1\nname: Harbor\nmade_for: 0.1.0-alpha.2\n";

fn running(version: &str) -> Version {
    version.parse().unwrap()
}

/// The files the refusal names, and its text.
fn refused(files: &[(&str, &str)]) -> (Vec<String>, String) {
    let refused = Folder::new(files).read().unwrap_err();
    let named = refused.0.iter().map(|fault| fault.file.clone()).collect();
    (named, refused.to_string())
}

#[test]
fn reads_every_part_of_the_example() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("example");
    let contract = Contract::read(&folder, &running(env!("CARGO_PKG_VERSION"))).unwrap();
    assert_eq!(contract.name, "Harbor");
    assert!(contract.schemas.is_empty());
    assert!(contract.features.contains(&Feature::World));
    let [mara, oskar] = &contract.agents[..] else {
        panic!("two agents: {:?}", contract.agents)
    };
    assert_eq!((mara.id.as_str(), oskar.id.as_str()), ("mara", "oskar"));
    assert_eq!(contract.world.unwrap().places.len(), 3);
    let instructions = contract.texts.every_agent.unwrap();
    assert!(instructions.contains("one town"));
    assert!(instructions.starts_with("Harbor works"));
    assert!(
        contract
            .methods
            .skills
            .unwrap()
            .join("tide-table/SKILL.md")
            .is_file()
    );
    assert_eq!(contract.methods.kits, None);
}

#[test]
fn crlf_notice_leaves_the_product_text_intact() {
    // The current example and the one that earlier copies came from.
    for licence in ["AGPL-3.0-only", "MIT"] {
        let notice = format!("<!-- {}: {licence} -->\r\n", "SPDX-License-Identifier");
        let instructions = format!("  First line.\r\n{notice}Last line.  \r\n");
        let folder = Folder::new(&[
            ("product.yaml", PRODUCT),
            ("texts/every-agent.md", &format!("{notice}{instructions}")),
        ]);
        let texts = folder.read().unwrap().texts;
        assert_eq!(texts.every_agent.unwrap(), instructions);
    }
}

#[test]
fn a_product_file_alone_is_a_contract() {
    let contract = Folder::new(&[("product.yaml", PRODUCT)]).read().unwrap();
    assert!(contract.features.is_empty() && contract.agents.is_empty());
    assert_eq!((contract.world, contract.texts.every_agent), (None, None));
}

#[test]
fn a_product_chooses_how_it_learns_what_people_think() {
    let read = |block: &str| {
        let product = format!("{PRODUCT}{block}");
        Folder::new(&[("product.yaml", &product)]).read().unwrap()
    };
    let feedback = |signals, explicit| Feedback { signals, explicit };
    assert_eq!(read("").feedback, feedback(true, false));
    let rated = read("feedback: {explicit: true}\n").feedback;
    assert_eq!(rated, feedback(true, true));
    let quiet = read("feedback: {signals: false}\n").feedback;
    assert_eq!(quiet, feedback(false, false));
    let wrong = format!("{PRODUCT}feedback: {{stars: true}}\n");
    let (files, text) = refused(&[("product.yaml", &wrong)]);
    assert_eq!(files, ["product.yaml"]);
    assert!(text.contains("stars"), "{text}");
}

#[test]
fn no_contract_reaches_a_duty() {
    for duty in ["define", "provide", "permit", "commit", "stop"] {
        for product in [
            format!("{PRODUCT}{duty}: false\n"),
            format!("{PRODUCT}duties: {{{duty}: off}}\n"),
            format!("{PRODUCT}features: [{duty}]\n"),
        ] {
            let (files, text) = refused(&[("product.yaml", &product)]);
            assert_eq!(files, ["product.yaml"]);
            assert!(
                text.contains("no contract can change or switch one off"),
                "{text}"
            );
        }
        let agent = format!("name: Mara\n{duty}: false\n");
        let (files, _) = refused(&[("product.yaml", PRODUCT), ("agents/mara.yaml", &agent)]);
        assert_eq!(files, ["agents/mara.yaml"]);
    }
}

#[test]
fn one_refusal_names_every_wrong_file() {
    let (files, text) = refused(&[
        ("product.yaml", &format!("{PRODUCT}colour: blue\n")),
        ("world.yaml", "setting: ' '\n"),
        ("agents/Mara.yaml", "name: Mara\n"),
        ("agents/oskar.yaml", "name: Oskar\ncolor: blue\n"),
        ("texts/every-agent.md", ""),
        ("texts/app-words.md", "the quay\n"),
        ("methods/spells/one.md", "x"),
        ("notes.txt", "x"),
    ]);
    assert_eq!(
        files,
        [
            "notes.txt",
            "product.yaml",
            "world.yaml",
            "agents/Mara.yaml",
            "agents/oskar.yaml",
            "texts/app-words.md",
            "texts/every-agent.md",
            "methods/spells/",
        ]
    );
    assert!(text.contains("unknown field `colour`"), "{text}");
}

#[test]
fn a_field_that_is_written_has_a_value() {
    let (files, text) = refused(&[
        ("product.yaml", &format!("{PRODUCT}features:\n")),
        (
            "world.yaml",
            "setting: A harbor.\nplaces:\n  - # the quay\n",
        ),
        ("agents/mara.yaml", "name: Mara\ncolor: #1a6b8c\n"),
        ("agents/oskar.yaml", "name: Oskar\neffort:\n"),
    ]);
    assert_eq!(
        files,
        [
            "product.yaml",
            "world.yaml",
            "agents/mara.yaml",
            "agents/oskar.yaml"
        ]
    );
    for part in [
        "features has no value",
        "places has no value",
        "effort has no value",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    let color =
        "color has no value: a # begins a comment, so write the color in quotes, as \"#1a2b3c\"";
    assert!(text.contains(color), "{text}");
}

#[test]
fn optional_agent_fields_may_be_omitted_but_not_blank() {
    let folder = Folder::new(&[
        ("product.yaml", PRODUCT),
        ("agents/mara.yaml", "name: Mara\n"),
        (
            "agents/oskar.yaml",
            "name: Oskar\nmodel: local\neffort: high\n",
        ),
    ]);
    let contract = folder.read().unwrap();
    let [mara, oskar] = &contract.agents[..] else {
        panic!("two agents: {:?}", contract.agents)
    };
    assert_eq!(mara.model, None);
    assert_eq!(mara.effort, None);
    assert!(mara.specialty.is_empty() && mara.voice.is_empty());
    assert_eq!(oskar.model.as_deref(), Some("local"));
    assert_eq!(oskar.effort.as_deref(), Some("high"));

    for field in ["model", "effort", "specialty", "voice"] {
        for blank in ["''", "'  '"] {
            let agent = format!("name: Mara\n{field}: {blank}\n");
            let (files, text) = refused(&[("product.yaml", PRODUCT), ("agents/mara.yaml", &agent)]);
            assert_eq!(files, ["agents/mara.yaml"], "{text}");
            assert!(
                text.contains(&format!("{field} must not be empty")),
                "{text}"
            );
        }
    }
}

#[test]
fn missing_color_does_not_hide_an_empty_name() {
    let (files, text) = refused(&[
        ("product.yaml", PRODUCT),
        ("agents/mara.yaml", "name: \"\"\ncolor: #1a6b8c\n"),
    ]);
    assert_eq!(files, ["agents/mara.yaml", "agents/mara.yaml"], "{text}");
    assert!(text.contains("name must not be empty"), "{text}");
    assert!(text.contains("color has no value"), "{text}");
}

#[test]
fn a_character_may_leave_its_name_out() {
    let folder = Folder::new(&[
        ("product.yaml", PRODUCT),
        ("agents/mara.yaml", "voice: Speak softly.\n"),
    ]);
    assert_eq!(folder.read().unwrap().agents[0].name, "");
}

#[test]
fn a_field_that_no_core_reads_is_not_part_of_an_agent() {
    for field in ["timezone: UTC", "domains: []"] {
        let agent = format!("name: Mara\n{field}\n");
        let (files, text) = refused(&[("product.yaml", PRODUCT), ("agents/mara.yaml", &agent)]);
        assert_eq!(files, ["agents/mara.yaml"]);
        assert!(text.contains("unknown field"), "{text}");
    }
}

#[test]
fn a_contract_fits_the_version_it_was_made_for_and_later_ones_of_the_same_minor() {
    let folder = Folder::new(&[("product.yaml", PRODUCT)]);
    for version in [
        "0.1.0-alpha.2",
        "0.1.0-alpha.2.dev.812+0a1b2c3d4e",
        "0.1.0",
        "0.1.7",
    ] {
        let read = Contract::read(&folder.0, &running(version));
        assert!(read.is_ok(), "{version}: {read:?}");
    }
    for (version, remedy) in [
        (
            "0.1.0-alpha.1",
            "raise the running version to 0.1.0-alpha.2 or a later one of 0.1",
        ),
        (
            "0.2.0-alpha.1",
            "raise made_for to 0.2.0-alpha.1 or an earlier one of 0.2",
        ),
        ("1.1.0", "raise made_for to 1.1.0 or an earlier one of 1.1"),
    ] {
        let refusal = Contract::read(&folder.0, &running(version)).unwrap_err();
        let text = refusal.to_string();
        assert_eq!(refusal.0[0].file, "product.yaml");
        assert!(text.contains("made_for is 0.1.0-alpha.2"), "{text}");
        assert!(
            text.contains(&format!("running version is {version}")),
            "{text}"
        );
        assert!(text.contains(remedy), "{version}: {text}");
    }
    let build = PRODUCT.replace("alpha.2", "alpha.2+zzz");
    let build = Folder::new(&[("product.yaml", &build)]).read();
    assert!(build.is_ok(), "a build of the same version: {build:?}");
    let other = PRODUCT.replace("unstable-1", "unstable-9");
    let (_, text) = refused(&[("product.yaml", &other)]);
    assert!(text.contains("this core reads \"unstable-1\""), "{text}");
}

#[test]
fn stable_and_unstable_version_boundaries() {
    for (made_for, version, fits) in [
        ("1.5.0", "1.4.0", false),
        ("0.4.9", "0.5.0", false),
        ("2.0.0", "1.5.0", false),
        ("1.4.0", "2.0.0", false),
        ("1.4.0", "1.5.0", true),
    ] {
        let product = PRODUCT.replace("0.1.0-alpha.2", made_for);
        let folder = Folder::new(&[("product.yaml", &product)]);
        let read = Contract::read(&folder.0, &running(version));
        assert_eq!(read.is_ok(), fits, "{made_for} on {version}: {read:?}");
    }
}

#[test]
fn accepts_independent_schema_histories() {
    let longest = format!("product_{}", "a".repeat(55));
    let product = format!(
        "{PRODUCT}schemas:
  product_a1_b:
    - CREATE TABLE items (body text)
    - ALTER TABLE items ADD COLUMN title text
  {longest}:
    - CREATE TABLE notes (body text)
"
    );
    let contract = Folder::new(&[("product.yaml", &product)]).read().unwrap();
    assert_eq!(contract.schemas.len(), 2);
    assert_eq!(
        contract.schemas["product_a1_b"],
        [
            "CREATE TABLE items (body text)",
            "ALTER TABLE items ADD COLUMN title text",
        ]
    );
    assert_eq!(
        contract.schemas[&longest],
        ["CREATE TABLE notes (body text)"]
    );
}

#[test]
fn rejects_invalid_schema_declarations() {
    for declaration in [
        "public: [sql]",
        "product_: [sql]",
        "product_1a: [sql]",
        "product_aB: [sql]",
        "product_a-b: [sql]",
        "product_é: [sql]",
        &format!("product_{}: [sql]", "a".repeat(56)),
        "product_a: []",
        "product_a: [sql, '   ']",
        "product_a: [42]",
        "product_a: [sql]\n  product_a: [other]",
    ] {
        let product = format!("{PRODUCT}schemas:\n  {declaration}\n");
        let (files, _) = refused(&[("product.yaml", &product)]);
        assert!(
            files.iter().any(|file| file == "product.yaml"),
            "{declaration}"
        );
    }
}

#[test]
fn reads_external_tool_servers_without_their_secrets() {
    let product = format!(
        "{PRODUCT}mcp_servers:
  charts: {{command: npx, args: [-y, charts], env: [CHARTS_KEY], about: Sea charts, eager: true, read_only: [depth]}}
  mail: {{url: 'https://mail.example/mcp', token_env: MAIL_TOKEN, timeout_seconds: 30}}
"
    );
    let contract = Folder::new(&[("product.yaml", &product)]).read().unwrap();
    let charts = &contract.mcp_servers["charts"];
    assert_eq!(charts.command.as_deref(), Some("npx"));
    assert_eq!(charts.args, ["-y", "charts"]);
    assert_eq!(charts.env, ["CHARTS_KEY"]);
    assert!(charts.eager && charts.url.is_none());
    assert_eq!(charts.read_only, ["depth"]);
    let mail = &contract.mcp_servers["mail"];
    assert_eq!(mail.token_env.as_deref(), Some("MAIL_TOKEN"));
    assert_eq!((mail.eager, mail.timeout_seconds), (false, Some(30)));
    assert!(mail.read_only.is_empty());

    for declaration in [
        "Mail: {command: a}",
        "ma__il: {command: a}",
        "mail: {}",
        "mail: {command: a, url: 'http://b'}",
        "mail: {command: a, token_env: B}",
        "mail: {url: 'http://b', env: [C]}",
        "mail: {command: a, timeout_seconds: 0}",
        "mail: {command: a, env: {KEY: a-secret-value}}",
        "mail: {command: a, grant: all}",
        "mail: {command: a, read_only: [' ']}",
        "mail: {command: a}\n  mail: {command: b}",
    ] {
        let product = format!("{PRODUCT}mcp_servers:\n  {declaration}\n");
        let (files, _) = refused(&[("product.yaml", &product)]);
        assert_eq!(files[0], "product.yaml", "{declaration}");
    }
}

#[test]
fn a_future_layout_is_refused_without_disclosing_its_contents() {
    let folder = Folder::new(&[("product.yaml", "format: unstable-9\nprivate: unreported\n")]);
    let error = Contract::for_startup(&folder.0, &running("1.0.0")).unwrap_err();
    assert!(matches!(error, psys_contract::StartupError::Format));
    assert!(error.to_string().contains(psys_contract::FORMAT));
    assert!(!error.to_string().contains("unreported"));
}

#[test]
fn newer_contracts_report_version_before_unknown_features_or_fields() {
    for field in [
        "new_optional: 1",
        "features: [telepathy]",
        "future: {stop: true}",
        "features: [stop]",
    ] {
        let product = format!("format: unstable-1\nname: Harbor\nmade_for: 9.0.0\n{field}\n");
        let folder = Folder::new(&[("product.yaml", &product)]);
        let version = running("0.1.0");
        assert!(
            matches!(Contract::for_startup(&folder.0, &version), Err(psys_contract::StartupError::Incompatible(v)) if v == version)
        );
        let details = Contract::read(&folder.0, &version).unwrap_err();
        assert!(details.to_string().contains("made_for is 9.0.0"));
    }
}

#[test]
fn startup_names_the_unknown_word_and_nothing_else() {
    let startup = |files: &[(&str, &str)]| {
        let folder = Folder::new(files);
        Contract::for_startup(&folder.0, &running("0.1.0-alpha.2"))
            .unwrap_err()
            .to_string()
    };
    let product = |line: &str| format!("{PRODUCT}{line}\n");
    let error = startup(&[("product.yaml", &product("features: [world, telepathy]"))]);
    assert!(
        error.contains("product.yaml has the unknown feature \"telepathy\""),
        "{error}"
    );
    let agent = "name: Mara\nvoice: private words\nconduct: wander\n";
    let error = startup(&[("product.yaml", PRODUCT), ("agents/mara.yaml", agent)]);
    assert!(
        error.contains("agents/mara.yaml has the unknown conduct \"wander\""),
        "{error}"
    );
    assert!(!error.contains("private"), "{error}");
    // Text in the wrong place is not repeated.
    let error = startup(&[("product.yaml", &product("features: ['private words']"))]);
    assert_eq!(error, "invalid product contract");
}

#[test]
fn a_product_names_the_packs_it_uses_in_order() {
    let read = |packs: &str| {
        let product = format!("{PRODUCT}{packs}");
        Folder::new(&[("product.yaml", &product)]).read()
    };
    assert!(read("").unwrap().packs.is_empty());
    assert!(read("packs: []\n").unwrap().packs.is_empty());
    let both = read("packs: [general, coding]\n").unwrap();
    assert_eq!(both.packs, ["general", "coding"]);
    for (packs, problem) in [
        ("[coding, coding]", "the pack \"coding\" stands twice"),
        ("[Coding pack]", "\"Coding pack\" is not the name of a pack"),
        ("coding", "expected a sequence"),
    ] {
        let error = read(&format!("packs: {packs}\n")).unwrap_err().to_string();
        assert!(error.contains(problem), "{error}");
    }
}

#[test]
fn an_agent_can_declare_its_conduct_and_lists_every_tool_it_names() {
    let agent = "conduct: conversation\ntools: [read]\n\
        goal: {how: work-on, what: code, capability: coding, tools: [edit]}\n\
        worker: {kind: code, capability: coding, tools: [shell]}\n";
    let folder = Folder::new(&[
        ("product.yaml", PRODUCT),
        ("agents/mara.yaml", agent),
        ("agents/oskar.yaml", "name: Oskar\n"),
    ]);
    let [mara, oskar] = &folder.read().unwrap().agents[..] else {
        panic!("two agents")
    };
    assert_eq!(
        (mara.conduct, oskar.conduct),
        (Some(Conduct::Conversation), None)
    );
    let named: Vec<_> = mara.declared_tools().collect();
    assert_eq!(
        named,
        [
            ("tools", "read"),
            ("goal.tools", "edit"),
            ("worker.tools", "shell")
        ]
    );
}

#[test]
fn an_agent_lists_kits_by_name_or_describes_its_own() {
    let read = |kits: &str| {
        let agent = format!("name: Mara\nkits: {kits}\n");
        let folder = Folder::new(&[("product.yaml", PRODUCT), ("agents/mara.yaml", &agent)]);
        folder.read()
    };
    let contract = read(
        "[code, {kind: menu, about: Plan meals, tools: [read], instructions: Ask first., effort: low}]",
    )
    .unwrap();
    let [code, menu] = &contract.agents[0].kits[..] else {
        panic!("two kits")
    };
    assert_eq!((code.kind.as_str(), code.about.as_str()), ("code", ""));
    assert_eq!(menu.effort.as_deref(), Some("low"));
    let named: Vec<_> = contract.agents[0].declared_tools().collect();
    assert_eq!(named, [("kits.tools", "read")]);
    for (kits, why) in [
        (
            "[{kind: menu, about: Meals}]",
            "missing field `instructions`",
        ),
        ("[{kind: menu, colour: red}]", "unknown field `colour`"),
        ("[3]", "the name of a kit"),
    ] {
        let text = read(kits).unwrap_err().to_string();
        assert!(text.contains(why), "{text}");
    }
}

#[test]
fn a_core_declares_its_engines_behavior_rhythm_and_spaces() {
    use psys_contract::core::{Behavior, MissedTime, Protocol, Reality, Withdrawal};
    let text = format!(
        "{PRODUCT}core:
  engines: {{required: [atropos, lachesis], optional: [clotho]}}
  behavior: [mood_and_closeness, rules_and_intervention]
  rhythm: {{check_ins: [{{name: morning, every_hours: 24}}]}}
  spaces:
    - {{id: village, reality: fiction, protocol: turns, on: false, missed_time: skip}}
    - {{id: watch, reality: real, protocol: observe, missed_time: once}}
    - {{id: round, reality: real, protocol: blind_round, missed_time: each}}
    - {{id: lyrics, reality: fiction, protocol: draft_critique_revise, withdrawal: remove_derived, missed_time: once}}
"
    );
    let contract = Folder::new(&[("product.yaml", &text)]).read().unwrap();
    let core = contract.core.unwrap();
    assert_eq!(core.behavior.len(), 2);
    assert!(!core.behavior.contains(&Behavior::SelfPreferenceAndGrowth));
    let [village, watch, round, lyrics] = &core.spaces[..] else {
        panic!("four spaces: {core:?}")
    };
    assert!(!village.on && watch.on);
    assert_eq!(village.reality, Reality::Fiction);
    assert_eq!(village.withdrawal(), Withdrawal::Keep);
    assert_eq!(watch.withdrawal(), Withdrawal::RemoveDerived);
    assert_eq!(lyrics.withdrawal(), Withdrawal::RemoveDerived);
    assert!(!watch.protocol.calls_a_model() && round.protocol.calls_a_model());
    assert_eq!(lyrics.protocol, Protocol::DraftCritiqueRevise);
    let owed = |policy: MissedTime| policy.owed(3);
    let policies = [village, watch, round].map(|space| owed(space.missed_time));
    assert_eq!(policies, [0, 1, 3]);
    let plain = Folder::new(&[("product.yaml", PRODUCT)]).read().unwrap();
    assert_eq!(plain.core, None);
}

#[test]
fn a_core_that_contradicts_itself_is_refused() {
    let space = "id: a, protocol: turns, missed_time: skip";
    for (core, named) in [
        ("engines: {required: [atropos], optional: [atropos]}".to_owned(), "both required and optional"),
        ("engines: {required: [Atropos]}".into(), "invalid engine name"),
        ("engines: {}\n  behavior: [rules_and_intervention]".into(), "behavior and check-ins need"),
        ("engines: {}\n  rhythm: {check_ins: [{name: morning, every_hours: 24}]}".into(), "check-ins need"),
        (format!("engines: {{}}\n  spaces: [{{{space}, reality: real}}]"), "spaces need"),
        (format!("engines: {{required: [clotho]}}\n  spaces: [{{{space}, reality: real}}, {{{space}, reality: fiction}}]"), "stands twice"),
        (format!("engines: {{required: [clotho]}}\n  spaces: [{{{space}, reality: real, withdrawal: keep}}]"), "cannot stay"),
        (format!("engines: {{required: [clotho]}}\n  spaces: [{{{space}, reality: dream}}]"), "dream"),
        ("engines: {}\n  behavior: [coding]".into(), "coding"),
        ("engines: {}\n  rhythm: {check_ins: [{name: morning, every_hours: 0}]}".into(), "every_hours"),
        ("engines: {required: [lachesis]}\n  rhythm: {check_ins: [{name: m, every_hours: 1}, {name: m, every_hours: 2}]}".into(), "stands twice"),
        ("engines: {}\n  mute: true".into(), "mute"),
    ] {
        let text = format!("{PRODUCT}core:\n  {core}\n");
        let (files, reason) = refused(&[("product.yaml", &text)]);
        assert_eq!(files, ["product.yaml"], "{core}");
        assert!(reason.contains(named), "{core}: {reason}");
    }
}

#[test]
fn a_core_says_when_its_spaces_run_what_they_may_use_and_what_they_hand_on() {
    use psys_contract::core::{Reality, Running};
    let text = format!(
        "{PRODUCT}core:
  engines: {{required: [clotho]}}
  spaces:
    - {{id: lab, reality: hypothetical, protocol: blind_round, missed_time: each, run: always_on,
       limit: {{calls: 3, every_hours: 24}}, models: {{mara: {{model: one, effort: low}}, reed: {{model: two}}}}}}
    - {{id: desk, reality: real, protocol: turns, missed_time: each, run: when_open}}
    - {{id: watch, reality: real, protocol: observe, missed_time: once}}
  links:
    - {{from: watch, to: desk, asks: What does this change for us?}}
    - {{from: desk, to: lab, asks: What would happen if we did this?}}
"
    );
    let contract = Folder::new(&[("product.yaml", &text)]).read().unwrap();
    let core = contract.core.unwrap();
    let [lab, desk, watch] = &core.spaces[..] else {
        panic!("three spaces: {core:?}")
    };
    assert_eq!(lab.reality, Reality::Hypothetical);
    assert_eq!(lab.run, Some(Running::AlwaysOn));
    assert_eq!(lab.limit.unwrap().calls.unwrap().get(), 3);
    assert_eq!(lab.models["reed"].effort, None);
    // No choice and no limit comes from the engine itself.
    assert_eq!(desk.run, Some(Running::WhenOpen));
    assert_eq!((watch.run, watch.limit), (None, None));
    assert_eq!(core.linked_order().unwrap(), ["watch", "desk", "lab"]);
}

#[test]
fn links_lead_one_way_from_real_work_to_a_room_and_never_in_a_circle() {
    let room = |id: &str, more: &str| {
        format!("{{id: {id}, reality: real, protocol: turns, missed_time: each{more}}}")
    };
    let supposed = "{id: lab, reality: hypothetical, protocol: turns, missed_time: each}";
    let tale = "{id: tale, reality: fiction, protocol: turns, missed_time: each}";
    let watch = "{id: watch, reality: real, protocol: observe, missed_time: each}";
    let all = [&room("a", ""), &room("b", ""), supposed, tale, watch].map(String::from);
    let link = |from: &str, to: &str| format!("{{from: {from}, to: {to}, asks: And then?}}");
    let refuses = |spaces: &str, links: &str, named: &str| {
        let text = format!(
            "{PRODUCT}core:\n  engines: {{required: [clotho]}}\n  spaces: [{spaces}]\n  links: [{links}]\n"
        );
        let (_, reason) = refused(&[("product.yaml", &text)]);
        assert!(reason.contains(named), "{links}: {reason}");
    };
    let spaces = all.join(", ");
    for (links, named) in [
        (format!("{}, {}", link("a", "b"), link("b", "a")), "circle"),
        (link("a", "a"), "circle"),
        (link("a", "attic"), "not declared"),
        (format!("{0}, {0}", link("a", "b")), "stands twice"),
        ("{from: a, to: b, asks: ' '}".into(), "asks nothing"),
        (link("lab", "a"), "nothing is real"),
        (link("tale", "a"), "nothing is real"),
        (link("a", "tale"), "into a story"),
        (link("a", "watch"), "asks nobody"),
    ] {
        refuses(&spaces, &links, named);
    }
    for (more, named) in [
        (", limit: {every_hours: 1}", "neither calls nor tokens"),
        (", models: {mara: {model: ' '}}", "no model for"),
        (", run: sometimes", "sometimes"),
    ] {
        refuses(&room("a", more), "", named);
    }
    let watch = watch.replace('}', ", models: {mara: {model: one}}}");
    refuses(&watch, "", "only observes");
}
