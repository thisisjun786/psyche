// SPDX-License-Identifier: AGPL-3.0-only
//! A product chooses its packs by name. None are chosen for it.

use psys_method::compose::{Declared, Kits};
use psys_method::pack::{Kit, Open, Pack, Packs, Skill};
use psys_method::{Error, Library};

const fn skill(name: &'static str, page: &'static [u8], open: Open) -> Skill {
    Skill {
        name,
        page,
        files: &[],
        open,
    }
}

const TIDES: &[u8] = b"---\nname: tides\ndescription: Read a tide table\n---\nFind the date.";
const MOOR: &[u8] = b"---\nname: moor\ndescription: Tie up a boat\n---\nTwo lines.";

static HARBOUR: Pack = Pack {
    name: "harbour",
    skills: &[
        skill("tides", TIDES, Open::Catalog),
        skill("moor", MOOR, Open::OnRequestFrom("berth")),
    ],
    kits: &[Kit {
        kind: "berth",
        manifest: "{kind: berth, skills: {entry: [moor], listed: all, on_request: [], never: []}, \
            tools: [], machine: {}, outbound: [], secrets: [], spend_limit: none, paid_tools: [], \
            checks: {proof: [artifacts], judged: []}, result: {artifacts: [log]}, \
            origin: {approval: merge, sandbox: true}}",
        pages: &[],
    }],
    scenarios: &[],
    retired: "",
};
static COPY: Pack = Pack {
    name: "copy",
    skills: &[skill("tides", TIDES, Open::Catalog)],
    kits: &[],
    scenarios: &[],
    retired: "",
};
/// It offers a skill from a kit that it does not have.
static LOOSE: Pack = Pack {
    name: "loose",
    skills: &[skill("moor", MOOR, Open::OnRequestFrom("berth"))],
    kits: &[],
    scenarios: &[],
    retired: "",
};
static BUILT: [&Pack; 3] = [&HARBOUR, &COPY, &LOOSE];

fn refused(names: &[&str]) -> String {
    Packs::choose(&BUILT, names.iter().copied())
        .unwrap_err()
        .to_string()
}

#[test]
fn without_a_pack_there_is_no_method() {
    let packs = Packs::choose(&BUILT, []).unwrap();
    assert!(packs.is_empty());
    let library = Library::new(&packs).unwrap();
    assert!(library.catalog("desk").is_empty());
    assert!(library.offered("desk").is_empty());
    for name in ["tides", "moor", "dg", "fg", "aim"] {
        assert!(matches!(
            library.on_request("desk", name),
            Err(Error::Missing)
        ));
    }
    assert!(packs.manifests().unwrap().is_empty());
    assert!(packs.scenarios().unwrap().is_empty());
    let named = Declared {
        kind: "code",
        ..Declared::default()
    };
    let error = Kits::read(&packs, [named]).unwrap_err().to_string();
    assert_eq!(error, "unknown kit \"code\"");
}

#[test]
fn a_chosen_pack_brings_its_methods_and_nothing_of_another() {
    let library = Library::new(&Packs::choose(&BUILT, ["harbour"]).unwrap()).unwrap();
    let catalog: Vec<_> = library.catalog("desk").iter().map(|s| &*s.name).collect();
    assert_eq!(catalog, ["tides"]);
    assert!(library.select("desk", "moor").is_err());
    assert_eq!(
        library.on_request("desk", "moor").unwrap().body(),
        "Two lines."
    );
}

#[test]
fn a_choice_that_cannot_stand_is_refused_by_name() {
    assert_eq!(refused(&["harbor"]), "unknown pack \"harbor\"");
    assert_eq!(refused(&["copy", "copy"]), "pack \"copy\" comes twice");
    assert_eq!(refused(&["harbour", "copy"]), "skill \"tides\" comes twice");
    let library = Library::new(&Packs::choose(&BUILT, ["loose"]).unwrap()).unwrap();
    let error = library.on_request("desk", "moor").err().unwrap();
    assert_eq!(error.to_string(), "unknown kit \"berth\"");
}
