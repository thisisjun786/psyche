// SPDX-License-Identifier: AGPL-3.0-only
#[path = "../examples/contract/file.rs"]
mod file;

use psyche_outlets::contract::*;

const FILE: &str = include_str!("../../../contracts/outlets.json");

#[test]
fn the_contract_file_is_what_this_build_does() {
    assert!(
        FILE == file::write(&live()),
        "Run `cargo run -p psyche-outlets --example contract > contracts/outlets.json` and look at the difference."
    );
    assert_eq!(file::read(FILE).unwrap(), live());
}

#[test]
fn a_file_with_something_unknown_is_not_read_as_less() {
    for (from, to) in [
        ("\"limit_ms\"", "\"limit_s\""),
        ("\"trial\": false", "\"trial\": 0"),
        ("\"trial\": false", "\"trial\": false, \"since\": \"1.4.0\""),
        ("\"variants\"", "\"choices\""),
        ("\"types\"", "\"kinds\""),
    ] {
        assert!(FILE.contains(from));
        assert!(file::read(&FILE.replacen(from, to, 1)).is_err(), "{to}");
    }
}

#[test]
fn every_type_that_is_named_is_described() {
    let contract = live();
    let known = [
        "String", "bool", "u64", "i32", "usize", "Vec", "Option", "()",
    ];
    let mut named: Vec<&String> = vec![];
    for outlet in contract.outlets.values() {
        named.extend([&outlet.input, &outlet.output]);
    }
    for shape in contract.types.values() {
        match shape {
            Shape::Fields(f) => named.extend(f.values()),
            Shape::Variants(v) => named.extend(v.values().flatten()),
        }
    }
    for ty in named {
        for word in ty.split(['<', '>']).filter(|w| !w.is_empty()) {
            assert!(
                known.contains(&word) || contract.types.contains_key(word),
                "{word}"
            );
        }
    }
}

#[test]
fn no_contract_holds_a_word_of_one_product() {
    let text = FILE.to_lowercase();
    for word in ["goal", "card", "conversation", "todo", "messenger"] {
        assert!(!text.contains(word), "{word}");
    }
}

fn after(change: impl FnOnce(&mut Contract)) -> Vec<Change> {
    let old = live();
    let mut new = old.clone();
    change(&mut new);
    compare(&old, &new)
}
fn outlet<'a>(c: &'a mut Contract, name: &str) -> &'a mut OutletShape {
    c.outlets.get_mut(name).unwrap()
}
fn field(c: &mut Contract, name: &str, field: &str, ty: Option<&str>) {
    let Some(Shape::Fields(fields)) = c.types.get_mut(name) else {
        panic!("{name}");
    };
    match ty {
        Some(ty) => fields.insert(field.into(), ty.into()),
        None => fields.remove(field),
    };
}

#[test]
fn an_unchanged_contract_raises_nothing() {
    assert_eq!(after(|_| {}), []);
    assert_eq!(bump(&[]), Bump::None);
}

#[test]
fn what_is_added_raises_the_second_part() {
    type Edit = fn(&mut Contract);
    let cases: [(&str, Edit); 5] = [
        ("day.begins was added", |c| {
            let shape = c.outlets["run.ended"].clone();
            c.outlets.insert("day.begins".into(), shape);
        }),
        ("HeardIn.language was added", |c| {
            field(c, "HeardIn", "language", Some("Option<String>"))
        }),
        // Every outlet hands a plug its `Cx`, although none names it.
        ("Cx.host was added", |c| {
            field(c, "Cx", "host", Some("Option<String>"))
        }),
        ("words.heard limit_ms went from 1500 to 1600", |c| {
            outlet(c, "words.heard").limit_ms = 1600
        }),
        ("words.heard max_chars went from 32000 to 32001", |c| {
            outlet(c, "words.heard").max_chars = 32001
        }),
    ];
    for (what, edit) in cases {
        let what = what.into();
        assert_eq!(
            after(edit),
            [Change {
                bump: Bump::Minor,
                what
            }]
        );
    }
}

