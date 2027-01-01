//! The native design map against output recorded from the pinned toolkit
//! (`tests/design_map/record.mjs`), on a map from a product unrelated to Psyche.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs, io};

use psys_method::design_map::{
    Checkout, Decision, DecisionKind, DesignMap, Dialogue, Error, Format, Issue, Proof, Status,
};
use psys_method::kit::{Check, Evidence, Judgment, Scenario};
use serde_json::{Value, json};

const DRAFT: &str = "berths/assign-by-draft";
const LIST: &str = "berths/waiting-list";

fn fixture(name: &str) -> String {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/design_map");
    fs::read_to_string(folder.join(name)).unwrap()
}

/// A repository held in memory. Folders exist through the files below them.
#[derive(Clone)]
struct Harbor(BTreeMap<String, String>);

impl Harbor {
    fn new() -> Self {
        let files = [
            (".design-map/map.json", fixture("map.json")),
            (".design-map/decisions.json", fixture("decisions.json")),
            (
                ".design-map/evidence/tide-tables.json",
                fixture("evidence/tide-tables.json"),
            ),
            ("Cargo.toml", fixture("workspace.txt")),
            ("crates/berths/Cargo.toml", String::new()),
            ("crates/tides/Cargo.toml", String::new()),
            ("crates/notes/README.md", String::new()),
            ("apps/desk/main.rs", String::new()),
            ("docs/README.md", String::new()),
        ];
        Self(files.map(|(path, text)| (path.into(), text)).into())
    }
    fn load(&self) -> Result<DesignMap, Error> {
        DesignMap::load(self)
    }
    fn write(&mut self, map: &DesignMap) {
        self.0.insert(".design-map/map.json".into(), map.map_json());
        self.0
            .insert(".design-map/decisions.json".into(), map.decisions_json());
    }
}

impl Checkout for Harbor {
    fn read(&self, path: &str) -> io::Result<Option<String>> {
        Ok(self.0.get(path).cloned())
    }
    fn exists(&self, path: &str) -> bool {
        self.0.contains_key(path) || !self.list(path).unwrap().is_empty()
    }
    fn list(&self, path: &str) -> io::Result<Vec<String>> {
        let below = format!("{path}/");
        let names = self.0.keys().filter_map(|file| file.strip_prefix(&below));
        let names: BTreeSet<_> = names.filter_map(|rest| rest.split('/').next()).collect();
        Ok(names.into_iter().map(String::from).collect())
    }
}

fn decision(value: Value) -> Decision {
    Decision::parse(&value.to_string()).unwrap()
}

fn settled() -> Decision {
    decision(json!({
        "id": "order-book", "kind": "decided", "date": "2026-02-12", "title": "Rescue boats first",
        "now": "A rescue boat takes the next berth it fits.", "item_ids": [LIST]
    }))
}

#[test]
fn another_products_map_renders_exactly_as_the_pinned_toolkit_did() {
    let map = Harbor::new().load().unwrap();
    assert_eq!(map.crates(), 3);
    assert_eq!(map.summary(), fixture("expected/summary.md"));
    assert_eq!(map.list(), fixture("expected/list.txt"));
    for item in &map.map().items {
        for (format, name) in [(Format::Issue, "issue"), (Format::Agent, "agent")] {
            let file = format!("expected/{}.{name}.md", item.id.replace('/', "."));
            assert_eq!(
                map.brief(&item.id, format).unwrap(),
                fixture(&file),
                "{file}"
            );
        }
    }
    assert_eq!(map.map_json(), fixture("map.json"));
    assert_eq!(map.decisions_json(), fixture("decisions.json"));
}

