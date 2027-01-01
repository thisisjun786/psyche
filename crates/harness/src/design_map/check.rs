//! Every rule a map must satisfy. Messages and their order follow the pinned
//! `design-map` toolkit, so both can be compared on the same broken map.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map as Object, Value};

use super::schema::{DecisionKind, Dialogue, Group, Kind, Status, Tier};
use super::{Checkout, Error};

const MAX_SCENE: usize = 140;
const MAX_BULLET: usize = 110;
const MAX_GAP: usize = 160;
pub(super) const MAX_LINE_NAME: usize = 60;

macro_rules! pattern {
    ($name:ident, $re:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($re).expect("static pattern"));
    };
}
// Split tokens keep this file free of the literals it forbids.
pattern!(
    PRIVATE,
    concat!(
        r"(?i-u)/U",
        r"sers/|/Vol",
        r"umes/|\.ts",
        r"\.net\b|[\w.+-]+@[\w.-]+\.[a-z]{2,}"
    )
);
pattern!(DATE, r"^[0-9]{4}-[0-9]{2}-[0-9]{2}$");
pattern!(COMMIT, r"^[0-9a-f]{7,40}$");
pattern!(SLUG, r"^[a-z][a-z0-9-]*$");
pattern!(ITEM_ID, r"^[a-z0-9-]+/[a-z0-9-]+$");
pattern!(ENTRY_ID, r"^[a-z0-9][a-z0-9_-]*$");
pattern!(MILESTONE_ID, r"^[a-zA-Z0-9][a-zA-Z0-9._+-]*$");
pattern!(
    VERSION,
    r"^v?(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$"
);
pattern!(ADR, r"^[0-9]{4}$");
pattern!(URL, r"^(?i-u:https?)://\S+$");
pattern!(NO_COMMIT, r"^0+$");
// A count directly before "failed" is a result. "4 failed stores recovered" is not.
pattern!(
    FAILED,
    r"(?i)\b[1-9][0-9,]* (?:tests? )?failed(?:\s*[.,;:|)]|\s+(?:in|of|and)\b|\s*$)|\btest result: FAILED"
);
pattern!(NONE_PASSED, r"(?i)\b0 (?:tests? )?passed\b");
pattern!(SOME_PASSED, r"(?i)\b[1-9][0-9,]* (?:tests? )?passed\b");
pattern!(SNAKE_NAME, r"(?-u:\b)[a-z][a-z0-9]*(?:_[a-z0-9]+)+(?-u:\b)");
pattern!(HANGUL_OR_BREAK, r"[\r\n\p{Script=Hangul}]");

/// True for text with a line break or Hangul.
pub(super) fn not_one_english_line(text: &str) -> bool {
    HANGUL_OR_BREAK.is_match(text)
}

fn is(pattern: &Regex, v: Option<&Value>) -> bool {
    v.and_then(Value::as_str)
        .is_some_and(|s| pattern.is_match(s))
}
fn one_of(words: &[&str], v: Option<&Value>) -> bool {
    v.and_then(Value::as_str)
        .is_some_and(|s| words.contains(&s))
}
fn array(v: Option<&Value>) -> Option<&Vec<Value>> {
    v.and_then(Value::as_array)
}
fn filled(v: Option<&Value>) -> bool {
    array(v).is_some_and(|items| !items.is_empty())
}
fn shown(v: Option<&Value>) -> String {
    match v {
        None => "undefined".into(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}
fn named(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "unknown".into(),
        other => shown(other),
    }
}

/// Lexical form used for prefix comparison. It does not resolve `..`.
fn normalize(path: &str) -> String {
    let path = path.trim().replace('\\', "/");
    path.strip_prefix("./")
        .unwrap_or(&path)
        .trim_end_matches('/')
        .into()
}

/// The path below the checkout root, or `None` when it names the root or leaves it.
fn inside(path: &str) -> Option<String> {
    if path.starts_with('/') {
        return None;
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            name => parts.push(name),
        }
    }
    parts
        .first()
        .is_some_and(|first| !first.starts_with(".."))
        .then(|| parts.join("/"))
}

struct Check<'a> {
    checkout: &'a dyn Checkout,
    /// The repository of the checkout, as the map names it.
    repo: Option<&'a Value>,
    errors: Vec<String>,
}

