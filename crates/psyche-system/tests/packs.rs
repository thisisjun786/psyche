// SPDX-License-Identifier: AGPL-3.0-only
//! The features `pack-*` put a pack into the core. The product still chooses.
use psyche_system::{
    packs::{coding, general},
    themis::{Library, pack::Packs},
};

#[test]
fn a_core_built_with_both_packs_offers_only_the_chosen_one() {
    let built = [&coding::PACK, &general::PACK];
    let names = |chosen: &[&str]| -> Vec<String> {
        let packs = Packs::choose(&built, chosen.iter().copied()).unwrap();
        let methods = Library::new(&packs).unwrap();
        let found = methods.catalog("");
        found.iter().map(|method| method.name.clone()).collect()
    };
    assert!(names(&[]).is_empty());
    assert!(names(&["coding"]).contains(&"tdd".into()));
    let general = names(&["general"]);
    assert!(general.contains(&"factchk".into()) && !general.contains(&"tdd".into()));
}