#[test]
fn every_map_the_pinned_toolkit_refused_is_refused_for_the_same_reasons() {
    let cases: Vec<Value> = serde_json::from_str(&fixture("refusals.json")).unwrap();
    assert!(cases.len() >= 90);
    for case in cases {
        let at = case["at"].as_str().unwrap();
        let (file, pointer) = match at.strip_prefix("evidence/") {
            Some(rest) => {
                let (id, rest) = rest.split_once('/').unwrap_or((rest, ""));
                (format!("evidence/{id}"), rest)
            }
            None => {
                let (file, rest) = at.split_once('/').unwrap();
                (file.into(), rest)
            }
        };
        let mut harbor = Harbor::new();
        let text = harbor
            .0
            .get_mut(&format!(".design-map/{file}.json"))
            .unwrap();
        let mut value: Value = serde_json::from_str(text).unwrap();
        let (parent, key) = pointer.rsplit_once('/').unwrap_or(("", pointer));
        let parent = if parent.is_empty() {
            String::new()
        } else {
            format!("/{parent}")
        };
        match (pointer, case.get("set")) {
            ("", Some(new)) => value = new.clone(),
            (_, new) => match (value.pointer_mut(&parent).unwrap(), new) {
                (Value::Object(object), Some(new)) => {
                    object.insert(key.into(), new.clone());
                }
                (Value::Object(object), None) => {
                    object.shift_remove(key).unwrap();
                }
                (owner, new) => owner[key.parse::<usize>().unwrap()] = new.unwrap().clone(),
            },
        }
        *text = value.to_string();
        let Err(Error::Refused(found)) = harbor.load() else {
            panic!("accepted {at}: {:?}", case.get("set"));
        };
        assert_eq!(json!(found), case["errors"], "{at}");
    }
}

const MOVES: &str = "item(access/desk-only-moves)";
const KNOWN: &str = "0123abc";

/// A host that can look up commits and code, like the `psyche-design-map` program.
struct Searched(Harbor);
impl Checkout for Searched {
    fn read(&self, path: &str) -> io::Result<Option<String>> {
        self.0.read(path)
    }
    fn exists(&self, path: &str) -> bool {
        self.0.exists(path)
    }
    fn list(&self, path: &str) -> io::Result<Vec<String>> {
        self.0.list(path)
    }
    fn has_commit(&self, sha: &str) -> Option<bool> {
        Some(sha == KNOWN)
    }
    fn has_code(&self, pattern: &str) -> Option<bool> {
        let pattern = regex::Regex::new(pattern).unwrap();
        let mut code = self.0.0.iter().filter(|(path, _)| path.ends_with(".rs"));
        Some(code.any(|(_, text)| text.lines().any(|line| pattern.is_match(line))))
    }
}

/// The faults of the fixture after an edit to its verified card, or none.
fn faults(searched: bool, edit: impl FnOnce(&mut Value)) -> Vec<String> {
    let mut raw: Value = serde_json::from_str(&fixture("map.json")).unwrap();
    edit(&mut raw["items"][2]);
    let mut harbor = Harbor::new();
    harbor
        .0
        .insert(".design-map/map.json".into(), raw.to_string());
    let code = "struct Move { asked_by: u8 }\n#[test]\nfn a_skipper_moves_nothing() {}";
    harbor.0.insert("apps/desk/main.rs".into(), code.into());
    let loaded = match searched {
        true => DesignMap::load(&Searched(harbor)),
        false => harbor.load(),
    };
    match loaded {
        Ok(_) => Vec::new(),
        Err(Error::Refused(faults)) => faults,
        Err(other) => panic!("{other}"),
    }
}

#[test]
fn a_proof_needs_a_commit_that_exists() {
    let zeros = "0".repeat(40);
    let invented = "1".repeat(40);
    let commit =
        |searched, sha: &str| faults(searched, |card| card["proof"]["commit"] = json!(sha));
    let fault = |sha: &str| [format!("{MOVES}.proof.commit: no such commit ({sha})")];
    assert_eq!(commit(false, &zeros), fault(&zeros));
    assert_eq!(commit(true, &zeros), fault(&zeros));
    assert_eq!(commit(true, &invented), fault(&invented));
    assert!(commit(true, KNOWN).is_empty());
    // A host that cannot look does not guess, and another repository is not searched.
    assert!(commit(false, &invented).is_empty());
    let elsewhere = faults(true, |card| {
        card["proof"]["commit"] = json!(invented);
        card["target_repo"] = json!("example/lighthouse");
    });
    assert!(elsewhere.is_empty());
}

