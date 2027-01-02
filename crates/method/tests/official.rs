// SPDX-License-Identifier: AGPL-3.0-only
//! An official scenario runs with what a person gave for its inputs, once, and only if it reads.
use psys_method::format::{Catalog, Scenario};
use psys_method::studio::{Available, Effect, Given, Run, Tool, Unfit};
use std::collections::BTreeMap;

const GOODS: &str =
    include_str!("../../packs/psys-pack-general/scenarios/compare-household-goods.yaml");
const CONTRACTS: &str =
    include_str!("../../packs/psys-pack-general/scenarios/compare-contract-revisions.yaml");
const TRAIN: &str = include_str!("../../packs/psys-pack-general/scenarios/book-korail-train.yaml");

fn read(text: &str) -> Scenario {
    let catalog = Catalog {
        kits: &[],
        how: &["review", "investigate"],
        what: &["topic", "document"],
        retired: "",
    };
    let id = text.lines().find_map(|line| line.strip_prefix("id: "));
    let id = id.unwrap();
    Scenario::parse(id, text, &catalog).unwrap()
}

fn given(values: &[(&str, &str)]) -> BTreeMap<String, Given> {
    let one = |(key, value): &(&str, &str)| {
        let value = match value.strip_prefix('@') {
            Some(path) => Given::File(path.into()),
            None => Given::Text((*value).into()),
        };
        ((*key).to_owned(), value)
    };
    values.iter().map(one).collect()
}

fn here(effect: Effect) -> Available {
    let tools = ["web_search", "web_fetch", "read"];
    let tool = |name: &str| {
        let asks = false;
        (name.to_owned(), Tool { effect, asks })
    };
    Available {
        connections: Default::default(),
        tools: tools.map(tool).into(),
        packs: ["general".into()].into(),
    }
}

#[test]
fn the_step_gets_the_rules_and_the_inputs_and_only_tools_that_look() {
    let values = given(&[("product", " Tape "), ("quantity", "1,000")]);
    let made = read(GOODS).filled("general", &values, false).unwrap();
    let [step] = &made.steps[..] else { panic!() };
    for part in [
        "public web pages",
        "Product and use: Tape",
        "Quantity: 1,000",
    ] {
        assert!(step.task.contains(part), "{}", step.task);
    }
    assert!(!step.task.contains("Budget:"), "{}", step.task);
    assert_eq!(Vec::from_iter(&made.tools), ["web_fetch", "web_search"]);
    assert!(Run::once(made.clone(), &here(Effect::Reads)).is_ok());
    assert!(Run::once(made.clone(), &here(Effect::Writes)).is_err());
    assert!(Run::once(made, &Available::default()).is_err());

    let pasted = given(&[("previous", "30 days"), ("revised", "60 days")]);
    let made = read(CONTRACTS).filled("general", &pasted, true).unwrap();
    assert!(made.tools.is_empty());
    let files = given(&[("previous", "@old.txt"), ("revised", "@new.txt")]);
    let made = read(CONTRACTS).filled("general", &files, true).unwrap();
    assert_eq!(Vec::from_iter(&made.tools), ["read"]);
}

#[test]
fn what_is_missing_or_wrong_is_named_before_anything_runs() {
    let why = |text: &str, values: &[(&str, &str)]| {
        let refused = read(text).filled("general", &given(values), false);
        refused.unwrap_err().to_string()
    };
    for (values, part) in [
        (&[("quantity", "3")][..], "product"),
        (&[("product", "Tape"), ("quantity", "0")], "from 1 to 1000"),
        (&[("product", "Tape"), ("quantity", "many")], "whole number"),
        (&[("product", "@tape.txt"), ("quantity", "3")], "not a file"),
        (&[("product", "  "), ("quantity", "3")], "is empty"),
        (&[("colour", "red")], "colour"),
    ] {
        let why = why(GOODS, values);
        assert!(why.contains(part), "{why}");
    }
    let same = why(CONTRACTS, &[("previous", "same"), ("revised", "same")]);
    assert!(same.contains("differ"), "{same}");
    let train = read(TRAIN);
    assert!(matches!(train.startable(false), Err(Unfit::Example(_))));
}
