//! Rules of the skills, kits and scenarios Psyche ships as files. No crate loads the whole catalog, so a broken name
//! or link would otherwise reach a host unseen.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde_norway::Value;

type Files = BTreeMap<String, String>;

const LISTS: [&str; 4] = ["entry", "listed", "on_request", "never"];

fn shipped() -> Files {
    fn walk(root: &Path, dir: &Path, files: &mut Files) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.file_name().unwrap() == "node_modules" {
                continue;
            }
            if path.is_dir() {
                walk(root, &path, files);
            } else {
                let name = path.strip_prefix(root).unwrap().to_str().unwrap();
                let text = String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned();
                files.insert(name.to_owned(), text);
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Files::new();
    for folder in ["skills", "kits", "scenarios", "workflows"] {
        walk(root, &root.join(folder), &mut files);
    }
    files
}

fn yaml(files: &Files, path: &str) -> Value {
    files
        .get(path)
        .and_then(|text| serde_norway::from_str(text).ok())
        .unwrap_or_default()
}

fn names(value: &Value) -> Vec<&str> {
    let items = value.as_sequence().into_iter().flatten();
    items.filter_map(Value::as_str).collect()
}

fn skills(files: &Files) -> BTreeSet<&str> {
    let pages = files.keys().filter_map(|path| {
        path.strip_prefix("skills/")?
            .strip_suffix("/SKILL.md")
            .filter(|name| !name.contains('/'))
    });
    pages.collect()
}

fn kits(files: &Files) -> BTreeMap<&str, Value> {
    let folders = files
        .keys()
        .filter_map(|path| Some(path.strip_prefix("kits/")?.split_once('/')?.0));
    folders
        .map(|kind| (kind, yaml(files, &format!("kits/{kind}/manifest.yaml"))))
        .collect()
}

/// Whether some run of the kit can open the skill, a requested one included.
fn gives(kind: &str, skill: &str, kits: &BTreeMap<&str, Value>) -> bool {
    let holds = |kit: &Value, list: &str| names(&kit["skills"][list]).contains(&skill);
    let kit = &kits[kind];
    if holds(kit, "never") {
        return false;
    }
    if ["entry", "on_request", "listed"]
        .iter()
        .any(|list| holds(kit, list))
    {
        return true;
    }
    kit["skills"]["listed"].as_str() == Some("all")
        && !kits
            .iter()
            .any(|(other, kit)| *other != kind && holds(kit, "entry"))
}

fn kit_faults(files: &Files) -> Vec<String> {
    let (skills, kits) = (skills(files), kits(files));
    let mut faults = Vec::new();
    for (kind, kit) in &kits {
        if kit["kind"].as_str() != Some(kind) {
            faults.push(format!("{kind}: the manifest does not declare this kind"));
        }
        if !yaml(files, &format!("kits/{kind}/config.sample.yaml")).is_mapping() {
            faults.push(format!("{kind}: the sample config is no mapping"));
        }
        if names(&kit["skills"]["entry"]).is_empty() {
            faults.push(format!("{kind}: no entry skill"));
        }
        let mut seen = BTreeSet::new();
        for list in LISTS {
            let value = &kit["skills"][list];
            if !value.is_sequence() && !(list == "listed" && value.as_str() == Some("all")) {
                faults.push(format!("{kind}: {list} is no list"));
            }
            if value
                .as_sequence()
                .is_some_and(|items| items.iter().any(|name| !name.is_string()))
            {
                faults.push(format!("{kind}: {list} holds something other than a name"));
            }
            for name in names(value) {
                if !skills.contains(name) {
                    faults.push(format!("{kind}: {name} is no skill"));
                }
                if !seen.insert(name) {
                    faults.push(format!("{kind}: {name} is listed twice"));
                }
            }
        }
        for proof in kit["checks"]["proof"].as_sequence().into_iter().flatten() {
            let Some(script) = proof["rerun"].as_str() else {
                continue;
            };
            let skill = script.split('/').next().unwrap();
            if !files.contains_key(&format!("skills/{script}")) || !gives(kind, skill, &kits) {
                faults.push(format!("{kind}: a run cannot rerun {script}"));
            }
        }
    }
    faults
}

fn link_faults(files: &Files) -> Vec<String> {
    let (skills, kits) = (skills(files), kits(files));
    let mut faults = Vec::new();
    for (page, text) in files {
        if !page.starts_with("skills/") || !page.ends_with(".md") {
            continue;
        }
        let from = page.split('/').nth(1).unwrap();
        for word in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-')) {
            let named = word
                .strip_prefix("principle-")
                .is_some_and(|rest| rest.contains('-') && !rest.ends_with('-'));
            if named && !skills.contains(word) {
                faults.push(format!("{page} names {word}, which is no skill"));
            }
        }
        for rest in text.split("](").skip(1) {
            let link = rest.split([')', '#', ' ']).next().unwrap();
            if !(link.starts_with("./") || link.starts_with("../")) || link.contains('<') {
                continue;
            }
            let Some(target) = resolve(page, link) else {
                faults.push(format!("{page} links outside the library: {link}"));
                continue;
            };
            let folder = format!("{target}/");
            if !files.contains_key(&target) && !files.keys().any(|path| path.starts_with(&folder)) {
                faults.push(format!("{page} links to {link}, which is not there"));
                continue;
            }
            let Some(to) = target.strip_prefix("skills/") else {
                continue;
            };
            let to = to.split('/').next().unwrap();
            for kind in kits.keys() {
                if gives(kind, from, &kits) && !gives(kind, to, &kits) {
                    faults.push(format!(
                        "{page} links to {to}, which no {kind} run is given"
                    ));
                }
            }
        }
    }
    faults
}