#[test]
fn a_proof_that_reports_a_failure_is_refused() {
    let proof = |text: &str| faults(false, |card| card["proof"]["evidence"] = json!(text));
    for text in [
        "0 passed, 1 failed",
        "0 passed",
        "12 passed, 1 failed in 3s",
        "12 passed; 1,204 failed; 0 ignored",
        "2 tests failed",
        "test result: FAILED. 3 passed",
    ] {
        let fault = format!("{MOVES}.proof.evidence: reports a failed check");
        assert_eq!(proof(text), [fault], "{text}");
    }
    for text in [
        "12 passed, 0 failed",
        "10 passed, 0 skipped",
        "12 passed. Doctests: 0 passed",
        "Recovery of 4 failed stores passed",
        "Five breaks, each failed a test. 12 passed",
    ] {
        assert!(proof(text).is_empty(), "{text}");
    }
}

#[test]
fn a_verified_card_names_only_tests_and_code_that_exist() {
    let line = |searched, status: &str, text: &str| {
        faults(searched, |card| {
            card["status"] = json!(status);
            card["current_gap"] = json!("Not built.");
            card["done_when"][0] = json!(text);
        })
    };
    for (text, kind, name) in [
        ("no_such_test (test)", "test", "no_such_test"),
        (
            "Moves nothing: `no_such_test` (test)",
            "test",
            "no_such_test",
        ),
        ("no_such_test passes (test)", "name", "no_such_test"),
        // A field is no test, and neither is the start of a longer name.
        ("It holds: asked_by (test)", "test", "asked_by"),
        (
            "It holds: a_skipper_moves (test)",
            "test",
            "a_skipper_moves",
        ),
    ] {
        let fault = format!("{MOVES}.done_when: no {kind} \"{name}\" in the code: {text}");
        assert_eq!(line(true, "verified", text), [fault], "{text}");
        // Tests may be named before they are written.
        assert!(line(true, "in_progress", text).is_empty(), "{text}");
        assert!(line(false, "verified", text).is_empty(), "{text}");
    }
    for text in [
        "a_skipper_moves_nothing (test)",
        "Moves nothing: `desk::a_skipper_moves_nothing()` (test)",
        "asked_by와 이름이 기록에 남는다 (test)",
        "A skipper request changes no berth (test)",
    ] {
        assert!(line(true, "verified", text).is_empty(), "{text}");
    }
}

#[test]
fn a_started_or_verified_card_needs_an_issue() {
    let empty = |status: &str| {
        faults(false, |card| {
            card["status"] = json!(status);
            card["current_gap"] = json!("Not built.");
            card["issues"] = json!([]);
        })
    };
    for status in ["verified", "in_progress"] {
        let fault = format!("{MOVES}.issues: {status} status requires at least one issue");
        assert_eq!(empty(status), [fault]);
    }
    for status in ["planned", "shallow"] {
        assert!(empty(status).is_empty(), "{status}");
    }
}