impl Check<'_> {
    fn fail(&mut self, error: impl Into<String>) {
        self.errors.push(error.into());
    }

    fn keys(&mut self, object: &Object<String, Value>, allowed: &[&str], label: &str) {
        for key in object.keys() {
            if !allowed.contains(&key.as_str()) {
                self.fail(format!("{label}: unknown key \"{key}\""));
            }
        }
    }

    fn text(&mut self, v: Option<&Value>, max: usize, label: &str) {
        match v.and_then(Value::as_str) {
            Some(s) if s.trim().is_empty() => self.fail(format!("{label}: must not be empty")),
            _ => self.any_text(v, max, label),
        }
    }

    fn any_text(&mut self, v: Option<&Value>, max: usize, label: &str) {
        let Some(s) = v.and_then(Value::as_str) else {
            return self.fail(format!("{label}: must be a string"));
        };
        if PRIVATE.is_match(s) {
            self.fail(format!(
                "{label}: contains forbidden private path, domain, or email"
            ));
        }
        // Existing maps were written against UTF-16 lengths.
        let length = s.encode_utf16().count();
        if length > max {
            self.fail(format!(
                "{label}: exceeds max length ({length}/{max} chars)"
            ));
        }
    }

    fn optional(&mut self, v: Option<&Value>, max: usize, label: &str) {
        if v.is_some() {
            self.text(v, max, label);
        }
    }

    fn texts(&mut self, v: Option<&Value>, max: usize, label: &str) {
        match array(v) {
            None => self.fail(format!("{label}: must be an array")),
            Some(items) => {
                for item in items {
                    self.text(Some(item), max, label);
                }
            }
        }
    }

    fn sized(&mut self, v: Option<&Value>, (min, max): (usize, usize), chars: usize, label: &str) {
        match array(v) {
            Some(items) if (min..=max).contains(&items.len()) => self.texts(v, chars, label),
            _ => self.fail(format!("{label}: must have {min}..{max} entries")),
        }
    }

    fn word(&mut self, words: &[&str], v: Option<&Value>, label: &str) {
        if !one_of(words, v) {
            self.fail(format!("{label}: must be one of {}", words.join(", ")));
        }
    }

    fn date(&mut self, v: Option<&Value>, label: &str) {
        if !is(&DATE, v) {
            self.fail(format!("{label}: must be YYYY-MM-DD"));
        }
    }

    fn live_path(&mut self, v: &Value, label: &str) -> Option<String> {
        let raw = v.as_str().unwrap_or_default();
        if raw.trim().is_empty() {
            self.fail(format!("{label}: path must be a non-empty string"));
            return None;
        }
        if PRIVATE.is_match(raw) {
            self.fail(format!("{label}: contains forbidden private info"));
            return None;
        }
        if raw.starts_with(['/', '\\']) {
            self.fail(format!(
                "{label}: path must be relative to repository root ({raw})"
            ));
            return None;
        }
        let normalized = normalize(raw);
        let Some(path) = inside(&normalized) else {
            self.fail(format!("{label}: path escapes repository root ({raw})"));
            return None;
        };
        if !self.checkout.exists(&path) {
            self.fail(format!(
                "{label}: live path does not exist in repo ({normalized})"
            ));
        }
        Some(normalized)
    }

    fn project(&mut self, v: Option<&Value>) -> bool {
        let Some(project) = v.and_then(Value::as_object) else {
            self.fail("map.json.project: must be an object");
            return false;
        };
        let label = "map.json.project";
        self.keys(
            project,
            &["id", "name", "repo", "workspace", "issue_language"],
            label,
        );
        if !is(&SLUG, project.get("id")) {
            self.fail(format!("{label}.id: must match /^[a-z][a-z0-9-]*$/"));
        }
        self.text(project.get("name"), 60, &format!("{label}.name"));
        self.text(project.get("repo"), 120, &format!("{label}.repo"));
        let language = project.get("issue_language");
        if language.is_some() && !one_of(&["en", "ko"], language) {
            self.fail(format!("{label}.issue_language: must be \"en\" or \"ko\""));
        }
        let workspace = project.get("workspace");
        if workspace.is_some() {
            self.word(
                &["cargo", "npm", "none"],
                workspace,
                &format!("{label}.workspace"),
            );
        }
        workspace.is_some_and(|w| w == "cargo")
    }

    /// Returns the limits for a scene, a bullet and a gap.
    fn policy(&mut self, v: Option<&Value>, has_milestones: bool) -> [usize; 3] {
        let mut limits = [MAX_SCENE, MAX_BULLET, MAX_GAP];
        let label = "map.json.policy";
        let Some(policy) = v.and_then(Value::as_object) else {
            self.fail(format!("{label}: must be an object"));
            return limits;
        };
        let sizes = ["max_scene_chars", "max_bullet_chars", "max_gap_chars"];
        let rest = [
            "adr_mode",
            "long_spec_docs",
            "require_proof_for_verified",
            "require_milestone",
        ];
        self.keys(policy, &[&sizes[..], &rest].concat(), label);
        for (key, limit) in sizes.into_iter().zip(&mut limits) {
            let chosen = policy
                .get(key)
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| (20..=*limit).contains(n));
            match chosen {
                Some(n) => *limit = n,
                None => self.fail(format!(
                    "{label}.{key}: must be an integer between 20 and {limit}"
                )),
            }
        }
        for (key, word) in [
            ("adr_mode", "constitutional-only"),
            ("long_spec_docs", "forbidden"),
        ] {
            if policy.get(key).is_none_or(|v| v != word) {
                self.fail(format!("{label}.{key}: must be \"{word}\""));
            }
        }
        if policy.get("require_proof_for_verified") != Some(&Value::Bool(true)) {
            self.fail(format!("{label}.require_proof_for_verified: must be true"));
        }
        match policy.get("require_milestone") {
            None => {}
            Some(Value::Bool(true)) if has_milestones => {}
            Some(Value::Bool(true)) => {
                self.fail("map.json.milestones: required by policy.require_milestone");
            }
            Some(_) => self.fail(format!("{label}.require_milestone: must be true when set")),
        }
        limits
    }

    /// Returns each engine's group and all live paths.
    fn engines(&mut self, v: Option<&Value>) -> (BTreeMap<String, Value>, Vec<String>) {
        let (mut groups, mut live) = (BTreeMap::new(), Vec::new());
        let Some(engines) = array(v).filter(|engines| !engines.is_empty()) else {
            self.fail("map.json.engines: must be a non-empty array");
            return (groups, live);
        };
        for engine in engines {
            let Some(engine) = engine.as_object() else {
                self.fail("map.json.engines[]: entry must be an object");
                continue;
            };
            let label = format!("engine({})", named(engine.get("id")));
            self.keys(
                engine,
                &[
                    "id",
                    "group",
                    "name",
                    "alias",
                    "role",
                    "live_paths",
                    "ignore_paths",
                ],
                &label,
            );
            let group = engine.get("group");
            match engine.get("id").and_then(Value::as_str) {
                Some(id) if SLUG.is_match(id) => {
                    if groups.contains_key(id) {
                        self.fail(format!("{label}.id: duplicate engine id \"{id}\""));
                    } else {
                        groups.insert(id.into(), group.cloned().unwrap_or_default());
                    }
                }
                _ => self.fail(format!("{label}.id: must match /^[a-z][a-z0-9-]*$/")),
            }
            if !one_of(Group::WORDS, group) {
                self.fail(format!("{label}.group: must be \"module\" or \"pillar\""));
            }
            self.text(engine.get("name"), 40, &format!("{label}.name"));
            self.any_text(engine.get("alias"), 40, &format!("{label}.alias"));
            self.text(engine.get("role"), 120, &format!("{label}.role"));
            let field = format!("{label}.live_paths");
            match array(engine.get("live_paths")) {
                None => self.fail(format!("{field}: must be an array")),
                Some(paths) => {
                    if paths.is_empty() && group.is_some_and(|g| g == "module") {
                        self.fail(format!(
                            "{field}: module engines must declare at least one live path"
                        ));
                    }
                    for path in paths {
                        live.extend(self.live_path(path, &field));
                    }
                }
            }
            self.texts(
                engine.get("ignore_paths"),
                160,
                &format!("{label}.ignore_paths"),
            );
        }
        (groups, live)
    }

    fn evidence(&mut self, files: &BTreeMap<String, Value>) {
        for (id, file) in files {
            let label = format!("evidence({id})");
            if !ENTRY_ID.is_match(id) {
                self.fail(format!(
                    "{label}: filename id must match /^[a-z0-9][a-z0-9_-]*$/"
                ));
            }
            let Some(file) = file.as_object() else {
                self.fail(format!("{label}: must be a JSON object"));
                continue;
            };
            self.keys(
                file,
                &[
                    "ref", "kind", "date", "finding", "takeaway", "avoid", "question", "limit",
                    "url",
                ],
                &label,
            );
            self.text(file.get("ref"), 80, &format!("{label}.ref"));
            self.text(file.get("kind"), 40, &format!("{label}.kind"));
            self.date(file.get("date"), &format!("{label}.date"));
            self.text(file.get("finding"), 400, &format!("{label}.finding"));
            for (key, max) in [
                ("takeaway", 110),
                ("avoid", 110),
                ("question", 240),
                ("limit", 240),
                ("url", 300),
            ] {
                self.optional(file.get(key), max, &format!("{label}.{key}"));
            }
            if file.get("url").is_some_and(Value::is_string) && !is(&URL, file.get("url")) {
                self.fail(format!("{label}.url: must be a valid http(s) URL"));
            }
        }
    }

    fn milestones(&mut self, v: Option<&Value>) -> Option<BTreeSet<String>> {
        let v = v?;
        let mut ids = BTreeSet::new();
        let Some(milestones) = v.as_array() else {
            self.fail("map.json.milestones: must be an array");
            return Some(ids);
        };
        for (index, entry) in milestones.iter().enumerate() {
            let label = format!("map.json.milestones[{index}]");
            let Some(entry) = entry.as_object() else {
                self.fail(format!("{label}: must be an object"));
                continue;
            };
            self.keys(
                entry,
                &["id", "label", "version", "note", "github_milestone"],
                &label,
            );
            self.text(entry.get("id"), 80, &format!("{label}.id"));
            if let Some(id) = entry.get("id").and_then(Value::as_str) {
                if !MILESTONE_ID.is_match(id) {
                    self.fail(format!("{label}.id: invalid milestone ID"));
                }
                if !ids.insert(id.into()) {
                    self.fail(format!("{label}.id: duplicate milestone ID \"{id}\""));
                }
            }
            self.text(entry.get("label"), 80, &format!("{label}.label"));
            self.optional(entry.get("version"), 80, &format!("{label}.version"));
            self.optional(entry.get("note"), 400, &format!("{label}.note"));
            let title = entry.get("github_milestone");
            self.optional(title, 256, &format!("{label}.github_milestone"));
            if title
                .and_then(Value::as_str)
                .is_some_and(|t| t.contains(['\r', '\n']))
            {
                self.fail(format!("{label}.github_milestone: expected a single title"));
            }
        }
        Some(ids)
    }

    fn item_milestone(
        &mut self,
        v: Option<&Value>,
        declared: Option<&BTreeSet<String>>,
        label: &str,
    ) {
        let field = format!("{label}.milestone");
        let Some(v) = v else {
            if declared.is_some() {
                self.fail(format!(
                    "{field}: required when map.json.milestones is declared"
                ));
            }
            return;
        };
        self.text(Some(v), 80, &field);
        match (declared, v.as_str()) {
            (Some(ids), id) => {
                if !id.is_some_and(|id| ids.contains(id)) {
                    self.fail(format!("{field}: unknown milestone ID"));
                }
            }
            (None, Some(version)) => {
                let padded = |part: &str| {
                    part.len() > 1
                        && part.starts_with('0')
                        && part.bytes().all(|b| b.is_ascii_digit())
                };
                let valid = VERSION.captures(version).is_some_and(|found| {
                    !found
                        .get(1)
                        .is_some_and(|pre| pre.as_str().split('.').any(padded))
                });
                if !valid {
                    self.fail(format!(
                        "{field}: expected a version such as 0.0.1 or a declared milestone ID"
                    ));
                }
            }
            (None, None) => {}
        }
    }

    /// `here` is true for a card whose code is in this checkout.
    fn proof(&mut self, v: Option<&Value>, verified: bool, here: bool, label: &str) {
        let Some(proof) = v.and_then(Value::as_object) else {
            if verified || v.is_some() {
                self.fail(format!(
                    "{label}: verified status requires proof {{ commit, checked_at, evidence }}"
                ));
            }
            return;
        };
        // A proof kept on a reopened card is held to the same rules.
        self.keys(
            proof,
            &["commit", "checked_at", "evidence"],
            &format!("{label}.proof"),
        );
        match proof.get("commit").and_then(Value::as_str) {
            Some(sha) if COMMIT.is_match(sha) => {
                if NO_COMMIT.is_match(sha) || (here && self.checkout.has_commit(sha) == Some(false))
                {
                    self.fail(format!("{label}.proof.commit: no such commit ({sha})"));
                }
            }
            _ => self.fail(format!(
                "{label}.proof.commit: must be a 7..40 char hex commit SHA"
            )),
        }
        self.date(
            proof.get("checked_at"),
            &format!("{label}.proof.checked_at"),
        );
        self.text(
            proof.get("evidence"),
            200,
            &format!("{label}.proof.evidence"),
        );
        let result = proof.get("evidence").and_then(Value::as_str);
        if result.is_some_and(|text| {
            FAILED.is_match(text) || (NONE_PASSED.is_match(text) && !SOME_PASSED.is_match(text))
        }) {
            self.fail(format!("{label}.proof.evidence: reports a failed check"));
        }
    }

    /// A name that ends a `(test)` line is the test itself. Any other name in
    /// the line must at least appear in the code.
    fn named_tests(&mut self, v: Option<&Value>, label: &str) {
        for line in array(v).into_iter().flatten().filter_map(Value::as_str) {
            let Some(claim) = line.strip_suffix("(test)") else {
                continue;
            };
            let claim = claim.trim_end_matches([' ', '`', '(', ')', '.']);
            for name in SNAKE_NAME.find_iter(claim) {
                let (kind, before) = match name.end() == claim.len() {
                    true => ("test", "(fn|def|func|fun|function)[[:space:]]+"),
                    false => ("name", ""),
                };
                let name = name.as_str();
                let pattern = format!("(^|[^A-Za-z0-9_]){before}{name}([^A-Za-z0-9_]|$)");
                if self.checkout.has_code(&pattern) == Some(false) {
                    self.fail(format!("{label}: no {kind} \"{name}\" in the code: {line}"));
                }
            }
        }
    }

    fn item(
        &mut self,
        item: &Object<String, Value>,
        label: &str,
        engines: &BTreeMap<String, Value>,
        evidence: &BTreeMap<String, Value>,
        milestones: Option<&BTreeSet<String>>,
        [scene, bullet, gap]: [usize; 3],
    ) {
        let field = |name: &str| format!("{label}.{name}");
        let kind = item.get("kind");
        self.word(Kind::WORDS, kind, &field("kind"));
        self.word(Tier::WORDS, item.get("tier"), &field("tier"));
        self.word(Status::WORDS, item.get("status"), &field("status"));
        if item.contains_key("dialogue") {
            self.word(Dialogue::WORDS, item.get("dialogue"), &field("dialogue"));
        }
        let (mechanism, pillar) = (
            kind.is_some_and(|k| k == "mechanism"),
            kind.is_some_and(|k| k == "pillar"),
        );
        match item
            .get("engine")
            .and_then(Value::as_str)
            .and_then(|id| engines.get(id))
        {
            None => self.fail(format!(
                "{}: unknown engine \"{}\"",
                field("engine"),
                shown(item.get("engine"))
            )),
            Some(group) if (pillar && group != "pillar") || (mechanism && group != "module") => {
                self.fail(format!(
                    "{label}: kind \"{}\" does not match engine group \"{}\"",
                    shown(kind),
                    named(Some(group))
                ));
            }
            Some(_) => {}
        }
        self.text(item.get("title"), 60, &field("title"));
        self.optional(item.get("en_title"), 256, &field("en_title"));
        if is(&HANGUL_OR_BREAK, item.get("en_title")) {
            self.fail(format!(
                "{}: expected a single English title",
                field("en_title")
            ));
        }
        self.item_milestone(item.get("milestone"), milestones, label);
        self.text(item.get("scene"), scene, &field("scene"));
        let verified = item.get("status").is_some_and(|s| s == "verified");
        if !verified || item.contains_key("current_gap") {
            self.text(item.get("current_gap"), gap, &field("current_gap"));
        }
        for (name, size) in [("must_keep", (2, 5)), ("not_enough", (2, 4))] {
            self.sized(item.get(name), size, bullet, &field(name));
        }
        self.done_when(
            item.get("done_when"),
            bullet,
            mechanism,
            pillar,
            &field("done_when"),
        );
        self.text(item.get("target_repo"), 120, &field("target_repo"));
        match array(item.get("live_paths")).filter(|paths| !paths.is_empty()) {
            None => self.fail(format!(
                "{}: must declare at least one live path",
                field("live_paths")
            )),
            Some(paths) => {
                for path in paths {
                    self.live_path(path, &field("live_paths"));
                }
            }
        }
        self.texts(item.get("ignore_paths"), 160, &field("ignore_paths"));
        self.texts(item.get("refs"), 80, &field("refs"));
        let adrs = array(item.get("adrs"));
        if !adrs.is_some_and(|all| all.iter().all(|n| is(&ADR, Some(n)))) {
            self.fail(format!(
                "{}: must be an array of 4-digit ADR numbers",
                field("adrs")
            ));
        }
        match array(item.get("evidence")) {
            None => self.fail(format!("{}: must be an array", field("evidence"))),
            Some(ids) => {
                for id in ids {
                    if !id.as_str().is_some_and(|id| evidence.contains_key(id)) {
                        self.fail(format!(
                            "{}: missing evidence file .design-map/evidence/{}.json",
                            field("evidence"),
                            shown(Some(id))
                        ));
                    }
                }
            }
        }
        let issues = array(item.get("issues"));
        if !issues.is_some_and(|all| all.iter().all(|n| n.as_u64().is_some_and(|n| n > 0))) {
            self.fail(format!(
                "{}: must be an array of positive integers",
                field("issues")
            ));
        } else if !filled(item.get("issues"))
            && one_of(&["verified", "in_progress"], item.get("status"))
        {
            self.fail(format!(
                "{}: {} status requires at least one issue",
                field("issues"),
                shown(item.get("status"))
            ));
        }
        if let Some(lines) = item.get("decision_lines") {
            self.decision_lines(lines, gap, &field("decision_lines"));
        }
        if mechanism && filled(item.get("refs")) && !filled(item.get("evidence")) {
            self.fail(format!(
                "{label}: mechanism with external refs requires at least 1 evidence file"
            ));
        }
        if pillar && !filled(item.get("adrs")) && !filled(item.get("evidence")) {
            self.fail(format!(
                "{label}: pillar requires at least 1 ADR or 1 evidence file"
            ));
        }
        let here = item.get("target_repo") == self.repo;
        if verified && here {
            self.named_tests(item.get("done_when"), &field("done_when"));
        }
        self.proof(item.get("proof"), verified, here, label);
    }

    fn done_when(
        &mut self,
        v: Option<&Value>,
        bullet: usize,
        mechanism: bool,
        pillar: bool,
        label: &str,
    ) {
        let Some(checks) = array(v).filter(|all| (2..=8).contains(&all.len())) else {
            return self.fail(format!("{label}: must have 2..8 entries"));
        };
        let mut any_test = false;
        for check in checks {
            self.text(Some(check), bullet, label);
            let Some(text) = check.as_str() else { continue };
            let tested = text.ends_with("(test)");
            let filed = text.ends_with("(file)");
            any_test |= tested;
            if mechanism && !tested && !filed {
                self.fail(format!(
                    "{label}: mechanism checks must end with \"(test)\" or \"(file)\": {text}"
                ));
            } else if pillar && !tested && !filed && !text.ends_with("(check)") {
                self.fail(format!(
                    "{label}: pillar checks must end with \"(test)\", \"(check)\", or \"(file)\": {text}"
                ));
            }
        }
        if mechanism && !any_test {
            self.fail(format!(
                "{label}: mechanism must include at least one \"(test)\" check"
            ));
        }
    }

    fn decision_lines(&mut self, v: &Value, gap: usize, label: &str) {
        let Some(lines) = v.as_array() else {
            return self.fail(format!("{label}: must be an array"));
        };
        for line in lines {
            let Some(line) = line.as_object() else {
                self.fail(format!("{label}[]: must be an object"));
                continue;
            };
            self.keys(line, &["name", "line"], label);
            self.text(line.get("name"), MAX_LINE_NAME, &format!("{label}.name"));
            self.text(line.get("line"), gap, &format!("{label}.line"));
        }
    }

    fn decisions(&mut self, feed: &Value, items: &BTreeMap<&str, &Value>, gap: usize) {
        let Some(feed) = feed.as_object() else {
            return self.fail("decisions.json: must be a JSON object");
        };
        self.keys(feed, &["version", "entries"], "decisions.json");
        if feed.get("version").and_then(Value::as_u64) != Some(1) {
            self.fail("decisions.json.version: must be 1");
        }
        let Some(entries) = array(feed.get("entries")) else {
            return self.fail("decisions.json.entries: must be an array");
        };
        let mut ids = BTreeSet::new();
        for entry in entries {
            let Some(entry) = entry.as_object() else {
                self.fail("decisions.json.entries[]: must be an object");
                continue;
            };
            let label = format!("decision({})", named(entry.get("id")));
            self.keys(
                entry,
                &["id", "kind", "date", "title", "now", "was", "item_ids"],
                &label,
            );
            match entry.get("id").and_then(Value::as_str) {
                Some(id) if ENTRY_ID.is_match(id) => {
                    if !ids.insert(id) {
                        self.fail(format!("{label}.id: duplicate decision id \"{id}\""));
                    }
                }
                _ => self.fail(format!("{label}.id: must match /^[a-z0-9][a-z0-9_-]*$/")),
            }
            let kind = entry.get("kind");
            self.word(DecisionKind::WORDS, kind, &format!("{label}.kind"));
            self.date(entry.get("date"), &format!("{label}.date"));
            self.text(entry.get("title"), 80, &format!("{label}.title"));
            self.text(entry.get("now"), gap, &format!("{label}.now"));
            if kind.is_some_and(|k| k == "changed") || entry.contains_key("was") {
                self.text(entry.get("was"), gap, &format!("{label}.was"));
            }
            let Some(targets) = entry.get("item_ids") else {
                continue;
            };
            let Some(targets) = targets.as_array() else {
                self.fail(format!("{label}.item_ids: must be an array"));
                continue;
            };
            for target in targets {
                let id = shown(Some(target));
                match target.as_str().and_then(|id| items.get(id)) {
                    None => self.fail(format!("{label}.item_ids: unknown item id \"{id}\"")),
                    Some(item)
                        if kind.is_some_and(|k| k == "gate") && item["dialogue"] == "aligned" =>
                    {
                        self.fail(format!(
                            "item({id}).dialogue: cannot be \"aligned\" while open gate \"{}\" references it",
                            shown(entry.get("id"))
                        ));
                    }
                    Some(_) => {}
                }
            }
        }
    }

    fn crates(&mut self, live: &[String]) -> Result<usize, Error> {
        let Some(members) = cargo_members(self.checkout)? else {
            self.fail(
                "workspace(cargo): missing Cargo.toml or [workspace] section at repository root",
            );
            return Ok(0);
        };
        if members.is_empty() {
            self.fail("workspace(cargo): [workspace].members is empty");
        }
        let below = |a: &str, b: &str| a.strip_prefix(b).is_some_and(|rest| rest.starts_with('/'));
        for member in &members {
            if !live
                .iter()
                .any(|path| path == member || below(member, path) || below(path, member))
            {
                self.fail(format!(
                    "workspace(cargo): uncovered crate \"{member}\" — add it to an engine's live_paths"
                ));
            }
        }
        Ok(members.len())
    }
}