fn resolve(page: &str, link: &str) -> Option<String> {
    let mut path: Vec<&str> = page.split('/').collect();
    path.pop();
    for part in link.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(path.pop()?),
            name => path.push(name),
        }
    }
    Some(path.join("/"))
}

fn principle_faults(files: &Files) -> Vec<String> {
    let mut faults = Vec::new();
    let principles: Vec<&str> = skills(files)
        .into_iter()
        .filter(|name| name.starts_with("principle-"))
        .collect();
    if principles.len() != 24 {
        faults.push(format!("{} principles instead of 24", principles.len()));
    }
    for name in principles {
        let text = &files[&format!("skills/{name}/SKILL.md")];
        let parts = text
            .strip_prefix("---\n")
            .and_then(|text| text.split_once("\n---\n"));
        let (front, body) = parts.unwrap_or_default();
        let front: Value = serde_norway::from_str(front).unwrap_or_default();
        let described = front["description"]
            .as_str()
            .is_some_and(|text| !text.trim().is_empty());
        if front["name"].as_str() != Some(name) || !described || body.trim().is_empty() {
            faults.push(format!("{name}: a name, description or body is missing"));
        }
    }
    faults
}

fn scenario_faults(files: &Files) -> Vec<String> {
    let index = yaml(files, "workflows/index.yaml");
    let part = |axis: &str, key: &Value| {
        let entries = index[axis].as_sequence().into_iter().flatten();
        entries.map(|entry| &entry["key"]).any(|known| known == key)
            && key
                .as_str()
                .is_some_and(|key| files.contains_key(&format!("workflows/{axis}/{key}.md")))
    };
    let kits = kits(files);
    let retired: Vec<&str> = files["scenarios/retired.txt"].lines().collect();
    let mut faults = Vec::new();
    for path in files.keys() {
        let Some(id) = path
            .strip_prefix("scenarios/")
            .and_then(|name| name.strip_suffix(".yaml"))
        else {
            continue;
        };
        let scenario = yaml(files, path);
        if scenario["id"].as_str() != Some(id) || retired.contains(&id) {
            faults.push(format!("{id}: the ID is not the file name, or is retired"));
        }
        let (how, what) = (&scenario["playbook"]["how"], &scenario["playbook"]["what"]);
        if !part("how", how) || !(what.is_null() || part("what", what)) {
            faults.push(format!("{id}: the playbook does not exist"));
        }
        if !scenario["kits"].is_sequence()
            || names(&scenario["kits"])
                .iter()
                .any(|kit| !kits.contains_key(kit))
        {
            faults.push(format!("{id}: a kit does not exist"));
        }
    }
    faults
}

fn faults(files: &Files) -> Vec<String> {
    [kit_faults, link_faults, principle_faults, scenario_faults]
        .iter()
        .flat_map(|check| check(files))
        .collect()
}

