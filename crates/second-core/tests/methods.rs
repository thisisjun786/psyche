// SPDX-License-Identifier: AGPL-3.0-only
//! A core that is not Psyche Core reads `packs:` from a product and gets the
//! methods of those packs alone.
use psys_contract::Contract;
use psys_method::{Error, Library, pack::Packs};
use std::fs;

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The methods of a harbour log whose product says `packs`.
fn methods(packs: &str) -> Result<Vec<String>, Error> {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("agents")).unwrap();
    let product = format!("format: unstable-1\nname: Harbour log\nmade_for: {VERSION}\n{packs}");
    fs::write(root.path().join("product.yaml"), product).unwrap();
    fs::write(root.path().join("agents/keeper.yaml"), "name: Keeper\n").unwrap();
    let contract = Contract::read(root.path(), &VERSION.parse().unwrap()).unwrap();
    let built = [&psys_pack_coding::PACK, &psys_pack_general::PACK];
    let chosen = Packs::choose(&built, contract.packs.iter().map(String::as_str))?;
    let library = Library::new(&chosen)?;
    let found = library.catalog("");
    Ok(found.iter().map(|method| method.name.clone()).collect())
}

#[test]
fn a_harbour_log_takes_the_general_pack_or_none() {
    assert!(methods("").unwrap().is_empty());
    assert!(methods("packs: []\n").unwrap().is_empty());
    let general = methods("packs: [general]\n").unwrap();
    assert!(general.contains(&"factchk".into()), "{general:?}");
    assert!(!general.contains(&"tdd".into()), "{general:?}");
    let missing = methods("packs: [sailing]\n").unwrap_err();
    assert!(missing.to_string().contains("sailing"), "{missing}");
}