const ITEM_KEYS: &[&str] = &[
    "id",
    "kind",
    "tier",
    "engine",
    "title",
    "en_title",
    "milestone",
    "refs",
    "adrs",
    "status",
    "dialogue",
    "scene",
    "must_keep",
    "not_enough",
    "current_gap",
    "evidence",
    "decision_lines",
    "target_repo",
    "live_paths",
    "ignore_paths",
    "done_when",
    "issues",
    "proof",
];

/// Collect every fault. Returns the number of covered Cargo workspace members.
pub(super) fn run(
    map: &Value,
    feed: &Value,
    evidence: &BTreeMap<String, Value>,
    checkout: &dyn Checkout,
) -> Result<usize, Error> {
    let mut check = Check {
        checkout,
        repo: map.pointer("/project/repo"),
        errors: Vec::new(),
    };
    let Some(map) = map.as_object() else {
        return Err(Error::Refused(vec![
            ".design-map/map.json must be a JSON object".into(),
        ]));
    };
    check.keys(
        map,
        &[
            "version",
            "project",
            "policy",
            "engines",
            "milestones",
            "items",
        ],
        "map.json",
    );
    if map.get("version").and_then(Value::as_u64) != Some(2) {
        check.fail("map.json.version: must be 2");
    }
    let cargo = check.project(map.get("project"));
    let limits = check.policy(map.get("policy"), map.contains_key("milestones"));
    let (engines, live) = check.engines(map.get("engines"));
    check.evidence(evidence);
    let milestones = check.milestones(map.get("milestones"));
    let mut items = BTreeMap::new();
    match array(map.get("items")) {
        None => check.fail("map.json.items: must be an array"),
        Some(all) => {
            for value in all {
                let Some(item) = value.as_object() else {
                    check.fail("map.json.items[]: entry must be an object");
                    continue;
                };
                let label = format!("item({})", named(item.get("id")));
                check.keys(item, ITEM_KEYS, &label);
                match item.get("id").and_then(Value::as_str) {
                    Some(id) if ITEM_ID.is_match(id) => {
                        if items.contains_key(id) {
                            check.fail(format!("{label}.id: duplicate item id \"{id}\""));
                        } else {
                            items.insert(id, value);
                        }
                    }
                    _ => check.fail(format!(
                        "{label}.id: must match /^[a-z0-9-]+\\/[a-z0-9-]+$/"
                    )),
                }
                check.item(
                    item,
                    &label,
                    &engines,
                    evidence,
                    milestones.as_ref(),
                    limits,
                );
            }
        }
    }
    check.decisions(feed, &items, limits[2]);
    let crates = if cargo { check.crates(&live)? } else { 0 };
    if check.errors.is_empty() {
        Ok(crates)
    } else {
        Err(Error::Refused(check.errors))
    }
}

