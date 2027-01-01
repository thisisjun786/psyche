// SPDX-License-Identifier: AGPL-3.0-only
//! Read a product's folder as a whole and report faults by file.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use semver::Version;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_norway::Value;

use super::{
    AgentEntry, Conduct, Contract, FORMAT, Feature, Feedback, Methods, Setting, Texts, ToolServer,
};

const DUTIES: [&str; 5] = ["define", "provide", "permit", "commit", "stop"];
const PRODUCT: &str = "product.yaml";
const WORLD: &str = "world.yaml";
const EVERY_AGENT: &str = "every-agent.md";
const APP_WORDS: &str = "app-words.md";
// The licence line in the example is not part of the product's words. Folders
// copied from an earlier example still carry the MIT one. Split, so the licence
// check does not take these for this file's own.
const NOTICES: [&str; 2] = [
    concat!("<!-- SPDX-License-Identifier", ": AGPL-3.0-only -->"),
    concat!("<!-- SPDX-License-Identifier", ": MIT -->"),
];

/// One thing that is wrong, and the file it is in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault {
    /// Relative to the product's folder.
    pub file: String,
    pub problem: String,
}

/// The folder is not a contract this core can take.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub struct Unreadable(pub Vec<Fault>);

impl fmt::Display for Unreadable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the product's contract is refused")?;
        for Fault { file, problem } in &self.0 {
            write!(f, "\n  {file}: {problem}")?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Product {
    format: String,
    name: String,
    made_for: Version,
    #[serde(default)]
    features: BTreeSet<Feature>,
    #[serde(default)]
    packs: Vec<String>,
    core: Option<super::core::CoreDeclaration>,
    #[serde(default, deserialize_with = "read_names")]
    schemas: BTreeMap<String, Vec<String>>,
    #[serde(default, deserialize_with = "read_names")]
    mcp_servers: BTreeMap<String, ToolServer>,
    #[serde(default)]
    feedback: Feedback,
}

// YAML mappings reject duplicate keys and preserve scalar types before conversion.
fn read_names<'de, D: serde::Deserializer<'de>, T: DeserializeOwned>(
    deserializer: D,
) -> Result<BTreeMap<String, T>, D::Error> {
    serde_norway::from_value(Value::deserialize(deserializer)?).map_err(serde::de::Error::custom)
}

/// A startup refusal safe to display without echoing product data.
#[derive(Debug, thiserror::Error)]
pub enum StartupError {
    #[error("invalid product contract")]
    Invalid,
    #[error("unsupported product format, this core reads {FORMAT}")]
    Format,
    #[error("incompatible made_for, this core runs {0}")]
    Incompatible(Version),
    /// A word this core does not know where it takes one of a few.
    #[error("invalid product contract, {file} has the unknown {kind} {name:?}")]
    Unknown {
        file: String,
        kind: &'static str,
        name: String,
    },
}

impl Contract {
    /// Reads the contract in `folder` for a core of the version `running`.
    pub fn read(folder: &Path, running: &Version) -> Result<Self, Unreadable> {
        Self::checked(folder, running).map_err(|(details, _)| details)
    }

    /// Same checks as `read`, with a diagnostic suitable for a public pipe.
    pub fn for_startup(folder: &Path, running: &Version) -> Result<Self, StartupError> {
        Self::checked(folder, running).map_err(|(_, safe)| safe)
    }

    fn checked(folder: &Path, running: &Version) -> Result<Self, (Unreadable, StartupError)> {
        let mut reader = Reader {
            folder,
            running,
            faults: Vec::new(),
            startup: StartupError::Invalid,
        };
        let contract = reader.contract();
        match contract {
            Some(contract) if reader.faults.is_empty() => Ok(contract),
            _ => Err((Unreadable(reader.faults), reader.startup)),
        }
    }
}

struct Reader<'a> {
    folder: &'a Path,
    running: &'a Version,
    faults: Vec<Fault>,
    startup: StartupError,
}

