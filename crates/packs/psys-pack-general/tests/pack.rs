// SPDX-License-Identifier: AGPL-3.0-only
//! What a product gets when it chooses the general pack alone.

use psys_method::Library;
use psys_method::compose::{Declared, Kits};
use psys_method::pack::Packs;
use psys_method::start::{Procedure, Registration};
use psys_pack_general::PACK;

fn packs() -> Packs {
    Packs::choose(&[&PACK], ["general"]).unwrap()
}

#[test]
fn it_offers_everyday_methods_and_no_coding_ones() {
    let library = Library::new(&packs()).unwrap();
    let catalog: Vec<_> = library.catalog("desk").iter().map(|s| &*s.name).collect();
    assert_eq!(catalog, ["factchk"]);
    let offered = library.offered("desk");
    let names: Vec<_> = offered.iter().map(|pin| &*pin.summary().name).collect();
    assert_eq!(
        names,
        [
            "browser-record",
            "browser-work",
            "computer-work",
            "factchk",
            "research-report",
            "sourcechk"
        ]
    );
    for name in ["browser-record", "sourcechk"] {
        let pin = library.on_request("desk", name).unwrap();
        assert!(!pin.resource("scripts/check.mjs").unwrap().is_empty());
    }
    assert!(library.on_request("desk", "dg").is_err());
}

#[test]
fn its_kits_open_for_a_conversation_and_for_a_worker() {
    let named = ["browser", "research"].map(|kind| Declared {
        kind,
        ..Declared::default()
    });
    let kits = Kits::read(&packs(), named).unwrap();
    assert_eq!(kits.contents().unwrap().lines().count(), 2);
    let tools = ["read".to_owned(), "web_search".into()];
    let worker = Registration {
        procedure: Procedure::Worker("research"),
        capability: "research",
        tools: &tools,
        instructions: "",
    };
    let declared = ["research".to_owned()];
    let open = |available: &[&str]| worker.pin(&packs(), &declared, available).unwrap();
    let text = kits.get("research").unwrap().run();
    assert_eq!(open(&["read", "web_search"]).as_deref(), Some(text));
    assert_eq!(open(&["read"]), None);
}

#[test]
fn its_scenarios_are_read_against_its_own_kits() {
    let scenarios = packs().scenarios().unwrap();
    let ids: Vec<_> = scenarios.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "book-korail-train",
            "compare-contract-revisions",
            "compare-household-goods"
        ]
    );
    // Every file of the folder is in the pack.
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/scenarios");
    let files = std::fs::read_dir(folder).unwrap().flatten();
    let shipped = files.filter(|f| f.path().extension().is_some_and(|e| e == "yaml"));
    assert_eq!(shipped.count(), ids.len());
}
