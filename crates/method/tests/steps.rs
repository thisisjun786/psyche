// SPDX-License-Identifier: AGPL-3.0-only
//! A method says what each step hands on and which step may be left out.
use psys_method::{Asset, Error, Library, Package, Publisher, format};
use psys_outlets::envelope::{Proof, Slot};

const STEPS: &str = r#"
steps:
  - id: research
    task: List the prices
    gives: [{name: prices, fields: [item, source]}]
  - id: proofread
    task: Look for typing errors
    needs: [research]
    done_when: ["No typing errors are left"]
    optional: true
  - id: send
    task: Send the letter
    needs: [research, proofread]
    done_when: ["The office confirmed it (receipt)"]
    outward: true
"#;

fn method(steps: Option<&str>) -> Result<Vec<psys_outlets::envelope::Step>, Error> {
    let page = "---\nname: letter\ndescription: Write a letter\n---\nAsk first.";
    let files = [("SKILL.md", Some(page)), ("steps.yaml", steps)];
    let files = files
        .into_iter()
        .filter_map(|(name, text)| Some((name.to_owned(), Asset::from(text?.as_bytes().to_vec()))));
    let mut library = Library::default();
    library.install(Publisher::Team, Package::index("letter", files.collect())?)?;
    library.select("desk", "letter")?.steps()
}

#[test]
fn a_method_brings_its_steps_and_one_without_them_brings_none() {
    assert!(method(None).unwrap().is_empty());
    let steps = method(Some(STEPS)).unwrap();
    assert_eq!(steps[0].gives, [Slot::form("prices", &["item", "source"])]);
    let optional: Vec<_> = steps.iter().map(|step| step.optional).collect();
    assert_eq!(optional, [false, true, false], "required unless it says so");
    assert!(steps[2].outward);
    assert_eq!(steps[2].criteria[0].proof, Proof::Receipt);
}

#[test]
fn a_fault_in_the_steps_is_named_with_its_step() {
    for (old, new, says) in [
        (
            "needs: [research]",
            "needs: [price]",
            r#"step "proofread" needs "price", which is no step above it"#,
        ),
        (
            "id: send",
            "id: research",
            r#"step "research" is there twice"#,
        ),
        (
            " (receipt)",
            "",
            r#"step "send" acts outside and has no (receipt) line"#,
        ),
        (
            "    gives: [{name: prices, fields: [item, source]}]\n",
            "",
            r#"step "research" names no output"#,
        ),
        (
            "[item, source]",
            "[item, item]",
            r#"step "research" has a fault: invalid duplicate list item"#,
        ),
        (
            "[item, source]",
            "[]",
            r#"step "research" has a fault: invalid empty fields"#,
        ),
        (
            "optional: true",
            "optional: maybe",
            r#"step "proofread" has a fault: invalid boolean"#,
        ),
        ("    task: Send the letter\n", "", "missing field task"),
        ("optional:", "skippable:", "invalid unknown field"),
    ] {
        assert!(STEPS.contains(old), "{old}");
        let error = method(Some(&STEPS.replacen(old, new, 1))).unwrap_err();
        let text = error.to_string();
        assert!(
            text.starts_with("steps.yaml: ") && text.contains(says),
            "{text}"
        );
    }
    assert!(format::steps("steps: []").is_err());
}