/// The program itself, in a real Git checkout.
#[test]
fn the_program_looks_up_commits_and_tests_with_git() {
    let root = env::temp_dir().join(format!("psyche-design-map-git-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let git = |args: &[&str]| {
        let identity = [
            "-c",
            "user.name=t",
            "-c",
            "user.email=t",
            "-c",
            "commit.gpgsign=false",
        ];
        let mut git = Command::new("git");
        let output = git.arg("-C").arg(&root).args(identity).args(args).output();
        let output = output.unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    for (path, text) in Harbor::new().0 {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fs::write(root.join("apps/desk/main.rs"), "fn a_real_test() {}\n").unwrap();
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "start"]);
    let head = git(&["rev-parse", "HEAD"]);
    let check = |commit: &str, line: &str| {
        let mut raw: Value = serde_json::from_str(&fixture("map.json")).unwrap();
        raw["items"][2]["proof"]["commit"] = json!(commit);
        raw["items"][2]["done_when"][0] = json!(line);
        fs::write(root.join(".design-map/map.json"), raw.to_string()).unwrap();
        let mut program = Command::new(env!("CARGO_BIN_EXE_psyche-design-map"));
        let output = program
            .args(["check", "--dir"])
            .arg(&root)
            .output()
            .unwrap();
        let text = String::from_utf8(output.stderr).unwrap();
        (output.status.success(), text)
    };
    assert_eq!(check(&head, "a_real_test (test)"), (true, String::new()));
    assert_eq!(
        check(&head[..9], "a_real_test (test)"),
        (true, String::new())
    );
    let (ok, text) = check(&"1".repeat(40), "a_missing_test (test)");
    assert!(!ok);
    assert!(text.contains("no such commit"), "{text}");
    assert!(text.contains("no test \"a_missing_test\""), "{text}");
    fs::remove_dir_all(&root).unwrap();
}

/// Kept out of the recorded cases, whose file must not hold such text.
#[test]
fn private_paths_and_hosts_are_refused_in_text_and_live_paths() {
    let home = format!("/{}/skipper/notes", "Users");
    let host = format!("see quay.ts.{} now", "net");
    let item = "item(berths/assign-by-draft)";
    let text = "contains forbidden private path, domain, or email";
    for (field, value, fault) in [
        ("scene", json!(home), format!("{item}.scene: {text}")),
        ("scene", json!(host), format!("{item}.scene: {text}")),
        (
            "live_paths",
            json!([home]),
            format!("{item}.live_paths: contains forbidden private info"),
        ),
    ] {
        let mut harbor = Harbor::new();
        let map = harbor.0.get_mut(".design-map/map.json").unwrap();
        let mut edited: Value = serde_json::from_str(map).unwrap();
        edited["items"][0][field] = value;
        *map = edited.to_string();
        let Err(Error::Refused(found)) = harbor.load() else {
            panic!("accepted private text in {field}");
        };
        assert_eq!(found, [fault]);
    }
}

#[test]
fn missing_or_broken_files_are_named() {
    for (path, text, fault) in [
        (".design-map/map.json", None, "Missing required file"),
        (".design-map/decisions.json", None, "Missing required file"),
        (".design-map/map.json", Some("{"), "Invalid JSON"),
        ("Cargo.toml", None, "missing Cargo.toml"),
        ("Cargo.toml", Some("[package]"), "[workspace] section"),
        ("Cargo.toml", Some("[workspace]\nmembers = []"), "is empty"),
        (".design-map/evidence/Tide.json", Some("{}"), "filename id"),
    ] {
        let mut harbor = Harbor::new();
        match text {
            Some(text) => harbor.0.insert(path.into(), text.into()),
            None => harbor.0.remove(path),
        };
        let error = harbor.load().unwrap_err().to_string();
        assert!(error.contains(fault), "{path}: {error}");
    }
}

#[test]
fn psyches_own_map_passes_without_the_external_toolkit() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let run = |args: &[&str]| {
        // An empty PATH leaves no Node, Git or network client to fall back on.
        let output = Command::new(env!("CARGO_BIN_EXE_psyche-design-map"))
            .args(args)
            .arg("--dir")
            .arg(&root)
            .env("PATH", "")
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        text
    };
    assert!(run(&["check"]).contains("OK"));
    let brief = run(&["brief", "larnax/design-map-integration", "--agent"]);
    assert!(brief.contains("Pre-Code Gate"));
    let doc = env::temp_dir().join(format!("psyche-design-map-{}.md", std::process::id()));
    let path = doc.to_str().unwrap();
    run(&["doc", "--doc", path]);
    run(&["check", "--check-doc", "--doc", path]);
    let summary = fs::read_to_string(&doc).unwrap();
    fs::remove_file(&doc).unwrap();
    assert!(summary.contains("larnax/design-map-integration"));
    for (file, text) in [
        ("map.json", DesignMap::map_json as fn(&_) -> _),
        ("decisions.json", DesignMap::decisions_json),
    ] {
        let path = root.join(".design-map").join(file);
        let map = DesignMap::load(&Folder(root.clone())).unwrap();
        assert_eq!(text(&map), fs::read_to_string(path).unwrap(), "{file}");
    }
}

