// SPDX-License-Identifier: AGPL-3.0-only
//! What a product gets when it chooses the coding pack.

use psys_method::compose::{Declared, Kits};
use psys_method::format::Tier;
use psys_method::pack::Packs;
use psys_method::{Asset, Layer, Library, Package, Publisher};
use psys_pack_coding::PACK;
use psys_types::Door;

fn packs() -> Packs {
    Packs::choose(&[&PACK], ["coding"]).unwrap()
}

fn library() -> Library {
    Library::new(&packs()).unwrap()
}

fn package(name: &str, body: &str) -> Package {
    let page = format!("---\nname: {name}\ndescription: when needed\n---\n{body}");
    let files = [("SKILL.md".into(), Asset::from(page.into_bytes()))].into();
    Package::index(name, files).unwrap()
}

/// Every name a person could ask for before the pack left the engine.
const OFFERED: [&str; 24] = [
    "aim",
    "arena",
    "backprop",
    "blast-radius",
    "clean-v0",
    "cook",
    "dc",
    "debloat",
    "demock",
    "design-dialogue",
    "devkit",
    "dg",
    "du",
    "dw",
    "evalcheck",
    "interrogate",
    "readback",
    "redteam",
    "swarm",
    "tdd",
    "teach",
    "trim",
    "verdict",
    "why",
];

#[test]
fn the_pack_offers_the_skills_and_doors_the_engine_used_to_hold() {
    let offered = library().offered("conversation");
    let names: Vec<_> = offered
        .iter()
        .map(|pin| pin.summary().name.as_str())
        .collect();
    assert_eq!(names, OFFERED);
}

#[test]
fn the_kits_open_within_their_budget_and_show_one_line() {
    let named = ["code", "operations"].map(|kind| Declared {
        kind,
        ..Declared::default()
    });
    let kits = Kits::read(&packs(), named).unwrap();
    let contents = kits.contents().unwrap();
    assert_eq!(contents.lines().count(), 2);
    for kit in kits.iter() {
        assert!(kit.run().starts_with(kit.opening()));
        assert!(!contents.contains(kit.opening()));
    }
    let code = kits.get("code").unwrap();
    assert!(code.run().len() > code.opening().len());
    assert_eq!(code.tiers.run, Some(Tier::High));
    // It offers a skill, and no agent can name it.
    let map = Declared {
        kind: "design-map",
        ..Declared::default()
    };
    let refused = Kits::read(&packs(), [map]).unwrap_err().to_string();
    assert_eq!(refused, "unknown kit \"design-map\"");
}

#[test]
fn coding_requires_both_a_declaration_and_real_tools() {
    use psys_method::start::{Procedure, Registration};
    let tools = ["read".to_owned(), "edit".into(), "shell".into()];
    let capabilities = ["coding".to_owned()];
    let packs = packs();
    for declared in [false, true] {
        for wired in [false, true] {
            for procedure in [
                Procedure::Goal("work-on", "code"),
                Procedure::Worker("code"),
                Procedure::Conversation("work-on", "code"),
            ] {
                let registration = Registration {
                    procedure,
                    capability: "coding",
                    tools: &tools,
                    instructions: "",
                };
                let selected = registration
                    .pin(
                        &packs,
                        if declared { &capabilities } else { &[] },
                        if wired {
                            &["read", "shell", "edit"]
                        } else {
                            &["read"]
                        },
                    )
                    .unwrap();
                assert_eq!(selected.is_some(), declared && wired);
                if let Some(body) = selected {
                    assert!(
                        (8..=20).contains(&body.lines().count()),
                        "{}",
                        body.lines().count()
                    );
                    assert!(
                        (200..=450).contains(&(body.len() / 4)),
                        "{}",
                        body.len() / 4
                    );
                }
            }
        }
    }
}

#[test]
fn only_a_human_request_opens_a_restricted_playbook() {
    let library = library();
    for name in ["arena", "swarm", "interrogate"] {
        assert!(library.select("code", name).is_err());
        assert!(library.catalog("code").iter().all(|s| s.name != name));
        let pin = library.on_request("code", name).unwrap();
        assert_eq!(pin.summary().name, name);
        assert!(pin.body().contains("## "));
        assert_eq!(pin.layer(), Layer::Official);
    }
    assert!(library.on_request("code", "which-skill").is_err());
}