/// Members of the root `[workspace]` table, or `None` without one. A `*` stands for one whole
/// path component, which is the only form the map supports.
fn cargo_members(checkout: &dyn Checkout) -> Result<Option<Vec<String>>, Error> {
    let Some(toml) = super::read(checkout, "Cargo.toml")? else {
        return Ok(None);
    };
    let lines: Vec<&str> = toml.lines().map(uncommented).collect();
    let Some(start) = lines.iter().position(|line| line.trim() == "[workspace]") else {
        return Ok(None);
    };
    let section = lines[start + 1..]
        .iter()
        .take_while(|line| !line.trim_start().starts_with('['))
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    let excluded = strings(&section, "exclude");
    let mut members = BTreeSet::new();
    for pattern in strings(&section, "members") {
        let parts: Vec<&str> = pattern.split('/').collect();
        let Some(star) = parts.iter().position(|part| *part == "*") else {
            members.insert(pattern);
            continue;
        };
        let folder = parts[..star].join("/");
        let entries = checkout
            .list(&folder)
            .map_err(|e| Error::Read(folder.clone(), e))?;
        for entry in entries {
            let path = parts[..star]
                .iter()
                .copied()
                .chain([entry.as_str()])
                .chain(parts[star + 1..].iter().copied())
                .collect::<Vec<_>>()
                .join("/");
            if checkout.exists(&format!("{path}/Cargo.toml")) {
                members.insert(path);
            }
        }
    }
    members.retain(|member| !excluded.contains(member));
    Ok(Some(members.into_iter().collect()))
}

fn uncommented(line: &str) -> &str {
    let (mut quote, mut escaped) = (None, false);
    for (at, c) in line.char_indices() {
        match (quote, c) {
            _ if escaped => escaped = false,
            (Some('"'), '\\') => escaped = true,
            (None, '"' | '\'') => quote = Some(c),
            (Some(open), _) if open == c => quote = None,
            (None, '#') => return &line[..at],
            _ => {}
        }
    }
    line
}

fn strings(section: &str, key: &str) -> Vec<String> {
    static QUOTED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""([^"]+)"|'([^']+)'"#).expect("static pattern"));
    let list = section.match_indices(key).find_map(|(at, _)| {
        let line = section[..at].rsplit('\n').next()?;
        let rest = section[at + key.len()..].trim_start().strip_prefix('=')?;
        let rest = rest.trim_start().strip_prefix('[')?;
        line.trim().is_empty().then(|| rest.split(']').next())?
    });
    QUOTED
        .captures_iter(list.unwrap_or_default())
        .filter_map(|found| found.get(1).or(found.get(2)))
        .map(|text| normalize(text.as_str()))
        .collect()
}