struct Folder(PathBuf);
impl Checkout for Folder {
    fn read(&self, path: &str) -> io::Result<Option<String>> {
        Ok(fs::read_to_string(self.0.join(path)).ok())
    }
    fn exists(&self, path: &str) -> bool {
        self.0.join(path).exists()
    }
    fn list(&self, path: &str) -> io::Result<Vec<String>> {
        let entries = fs::read_dir(self.0.join(path))?;
        entries
            .map(|e| Ok(e?.file_name().into_string().unwrap()))
            .collect()
    }
}

#[test]
fn a_card_with_an_open_gate_cannot_open_or_link_an_issue() {
    let mut harbor = Harbor::new();
    let map = harbor.load().unwrap();
    let needs_dialogue = |map: &DesignMap| matches!(map.issue(LIST, None), Err(Error::DialogueNeeded(id)) if id == LIST);
    assert!(needs_dialogue(&map));
    assert!(matches!(
        map.link_issue(&harbor, LIST, 31),
        Err(Error::DialogueNeeded(_))
    ));

    // Settling the gate is not yet the owner's word that the dialogue is over.
    let map = map.record(&harbor, &settled(), false).unwrap();
    assert!(needs_dialogue(&map));
    let map = map.record(&harbor, &settled(), true).unwrap();
    let Issue::Draft(draft) = map.issue(LIST, None).unwrap() else {
        panic!("a draft was expected");
    };
    assert_eq!(draft.title, "feat(berths): waiting-list");
    assert_eq!(draft.repo, "example/harbor");
    assert_eq!(draft.milestones, ["2.0.0", "Winter", "winter"]);
    assert!(draft.body.contains("Rescue boats first"));
    assert!(matches!(
        map.issue(LIST, Some("정박")),
        Err(Error::Invalid("issue title"))
    ));

    let map = map.link_issue(&harbor, LIST, 31).unwrap();
    let map = map.link_issue(&harbor, LIST, 31).unwrap();
    harbor.write(&map);
    let linked = Issue::Linked {
        repo: "example/harbor".into(),
        numbers: vec![31],
    };
    assert_eq!(harbor.load().unwrap().issue(LIST, None).unwrap(), linked);
}

#[test]
fn a_decision_reaches_the_feed_and_the_card_together() {
    let harbor = Harbor::new();
    let map = harbor.load().unwrap();
    let new = decision(json!({
        "id": "stay-margin", "kind": "changed", "date": "2026-02-11", "title": "Whole stay plus margin",
        "was": "Depth is checked for every hour of the stay.",
        "now": "Depth is checked with half a metre to spare.", "item_ids": [DRAFT]
    }));
    let next = map.record(&harbor, &new, true).unwrap();
    assert_eq!(next.decisions().last(), Some(&new));
    let lines = &next.item(DRAFT).unwrap().decision_lines;
    assert_eq!(lines.len(), 1, "the overturned line is replaced");
    assert_eq!(lines[0].line, new.now);

    let mut rewritten = new.clone();
    rewritten.now = "Depth is not checked.".into();
    assert!(matches!(
        next.record(&harbor, &rewritten, false),
        Err(Error::Recorded(_))
    ));
}