#[test]
fn the_harness_comes_with_the_release_and_only_a_person_opens_it() {
    let library = library();
    let offered: Vec<_> = library
        .offered("conversation")
        .iter()
        .map(|pin| pin.summary().name.clone())
        .collect();
    let harness = [
        "backprop",
        "blast-radius",
        "clean-v0",
        "cook",
        "debloat",
        "demock",
        "devkit",
        "evalcheck",
        "interrogate",
        "readback",
        "redteam",
        "teach",
        "trim",
        "verdict",
        "why",
    ];
    for name in Door::ALL.map(Door::name).into_iter().chain(harness) {
        assert!(offered.iter().any(|n| n == name), "{name}");
        assert!(library.select("conversation", name).is_err(), "{name}");
        let pin = library.on_request("conversation", name).unwrap();
        assert_eq!(pin.layer(), Layer::Official);
        let same = self::library().on_request("conversation", name).unwrap();
        assert_eq!(pin.hash(), same.hash());
    }
    assert!(library.on_request(" ", "dw").is_err());
    let catalog: Vec<_> = library.catalog("conversation");
    assert_eq!(
        catalog.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
        ["aim", "tdd"]
    );
}

#[test]
fn every_playbook_the_index_names_opens_on_request() {
    let devkit = library().on_request("code", "devkit").unwrap();
    let rows = devkit.body().lines().filter_map(|line| {
        let mut cells = line.strip_prefix("| ")?.split(" | ");
        cells.nth(1)?.strip_prefix('`')?.strip_suffix('`')
    });
    let names: Vec<_> = rows.collect();
    assert_eq!(names.len(), 19);
    for name in names {
        let text = devkit.resource(&format!("playbooks/{name}.md")).unwrap();
        assert!(text.starts_with(b"### "), "{name}");
    }
    assert!(devkit.resource("playbooks/none.md").is_err());
}

#[test]
fn a_layer_above_the_release_replaces_a_requested_skill_and_one_below_does_not() {
    use Layer::{Official, Team, User};
    let mut library = library();
    library
        .install(Publisher::Team, package("dg", "team"))
        .unwrap();
    let pin = library.on_request("desk", "dg").unwrap();
    assert_eq!((pin.layer(), pin.body()), (Team, "team"));
    assert_eq!(pin.shadowed(), &[Official]);
    library
        .install(Publisher::User, package("dg", "user"))
        .unwrap();
    let pin = library.on_request("desk", "dg").unwrap();
    assert_eq!((pin.layer(), pin.body()), (User, "user"));
    assert_eq!(pin.shadowed(), &[Team, Official]);
}

#[test]
fn a_door_opens_by_both_names_whichever_one_a_replacement_carries() {
    use Layer::{Official, Team, User};
    let mut library = library();
    for door in Door::ALL {
        let open = |name| library.on_request("desk", name).unwrap();
        let (now, old) = (open(door.name()), open(door.old_name()));
        assert_eq!(now.summary().name, door.name());
        assert_eq!((now.hash(), old.layer()), (old.hash(), Official));
    }
    let mut add = |publisher, name, text| {
        library.install(publisher, package(name, text)).unwrap();
        let open = |name| {
            let pin = library.on_request("desk", name).unwrap();
            (pin.layer(), pin.body().to_owned())
        };
        assert_eq!(open("dg"), open("fg"));
        let offered = library.offered("desk");
        let names = offered.iter().map(|pin| pin.summary().name.as_str());
        assert_eq!(names.filter(|n| ["dg", "fg"].contains(n)).count(), 1);
        open("dg")
    };
    assert_eq!(add(Publisher::Team, "fg", "old"), (Team, "old".into()));
    assert_eq!(add(Publisher::Team, "dg", "new"), (Team, "new".into()));
    // The layer decides before the name does.
    assert_eq!(add(Publisher::User, "fg", "mine"), (User, "mine".into()));
}

#[test]
fn the_dialogue_method_opens_on_request_only() {
    let library = library();
    assert!(library.select("harbor", "design-dialogue").is_err());
    let pin = library.on_request("harbor", "design-dialogue").unwrap();
    assert_eq!(pin.layer(), Layer::Official);
    assert!(pin.body().contains("psyche-design-map record"));
}