impl Reader<'_> {
    /// None only after a fault.
    fn contract(&mut self) -> Option<Contract> {
        let known = [PRODUCT, WORLD, "README.md", "agents/", "texts/", "methods/"];
        let root = self.entries("", &known);
        let product = self.product();
        let world = if root.contains(WORLD) {
            self.world()
        } else {
            None
        };
        let agents = if root.contains("agents/") {
            self.agents()
        } else {
            Vec::new()
        };
        let texts = if root.contains("texts/") {
            self.texts()
        } else {
            Texts::default()
        };
        let methods = if root.contains("methods/") {
            self.methods()
        } else {
            Methods::default()
        };
        let product = product?;
        Some(Contract {
            name: product.name,
            made_for: product.made_for,
            features: product.features,
            packs: product.packs,
            core: product.core,
            schemas: product.schemas,
            mcp_servers: product.mcp_servers,
            feedback: product.feedback,
            agents,
            world,
            texts,
            methods,
        })
    }

    fn product(&mut self) -> Option<Product> {
        let product: Product = self.yaml(PRODUCT)?;
        if product.format != FORMAT {
            self.refuse_format(&product.format);
            return None;
        }
        self.line(PRODUCT, "name", &product.name);
        self.check_version(&product.made_for)?;
        for problem in product.core.iter().flat_map(|core| core.problems()) {
            self.fault(PRODUCT, format!("core: {problem}"));
        }
        for (index, name) in product.packs.iter().enumerate() {
            if !is_id(name) {
                self.fault(PRODUCT, format!("{name:?} is not the name of a pack"));
            } else if product.packs[..index].contains(name) {
                self.fault(PRODUCT, format!("the pack {name:?} stands twice"));
            }
        }
        for (name, migrations) in &product.schemas {
            if !is_schema_name(name) {
                self.fault(PRODUCT, format!("invalid product schema name {name:?}"));
            }
            if migrations.is_empty() {
                self.fault(PRODUCT, format!("{name} needs at least one migration"));
            }
            for (index, sql) in migrations.iter().enumerate() {
                self.filled(PRODUCT, &format!("{name} migration {}", index + 1), sql);
            }
        }
        for (name, server) in &product.mcp_servers {
            if let Some(problem) = server.problem(name) {
                self.fault(PRODUCT, format!("mcp server {name:?}: {problem}"));
            }
        }
        Some(product)
    }

    fn check_version(&mut self, made_for: &Version) -> Option<()> {
        let running = self.running;
        if let Some(remedy) = misfit(made_for, running) {
            self.startup = StartupError::Incompatible(running.clone());
            self.fault(
                PRODUCT,
                format!("made_for is {made_for}, and the running version is {running}: {remedy}"),
            );
            return None;
        }
        Some(())
    }

    fn world(&mut self) -> Option<Setting> {
        let world: Setting = self.yaml(WORLD)?;
        for place in &world.places {
            self.line(WORLD, "places", place);
        }
        Some(world)
    }

    fn agents(&mut self) -> Vec<AgentEntry> {
        let mut agents = Vec::new();
        let mut defaults: BTreeMap<String, String> = BTreeMap::new();
        for entry in self.list("agents") {
            let file = format!("agents/{entry}");
            let Some(id) = entry.strip_suffix(".yaml").filter(|id| is_id(id)) else {
                self.fault(
                    &file,
                    "an agent's file is <id>.yaml, the id in small letters, digits, - and _",
                );
                continue;
            };
            let Some(mut agent) = self.yaml::<AgentEntry>(&file) else {
                continue;
            };
            id.clone_into(&mut agent.id);
            self.line(&file, "name", &agent.name);
            for (topic, text) in &agent.preferences {
                self.filled(&file, "a preference's topic", topic);
                self.filled(&file, &format!("the preference {topic:?}"), text);
            }
            if agent.color.as_deref().is_some_and(|color| !is_color(color)) {
                self.fault(
                    &file,
                    "color must be # and six hexadecimal digits, as #1a2b3c",
                );
            }
            let mut areas = BTreeSet::new();
            for domain in &agent.domains {
                self.line(&file, "area", &domain.area);
                self.line(&file, "label", &domain.label);
                // The core compares areas without regard to case.
                let area = domain.area.trim().to_lowercase();
                if !areas.insert(area.clone()) {
                    self.fault(&file, format!("the area {area:?} stands twice"));
                } else if domain.default
                    && let Some(other) = defaults.insert(area.clone(), agent.id.clone())
                {
                    self.fault(
                        &file,
                        format!("{other} is already the default agent of the area {area:?}"),
                    );
                }
            }
            agents.push(agent);
        }
        agents
    }

    fn texts(&mut self) -> Texts {
        let found = self.entries("texts", &[EVERY_AGENT, APP_WORDS]);
        let mut text = |name: &str| -> Option<(String, String)> {
            let file = format!("texts/{name}");
            let text = found.contains(name).then(|| self.text(&file)).flatten()?;
            let body = NOTICES
                .iter()
                .find_map(|notice| text.strip_prefix(notice))
                .and_then(|rest| {
                    rest.strip_prefix("\r\n")
                        .or_else(|| rest.strip_prefix('\n'))
                });
            let text = match body {
                Some(body) => body.to_owned(),
                None => text,
            };
            Some((file, text))
        };
        let (every_agent, app_words) = (text(EVERY_AGENT), text(APP_WORDS));
        if let Some((file, text)) = &every_agent {
            self.filled(file, "the text", text);
        }
        // An editor ends the file with a line break, which is no part of the words.
        let app_words = app_words.map(|(file, text)| (file, text.trim().to_owned()));
        if let Some((file, words)) = &app_words {
            self.filled(file, "the text", words);
            self.line(file, "the text", words);
        }
        Texts {
            every_agent: every_agent.map(|(_, text)| text),
            app_words: app_words.map(|(_, words)| words),
        }
    }

    fn methods(&mut self) -> Methods {
        let found = self.entries("methods", &["skills/", "kits/", "scenarios/"]);
        let folder = |name: &str| -> Option<PathBuf> {
            found
                .contains(&format!("{name}/"))
                .then(|| self.folder.join("methods").join(name))
        };
        Methods {
            skills: folder("skills"),
            kits: folder("kits"),
            scenarios: folder("scenarios"),
        }
    }

    /// The names in a folder, sorted. A folder's name ends with `/`.
    fn list(&mut self, folder: &str) -> BTreeSet<String> {
        let read = || -> std::io::Result<BTreeSet<String>> {
            fs::read_dir(self.folder.join(folder))?
                .map(|entry| {
                    let path = entry?.path();
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    let end = if path.is_dir() { "/" } else { "" };
                    Ok(format!("{name}{end}"))
                })
                .collect()
        };
        match read() {
            Ok(names) => names,
            Err(error) => {
                let folder = if folder.is_empty() { "." } else { folder };
                self.fault(folder, format!("cannot be read: {error}"));
                BTreeSet::new()
            }
        }
    }

    /// The same, with a fault for every name that is not known.
    fn entries(&mut self, folder: &str, known: &[&str]) -> BTreeSet<String> {
        let names = self.list(folder);
        for name in names.iter().filter(|name| !known.contains(&name.as_str())) {
            let file = if folder.is_empty() {
                name.clone()
            } else {
                format!("{folder}/{name}")
            };
            self.fault(
                &file,
                format!(
                    "is not part of a contract; known here: {}",
                    known.join(", ")
                ),
            );
        }
        names
    }

    fn text(&mut self, file: &str) -> Option<String> {
        match fs::read_to_string(self.folder.join(file)) {
            Ok(text) => Some(text),
            Err(error) => {
                self.fault(file, format!("cannot be read: {error}"));
                None
            }
        }
    }

    fn refuse_format(&mut self, format: &str) {
        self.startup = StartupError::Format;
        self.fault(
            PRODUCT,
            format!("format is {format:?}, and this core reads {FORMAT:?}"),
        );
    }

    fn yaml<T: DeserializeOwned>(&mut self, file: &str) -> Option<T> {
        let text = self.text(file)?;
        // Broken YAML gets its error from the second reading, which names the line.
        if let Ok(value) = &serde_norway::from_str::<Value>(&text) {
            // A newer product can use names reserved by this release. Read
            // its header before applying this release's field and duty rules.
            if file == PRODUCT {
                if let Some(format) = value.get("format").and_then(Value::as_str)
                    && format != FORMAT
                {
                    self.refuse_format(format);
                    return None;
                }
                if let Some(version) = value.get("made_for").and_then(Value::as_str)
                    && let Ok(made_for) = Version::parse(version)
                {
                    self.check_version(&made_for)?;
                }
            }
            self.name_unknown(file, value);
            // A duty gets an answer of its own, not only "unknown field".
            if let Some(named) = duty_named(value) {
                self.fault(
                    file,
                    format!(
                        "names {named:?}: the duties of a core ({}) always hold, and no contract can change or \
                         switch one off",
                        DUTIES.join(", ")
                    ),
                );
                return None;
            }
            // Check before deserialization collapses a missing value and an empty string.
            self.check_values(file, value, "");
        }
        match serde_norway::from_str(&text) {
            Ok(value) => Some(value),
            Err(error) => {
                self.fault(file, error.to_string());
                None
            }
        }
    }

    /// Keep the first unknown word for the startup refusal. Anything that does
    /// not look like such a word could be the product's own text.
    fn name_unknown(&mut self, file: &str, value: &Value) {
        fn unknown<T: DeserializeOwned>(value: &Value) -> Option<&str> {
            let name = value.as_str()?;
            let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
            (serde_norway::from_value::<T>(value.clone()).is_err()
                && !name.is_empty()
                && name.len() <= 64
                && name.bytes().all(plain))
            .then_some(name)
        }
        let found = if file == PRODUCT {
            let listed = value.get("features").and_then(Value::as_sequence);
            let name = listed.into_iter().flatten().find_map(unknown::<Feature>);
            name.map(|name| ("feature", name))
        } else if file.starts_with("agents/") {
            let conduct = value.get("conduct").and_then(unknown::<Conduct>);
            conduct.map(|name| ("conduct", name))
        } else {
            None
        };
        if let Some((kind, name)) = found
            && matches!(self.startup, StartupError::Invalid)
        {
            self.startup = StartupError::Unknown {
                file: file.to_owned(),
                kind,
                name: name.to_owned(),
            };
        }
    }

    fn check_values(&mut self, file: &str, value: &Value, field: &str) {
        match value {
            Value::Null if !field.is_empty() => {
                let hint = if field == "color" {
                    ": a # begins a comment, so write the color in quotes, as \"#1a2b3c\""
                } else {
                    ": give it one, or leave the field out"
                };
                self.fault(file, format!("{field} has no value{hint}"));
            }
            Value::String(text) => match field {
                "name" | "setting" | "places" | "specialty" | "voice" | "personality" | "model"
                | "effort" | "timezone" => self.filled(file, field, text),
                "domains.area" => self.filled(file, "area", text),
                "domains.label" => self.filled(file, "label", text),
                _ => {}
            },
            Value::Mapping(map) => {
                for (key, value) in map {
                    let key = key.as_str().unwrap_or_default();
                    let inner = if field.is_empty() {
                        key.to_owned()
                    } else {
                        format!("{field}.{key}")
                    };
                    self.check_values(file, value, &inner);
                }
            }
            Value::Sequence(items) => {
                for item in items {
                    self.check_values(file, item, field);
                }
            }
            _ => {}
        }
    }

    fn filled(&mut self, file: &str, field: &str, value: &str) {
        if value.trim().is_empty() {
            self.fault(file, format!("{field} must not be empty"));
        }
    }

    /// A value that stands inside a sentence.
    fn line(&mut self, file: &str, field: &str, value: &str) {
        if value.chars().any(char::is_control) {
            self.fault(file, format!("{field} must be one line"));
        }
    }

    fn fault(&mut self, file: &str, problem: impl Into<String>) {
        self.faults.push(Fault {
            file: file.to_owned(),
            problem: problem.into(),
        });
    }
}