#[test]
fn a_title_too_long_for_a_card_line_is_shortened_there_only() {
    let harbor = Harbor::new();
    let map = harbor.load().unwrap();
    for (title, name) in [
        ("t".repeat(60), "t".repeat(60)),
        ("t".repeat(80), format!("{}…", "t".repeat(59))),
        ("🚢".repeat(40), format!("{}…", "🚢".repeat(29))),
    ] {
        let mut entry = settled();
        entry.title = title;
        let next = map.record(&harbor, &entry, true).unwrap();
        assert_eq!(next.decisions().last().unwrap().title, entry.title);
        let lines = &next.item(LIST).unwrap().decision_lines;
        assert_eq!(lines.last().unwrap().name, name);
        let again = next.record(&harbor, &entry, true).unwrap();
        assert_eq!(again.map_json(), next.map_json());
    }
}

#[test]
fn repeating_an_overturned_decision_does_not_bring_its_line_back() {
    const OTHER: &str = "access/desk-only-moves";
    let harbor = Harbor::new();
    let entry = |id: &str, was: Option<&str>, now: &str, cards: &[&str]| {
        let mut entry = json!({
            "id": id, "kind": "decided", "date": "2026-02-14", "title": id, "now": now, "item_ids": cards
        });
        if let Some(was) = was {
            entry["kind"] = json!("changed");
            entry["was"] = json!(was);
        }
        decision(entry)
    };
    let first = entry("first", None, "Half a metre.", &[DRAFT, OTHER]);
    let second = entry("second", Some("Half a metre."), "One metre.", &[DRAFT]);
    let third = entry("third", Some("One metre."), "Half a metre.", &[DRAFT]);
    let lines = |map: &DesignMap, id: &str| -> Vec<String> {
        let card = map.item(id).unwrap();
        card.decision_lines.iter().map(|l| l.name.clone()).collect()
    };
    let record = |map: &DesignMap, entry| map.record(&harbor, entry, false).unwrap();

    let map = record(&record(&harbor.load().unwrap(), &first), &second);
    let again = record(&map, &first);
    assert_eq!(again.map_json(), map.map_json());
    assert_eq!(lines(&again, DRAFT), ["Whole stay", "second"]);
    assert_eq!(lines(&again, OTHER), ["first"], "still in force there");

    // Going back to the first wording is a new decision and can be repeated.
    let map = record(&map, &third);
    assert_eq!(lines(&map, DRAFT), ["Whole stay", "third"]);
    for old in [&first, &second, &third] {
        assert_eq!(record(&map, old).map_json(), map.map_json());
    }
}

#[test]
fn a_record_stopped_between_its_two_writes_can_be_repeated() {
    const CARD: &str = "access/desk-only-moves";
    let mut harbor = Harbor::new();
    let entry = |kind: &str| {
        decision(json!({
            "id": "night-moves", "kind": kind, "date": "2026-02-13", "title": "Moves at night",
            "now": "The desk decides about moves at night.", "item_ids": [CARD]
        }))
    };
    // The card starts out explicitly aligned, is gated, then settled again.
    let start = harbor.load().unwrap();
    assert_eq!(start.item(CARD).unwrap().dialogue, Some(Dialogue::Aligned));
    for (entry, aligned) in [(entry("gate"), false), (entry("decided"), true)] {
        let whole = harbor
            .load()
            .unwrap()
            .record(&harbor, &entry, aligned)
            .unwrap();
        let [(path, text), _] = whole.writes(&entry);
        harbor.0.insert(path.into(), text);
        let partial = harbor.load().unwrap();
        let again = partial.record(&harbor, &entry, aligned).unwrap();
        assert_eq!(again.map_json(), whole.map_json());
        assert_eq!(again.decisions_json(), whole.decisions_json());
        harbor.write(&again);
    }
    assert!(harbor.load().unwrap().issue(CARD, None).is_ok());
}