#[test]
fn what_is_removed_or_tightened_raises_the_first_part() {
    type Edit = fn(&mut Contract);
    let cases: [(&str, Edit); 12] = [
        ("run.ended was removed", |c| {
            c.outlets.remove("run.ended");
        }),
        ("HeardIn.words was removed", |c| {
            field(c, "HeardIn", "words", None)
        }),
        ("HeardIn.language was added and is required", |c| {
            field(c, "HeardIn", "language", Some("String"))
        }),
        ("EndedIn.session went from Option<String> to String", |c| {
            field(c, "EndedIn", "session", Some("String"))
        }),
        // Two outlets and two types away from the outlet that uses it.
        ("SourceRef.revision went from u64 to u32", |c| {
            field(c, "SourceRef", "revision", Some("u32"))
        }),
        ("words.heard limit_ms went from 1500 to 1499", |c| {
            outlet(c, "words.heard").limit_ms = 1499
        }),
        ("words.heard max_chars went from 32000 to 31999", |c| {
            outlet(c, "words.heard").max_chars = 31999
        }),
        ("act.before fallback went from Deny to GoOn", |c| {
            outlet(c, "act.before").without = "GoOn".into()
        }),
        ("act.uncertain output went from () to Look", |c| {
            outlet(c, "act.uncertain").output = "Look".into()
        }),
        ("run.ended is on trial again", |c| {
            outlet(c, "run.ended").trial = true
        }),
        ("Narrow has other variants", |c| {
            let Some(Shape::Variants(v)) = c.types.get_mut("Narrow") else {
                panic!("Narrow");
            };
            v.insert("Allow".into(), None);
        }),
        ("Look was removed", |c| {
            c.types.remove("Look");
        }),
    ];
    for (what, edit) in cases {
        let what = what.into();
        assert_eq!(
            after(edit),
            [Change {
                bump: Bump::Major,
                what
            }]
        );
    }
}

#[test]
fn an_outlet_on_trial_may_change_until_the_mark_is_taken_off() {
    let mut old = live();
    outlet(&mut old, "act.uncertain").trial = true;
    let changed = |edit: fn(&mut Contract)| {
        let mut new = old.clone();
        edit(&mut new);
        bump(&compare(&old, &new))
    };
    assert_eq!(
        changed(|c| {
            outlet(c, "act.uncertain").limit_ms = 1;
            // Only the outlet on trial uses this type.
            field(c, "UncertainIn", "tool", None);
        }),
        Bump::None
    );
    assert_eq!(
        changed(|c| {
            c.outlets.remove("act.uncertain");
            c.types.remove("UncertainIn");
        }),
        Bump::None
    );
    assert_eq!(changed(|c| field(c, "Owner", "agent", None)), Bump::Major);
    assert_eq!(
        changed(|c| outlet(c, "act.uncertain").trial = false),
        Bump::Minor
    );
}

#[test]
fn the_largest_change_decides_the_number() {
    let changes = after(|c| {
        c.outlets.remove("run.ended");
        field(c, "HeardIn", "language", Some("Option<String>"));
    });
    assert_eq!(changes.len(), 2);
    assert_eq!(bump(&changes), Bump::Major);
    for (last, raise, next) in [
        ([1, 4, 27], Bump::None, [1, 4, 28]),
        ([1, 4, 27], Bump::Minor, [1, 5, 0]),
        ([1, 4, 27], Bump::Major, [2, 0, 0]),
        ([0, 4, 27], Bump::None, [0, 4, 28]),
        ([0, 4, 27], Bump::Minor, [0, 5, 0]),
        ([0, 4, 27], Bump::Major, [0, 5, 0]),
    ] {
        assert_eq!(raise.next(last), next);
    }
}