fn is_schema_name(name: &str) -> bool {
    name.len() <= 63
        && name.strip_prefix("product_").is_some_and(|suffix| {
            suffix
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_lowercase)
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        })
}

/// A field or a feature with the name of a duty, at any depth.
fn duty_named(value: &Value) -> Option<String> {
    let is_duty = |word: &str| word == "duties" || DUTIES.contains(&word);
    match value {
        Value::Mapping(map) => map.iter().find_map(|(key, value)| {
            let key = key.as_str().unwrap_or_default();
            let listed = value.as_sequence().filter(|_| key == "features");
            let feature = listed
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .find(|word| is_duty(word));
            if is_duty(key) {
                Some(key.to_owned())
            } else {
                feature.map(str::to_owned).or_else(|| duty_named(value))
            }
        }),
        Value::Sequence(items) => items.iter().find_map(duty_named),
        _ => None,
    }
}

/// A later minor is compatible within a stable major. Build metadata does not count.
fn misfit(made_for: &Version, running: &Version) -> Option<String> {
    if running.cmp_precedence(made_for).is_lt() {
        let Version { major, minor, .. } = made_for;
        if *major != 0 {
            return Some(format!(
                "raise the running version to {made_for} or later within major version {major}"
            ));
        }
        Some(format!(
            "raise the running version to {made_for} or a later one of {major}.{minor}"
        ))
    } else if made_for.major != running.major
        || (made_for.major == 0 && made_for.minor != running.minor)
    {
        let Version { major, minor, .. } = running;
        Some(format!(
            "check the contract against {major}.{minor}, then raise made_for to {running} or an earlier one of {major}.{minor}"
        ))
    } else {
        None
    }
}

pub(crate) fn is_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn is_color(color: &str) -> bool {
    color
        .strip_prefix('#')
        .is_some_and(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}