#[test]
fn a_gate_closes_its_cards_and_every_card_must_be_settled() {
    let harbor = Harbor::new();
    let map = harbor.load().unwrap();
    let mut gate = decision(json!({
        "id": "night-moves", "kind": "gate", "date": "2026-02-13", "title": "Moves at night",
        "now": "Decide who may move a boat at night.", "item_ids": [DRAFT, "access/desk-only-moves"]
    }));
    assert!(map.record(&harbor, &gate, true).is_err());
    let gated = map.record(&harbor, &gate, false).unwrap();
    for id in &gate.item_ids {
        assert_eq!(gated.item(id).unwrap().dialogue, Some(Dialogue::Needed));
        assert!(gated.issue(id, None).is_err());
    }
    gate.kind = DecisionKind::Decided;
    gate.item_ids.pop();
    assert!(matches!(
        gated.record(&harbor, &gate, true),
        Err(Error::Recorded(_))
    ));

    let unrelated = decision(json!({
        "id": "lights", "kind": "decided", "date": "2026-02-13", "title": "Lights",
        "now": "Lights stay on.", "item_ids": [DRAFT]
    }));
    // Another open gate still holds the card, whatever the caller claims.
    assert!(matches!(
        gated.record(&harbor, &unrelated, true),
        Err(Error::Refused(_))
    ));
}

#[test]
fn a_record_keeps_private_or_overlong_text_and_unknown_cards_out() {
    let harbor = Harbor::new();
    let map = harbor.load().unwrap();
    let private = format!("Notes are in /{}/skipper.", "Users");
    for (field, value) in [
        ("now", json!("x".repeat(161))),
        ("now", json!(private)),
        ("item_ids", json!(["berths/gone"])),
        ("item_ids", json!([])),
        ("date", json!("today")),
    ] {
        let mut entry = json!(settled());
        entry[field] = value.clone();
        let entry = decision(entry);
        assert!(map.record(&harbor, &entry, true).is_err(), "{value}");
    }
    let mut raw = json!(settled());
    raw["transcript"] = json!("The whole conversation.");
    assert!(Decision::parse(&raw.to_string()).is_err());
}

#[test]
fn only_this_cards_passed_checks_and_a_real_proof_verify_it() {
    let harbor = Harbor::new();
    let map = harbor.load().unwrap();
    let map = map.link_issue(&harbor, DRAFT, 31).unwrap();
    let scenario = Scenario {
        domain: "harbor",
        kind: "design-map",
    };
    let done = &map.item(DRAFT).unwrap().done_when;
    let mut evidence = Evidence {
        kit_id: DRAFT,
        scenario,
        artifacts: BTreeMap::new(),
        judgments: done
            .iter()
            .map(|c| (c.as_str(), Judgment::Passed))
            .collect(),
    };
    let proof = Proof {
        commit: "4567def".into(),
        checked_at: "2026-02-20".into(),
        evidence: "cargo test -p berths: 14 passed".into(),
    };
    let next = map.verify(&harbor, DRAFT, &evidence, &proof, None).unwrap();
    let card = next.item(DRAFT).unwrap();
    assert_eq!(card.status, Status::Verified);
    assert_eq!(card.proof.as_ref(), Some(&proof));
    assert_eq!(card.current_gap, None);
    let limited = map
        .verify(&harbor, DRAFT, &evidence, &proof, Some("One quay."))
        .unwrap();
    let gap = &limited.item(DRAFT).unwrap().current_gap;
    assert_eq!(gap.as_deref(), Some("One quay."));

    let refused = |evidence: &Evidence<'_>| {
        matches!(
            map.verify(&harbor, DRAFT, evidence, &proof, None),
            Err(Error::Unverified(_))
        )
    };
    evidence.kit_id = LIST;
    assert!(refused(&evidence));
    evidence.kit_id = DRAFT;
    evidence.judgments.insert(&done[1], Judgment::Failed);
    assert!(refused(&evidence));
    evidence.judgments.remove(done[1].as_str());
    assert!(refused(&evidence));

    evidence.judgments.insert(&done[1], Judgment::Passed);
    let vague = Proof {
        commit: "HEAD".into(),
        ..proof.clone()
    };
    assert!(matches!(
        map.verify(&harbor, DRAFT, &evidence, &vague, None),
        Err(Error::Refused(_))
    ));
}