#[test]
fn the_shipped_library_holds_together() {
    let files = shipped();
    assert!(kits(&files).len() >= 7 && files.contains_key("scenarios/book-korail-train.yaml"));
    assert_eq!(faults(&files), Vec::<String>::new());
}

#[test]
fn each_broken_rule_is_named() {
    let whole = shipped();
    // (file, text to replace, replacement, fault). An empty text to replace appends.
    let edits = [
        (
            "kits/timetable/manifest.yaml",
            "entry: [timetable-lookup]",
            "entry: []",
            "no entry skill",
        ),
        (
            "kits/image/manifest.yaml",
            "never: []",
            "never: [123]",
            "other than a name",
        ),
        (
            "skills/tdd/SKILL.md",
            "",
            "[x](../image-judge/SKILL.md)",
            "no code run is given",
        ),
        (
            "workflows/index.yaml",
            "key: review\n",
            "key: reviewed\n",
            "playbook does not exist",
        ),
        (
            "kits/image/manifest.yaml",
            "kind: image",
            "kind: other",
            "does not declare",
        ),
        (
            "kits/image/manifest.yaml",
            "image-rent-gpu",
            "no-such",
            "no-such is no skill",
        ),
        (
            "kits/image/manifest.yaml",
            "never: []",
            "never: [image-judge]",
            "listed twice",
        ),
        (
            "kits/image/manifest.yaml",
            "never: []",
            "never: none",
            "never is no list",
        ),
        (
            "kits/image/manifest.yaml",
            "scripts/check.mjs",
            "scripts/gone.mjs",
            "cannot rerun",
        ),
        (
            "kits/image/manifest.yaml",
            "image-judge/scripts/check.mjs",
            "timetable-lookup/scripts/check.mjs",
            "cannot rerun",
        ),
        (
            "skills/tdd/SKILL.md",
            "",
            "[x](../no-such/SKILL.md)",
            "is not there",
        ),
        (
            "skills/tdd/SKILL.md",
            "",
            "[x](../../../x.md)",
            "outside the library",
        ),
        (
            "skills/tdd/SKILL.md",
            "",
            "principle-no-such-rule",
            "names principle-no-such-rule",
        ),
        (
            "skills/tdd/SKILL.md",
            "",
            "[x](../recall/SKILL.md)",
            "no code run is given",
        ),
        (
            "skills/principle-prove-it-works/SKILL.md",
            "description:",
            "about:",
            "description or body",
        ),
        (
            "scenarios/book-korail-train.yaml",
            "id: book-korail-train",
            "id: other",
            "not the file name",
        ),
        (
            "scenarios/retired.txt",
            "",
            "\nbook-korail-train\n",
            "is retired",
        ),
        (
            "scenarios/compare-household-goods.yaml",
            "how: review",
            "how: no-such",
            "playbook does not exist",
        ),
        (
            "scenarios/compare-household-goods.yaml",
            "kits: []",
            "kits: [no-such]",
            "kit does not exist",
        ),
    ];
    for (path, from, to, fault) in edits {
        let mut files = whole.clone();
        let text = files.get_mut(path).unwrap();
        if from.is_empty() {
            text.push_str(to);
        } else {
            assert!(text.contains(from), "{path}: {from}");
            *text = text.replacen(from, to, 1);
        }
        let found = faults(&files);
        assert!(
            found.iter().any(|f| f.contains(fault)),
            "{path}: {to}: {found:?}"
        );
    }
    for (path, fault) in [
        ("kits/image/config.sample.yaml", "sample config"),
        ("kits/image/manifest.yaml", "image: the manifest"),
        ("skills/principle-prove-it-works/SKILL.md", "23 principles"),
    ] {
        let mut files = whole.clone();
        files.remove(path).unwrap();
        let found = faults(&files);
        assert!(found.iter().any(|f| f.contains(fault)), "{path}: {found:?}");
    }
}

#[test]
fn a_requested_skill_can_supply_a_check() {
    let mut files = shipped();
    let kit = files.get_mut("kits/image/manifest.yaml").unwrap();
    *kit = kit.replacen(", image-judge]", "]", 1).replacen(
        "on_request: []",
        "on_request: [image-judge]",
        1,
    );
    assert!(kit.contains("on_request: [image-judge]"));
    assert_eq!(kit_faults(&files), Vec::<String>::new());
}
