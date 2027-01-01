//! Rules of the skills, kits and scenarios Psyche ships as files. No crate loads the whole catalog, so a broken name
//! or link would otherwise reach a host unseen. Each pack has to stand alone, and all of them have to fit together.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use psys_method::format::{Catalog, Manifest, Proof, Scenario};
use serde_norway::Value;

type Files = BTreeMap<String, String>;

fn shipped(packs: &[String]) -> Files {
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
    walk(root, &root.join("workflows"), &mut files);
    for pack in packs {
        let root = root.join("../packs").join(pack);
        for folder in ["skills", "kits", "scenarios"] {
            let folder = root.join(folder);
            if folder.is_dir() {
                let before = files.len();
                let mut own = Files::new();
                walk(&root, &folder, &mut own);
                let count = own.len();
                files.extend(own);
                assert_eq!(
                    files.len(),
                    before + count,
                    "{pack} repeats a path of another pack"
                );
            }
        }
    }
    files
}

/// Every pack in the tree, so a new one is checked without an edit here.
fn packs() -> Vec<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../packs");
    let mut packs: Vec<_> = fs::read_dir(root)
        .unwrap()
        .flatten()
        .filter(|entry| entry.path().join("Cargo.toml").is_file())
        .map(|entry| entry.file_name().into_string().unwrap())
        .collect();
    packs.sort();
    packs
}

fn together() -> Files {
    shipped(&packs())
}

fn yaml(files: &Files, path: &str) -> Value {
    files
        .get(path)
        .and_then(|text| serde_norway::from_str(text).ok())
        .unwrap_or_default()
}

fn skills(files: &Files) -> BTreeSet<&str> {
    let pages = files.keys().filter_map(|path| {
        path.strip_prefix("skills/")?
            .strip_suffix("/SKILL.md")
            .filter(|name| !name.contains('/'))
    });
    pages.collect()
}

fn kits(files: &Files, faults: &mut Vec<String>) -> Vec<Manifest> {
    let folders: BTreeSet<_> = files
        .keys()
        .filter_map(|path| Some(path.strip_prefix("kits/")?.split_once('/')?.0))
        .collect();
    folders
        .into_iter()
        .filter_map(|kind| {
            let Some(yaml) = files.get(&format!("kits/{kind}/manifest.yaml")) else {
                faults.push(format!("{kind}: the manifest is missing"));
                return None;
            };
            Manifest::parse(kind, yaml)
                .map_err(|e| faults.push(format!("{kind}: {e}")))
                .ok()
        })
        .collect()
}

fn kit_faults(files: &Files, kits: &[Manifest]) -> Vec<String> {
    let skills = skills(files);
    let mut faults = Vec::new();
    for kit in kits {
        let kind = &kit.kind;
        if !yaml(files, &format!("kits/{kind}/config.sample.yaml")).is_mapping() {
            faults.push(format!("{kind}: the sample config is no mapping"));
        }
        for name in kit.skills.names() {
            if !skills.contains(name.as_str()) {
                faults.push(format!("{kind}: {name} is no skill"));
            }
        }
        for proof in &kit.checks.proof {
            if let Proof::Rerun(script) = proof
                && (!files.contains_key(&format!("skills/{script}"))
                    || !kit
                        .skills
                        .can_supply(script.split('/').next().unwrap(), kits))
            {
                faults.push(format!("{kind}: a run cannot rerun {script}"));
            }
        }
    }
    faults
}

