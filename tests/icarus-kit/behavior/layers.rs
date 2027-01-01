// SPDX-License-Identifier: AGPL-3.0-only
use psys_behavior::Definition;
use psys_method::pack::Packs;
use psys_method::start::{Procedure, Registration};
use std::collections::BTreeMap;

pub fn arms(declared: &[String], tools: &[&str]) -> BTreeMap<&'static str, String> {
    let required = ["read", "edit", "shell"].map(String::from);
    let code = Registration {
        procedure: Procedure::Worker("code"),
        capability: "coding",
        tools: &required,
        instructions: "",
    };
    let packs = Packs::choose(&[&psys_pack_coding::PACK], ["coding"]).unwrap();
    let matched = code
        .pin(&packs, declared, tools)
        .unwrap()
        .unwrap_or_default();
    // D deliberately ignores relevance, but never changes the actual grants.
    let mut combined = code
        .pin(&packs, &["coding".into()], &["read", "edit", "shell"])
        .unwrap()
        .unwrap();
    for text in [
        include_str!("../../../crates/packs/psys-pack-general/kits/browser/working.md"),
        include_str!("../../../crates/packs/psys-pack-coding/kits/operations/working.md"),
        include_str!("../../../crates/packs/psys-pack-general/kits/research/working.md"),
    ] {
        combined.push_str("\n\n");
        combined.push_str(text.trim());
    }
    let definition = Definition {
        product: "Harbor",
        name: "Robin",
        duties: if tools.is_empty() {
            "Help visitors with appointments."
        } else {
            "Maintain local files."
        },
        voice: "Use brief, everyday English.",
        method: "Respond with one JSON action at a time.",
        rules: "",
        needs: &[],
    };
    let compile = |kit| definition.compile_with_specialist(tools, kit).unwrap();
    let floor = compile("");
    // Ablate only the common text in the experiment, outside production.
    let bare = floor
        .strip_prefix(include_str!("../../../crates/behavior/shared.md").trim())
        .unwrap()
        .trim_start()
        .to_owned();
    [
        ("A", bare),
        ("B", floor),
        ("C", compile(&matched)),
        ("D", compile(&combined)),
    ]
    .into()
}