#[test]
fn a_file_line_needs_the_file_and_a_test_line_needs_a_judgment() {
    const TEST: &str = "The draft picks a berth (test)";
    const FILE: &str = "The berth table is committed (file)";
    let mut harbor = Harbor::new();
    let mut raw: Value = serde_json::from_str(&fixture("map.json")).unwrap();
    let cards = raw["items"].as_array_mut().unwrap();
    let card = cards.iter_mut().find(|card| card["id"] == DRAFT).unwrap();
    card["done_when"] = json!([TEST, FILE]);
    harbor
        .0
        .insert(".design-map/map.json".into(), raw.to_string());
    let map = harbor.load().unwrap();
    let map = map.link_issue(&harbor, DRAFT, 31).unwrap();
    assert_eq!(
        map.checks(DRAFT).unwrap(),
        [Check::KitJudgment(TEST), Check::NonEmptyArtifact(FILE)]
    );

    let proof = Proof {
        commit: "4567def".into(),
        checked_at: "2026-02-20".into(),
        evidence: "cargo test -p berths: 14 passed".into(),
    };
    let verify = |judged: &[&'static str], files: &[(&'static str, &'static [u8])]| {
        let evidence = Evidence {
            kit_id: DRAFT,
            scenario: Scenario {
                domain: "harbor",
                kind: "design-map",
            },
            artifacts: files.iter().copied().collect(),
            judgments: judged.iter().map(|c| (*c, Judgment::Passed)).collect(),
        };
        map.verify(&harbor, DRAFT, &evidence, &proof, None)
    };
    let table = b"berth,draft".as_slice();
    let next = verify(&[TEST], &[(FILE, table)]).unwrap();
    assert_eq!(next.item(DRAFT).unwrap().status, Status::Verified);
    for refused in [
        // Saying that the file is there proves nothing, and neither does an empty one.
        verify(&[TEST, FILE], &[]),
        verify(&[TEST, FILE], &[(FILE, b"")]),
        // A file is no test result.
        verify(&[], &[(TEST, table), (FILE, table)]),
    ] {
        assert!(matches!(refused, Err(Error::Unverified(_))));
    }
}

#[test]
fn the_short_views_name_open_work_and_stay_short_on_a_long_map() {
    let map = Harbor::new().load().unwrap();
    let text = map.overview();
    assert!(text.starts_with("Design map: Harbor (3 cards)\n"), "{text}");
    assert!(text.contains("verified 1, planned 1, in progress 0, shallow 1"));
    assert!(text.contains("order-book: Who may skip the list (berths/waiting-list)"));
    assert!(text.contains("berths/waiting-list (planned, needs dialogue)"));
    assert!(!text.contains("access/desk-only-moves"));
    let guide = map.guide();
    assert!(guide.contains("3 cards, 1 of them verified"), "{guide}");
    assert!(guide.ends_with("do not build them yet: berths/waiting-list."));

    let mut harbor = Harbor::new();
    let mut raw: Value = serde_json::from_str(&fixture("map.json")).unwrap();
    let card = raw["items"][1].clone();
    for n in 0..40 {
        let mut card = card.clone();
        card["id"] = format!("berths/list-{n}").into();
        raw["items"].as_array_mut().unwrap().push(card);
    }
    harbor
        .0
        .insert(".design-map/map.json".into(), raw.to_string());
    let map = harbor.load().unwrap();
    assert!(map.guide().ends_with("and 29 more."), "{}", map.guide());
    assert!(map.guide().len() < 1024);
    assert!(map.overview().lines().count() < 40);
}