fn link_faults(files: &Files, kits: &[Manifest]) -> Vec<String> {
    let skills = skills(files);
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
            for kit in kits {
                let kind = &kit.kind;
                if kit.skills.can_supply(from, kits) && !kit.skills.can_supply(to, kits) {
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
    // The coding pack owns them.
    if !files.contains_key("kits/code/manifest.yaml") {
        return faults;
    }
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

fn scenario_faults(files: &Files, kits: &[Manifest]) -> Vec<String> {
    let index = yaml(files, "workflows/index.yaml");
    let parts = |axis: &str| {
        index[axis]
            .as_sequence()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["key"].as_str())
            .filter(|key| files.contains_key(&format!("workflows/{axis}/{key}.md")))
            .collect::<Vec<_>>()
    };
    let mut faults = Vec::new();
    let catalog = Catalog {
        kits,
        how: &parts("how"),
        what: &parts("what"),
        retired: files
            .get("scenarios/retired.txt")
            .map_or("", String::as_str),
    };
    for path in files.keys() {
        let Some(id) = path
            .strip_prefix("scenarios/")
            .and_then(|name| name.strip_suffix(".yaml"))
        else {
            continue;
        };
        if let Err(e) = Scenario::parse(id, &files[path], &catalog) {
            faults.push(format!("{id}: {e}"));
        }
    }
    faults
}

fn faults(files: &Files) -> Vec<String> {
    let mut faults = Vec::new();
    let kits = kits(files, &mut faults);
    faults.extend(kit_faults(files, &kits));
    faults.extend(link_faults(files, &kits));
    faults.extend(principle_faults(files));
    faults.extend(scenario_faults(files, &kits));
    faults
}

#[test]
fn the_shipped_library_holds_together() {
    let files = together();
    assert!(
        kits(&files, &mut Vec::new()).len() >= 7
            && files.contains_key("scenarios/book-korail-train.yaml")
    );
    assert_eq!(faults(&files), Vec::<String>::new());
}

/// A product can choose one pack alone. No page may then point into another.
/// Only a list of what a kit never gives may name a skill that is elsewhere.
#[test]
fn each_pack_stands_alone() {
    let all = together();
    let known = skills(&all);
    assert!(packs().len() >= 2);
    for pack in packs() {
        let files = shipped(std::slice::from_ref(&pack));
        let kits = kits(&files, &mut Vec::new());
        let elsewhere: Vec<_> = kits
            .iter()
            .flat_map(|kit| kit.skills.never.iter().map(|name| (&kit.kind, name)))
            .filter(|(_, name)| known.contains(name.as_str()))
            .map(|(kind, name)| format!("{kind}: {name} is no skill"))
            .collect();
        let mut found = faults(&files);
        found.retain(|fault| !elsewhere.contains(fault));
        assert_eq!(found, Vec::<String>::new(), "{pack}");
    }
}

#[test]
fn each_broken_rule_is_named() {
    let whole = together();
    // (file, text to replace, replacement, fault). An empty text to replace appends.
    let edits = [
        (
            "kits/timetable/manifest.yaml",
            "entry: [timetable-lookup]",
            "entry: []",
            "empty entry skills",
        ),
        (
            "kits/image/manifest.yaml",
            "never: []",
            "never: [123]",
            "invalid string",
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
            "playbook reference",
        ),
        (
            "kits/image/manifest.yaml",
            "kind: image",
            "kind: other",
            "kit folder",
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
            "duplicate list item",
        ),
        (
            "kits/image/manifest.yaml",
            "never: []",
            "never: none",
            "invalid list",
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
            "rerun skill",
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
            "file name or retired ID",
        ),
        (
            "scenarios/retired.txt",
            "",
            "\nbook-korail-train\n",
            "retired ID",
        ),
        (
            "scenarios/compare-household-goods.yaml",
            "how: review",
            "how: no-such",
            "playbook reference",
        ),
        (
            "scenarios/compare-household-goods.yaml",
            "kits: []",
            "kits: [no-such]",
            "kit reference",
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
    let mut files = together();
    let kit = files.get_mut("kits/image/manifest.yaml").unwrap();
    *kit = kit.replacen(", image-judge]", "]", 1).replacen(
        "on_request: []",
        "on_request: [image-judge]",
        1,
    );
    assert!(kit.contains("on_request: [image-judge]"));
    assert_eq!(faults(&files), Vec::<String>::new());
}
