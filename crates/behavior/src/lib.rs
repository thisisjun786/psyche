#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

use std::fmt;

pub mod adaptation;
pub mod advice;
mod assembly;
pub mod decision;
mod plugs;
pub mod speech;
pub use assembly::{Assembler, Evidence, Priority};
pub use plugs::{Behavior, Context};

const SHARED: &str = include_str!("../shared.md");
const CONVERSATION: &str = include_str!("../conversation.md");
const SLOT: &str = "{{shared}}";
/// Combined input budget in UTF-8 bytes, including product rules and specialist text.
pub const MAX_BYTES: usize = 128 * 1024;

/// Which common rules open the instructions. The host picks it from what the
/// product declares, never from the words of a conversation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Conduct {
    /// An agent that carries out tasks: verify, preserve and report.
    #[default]
    Work,
    /// A character or companion that talks. Only a short floor precedes its
    /// own voice, and it may have no name or no stated duties.
    Conversation,
}

/// Trusted, stable product configuration. Use notes for changing facts.
#[derive(Clone, Copy)]
pub struct Definition<'a> {
    /// Product display name.
    pub product: &'a str,
    /// Optional rules shared by the product's agents.
    pub rules: &'a str,
    /// Agent display name. A description such as "29-year-old baker" also
    /// works, and [`Conduct::Conversation`] allows an empty one.
    pub name: &'a str,
    /// How the agent addresses the person.
    pub voice: &'a str,
    /// What the agent is responsible for.
    pub duties: &'a str,
    /// How it carries out those duties.
    pub method: &'a str,
    /// Required session tools. These names are never inserted into the instructions.
    pub needs: &'a [&'a str],
}

/// A definition was rejected as a whole.
#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Invalid {
    /// A required field has no content.
    Missing(&'static str),
    /// A display name could change the structure of the instructions.
    Name(&'static str),
    /// The combined definition exceeds the input budget.
    Oversize,
    /// The session lacks a tool the product requires.
    Unavailable(String),
    /// The product requested multiple copies of the common rules.
    RepeatedSlot,
}

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(field) => write!(f, "provide a nonblank {field}"),
            Self::Name(field) => write!(
                f,
                "use 1–64 characters for {field}, starting and ending with a letter or digit. \
                 Inside, allow letters, digits, single spaces, dots, apostrophes, hyphens and underscores"
            ),
            Self::Oversize => write!(
                f,
                "shorten the definition to {MAX_BYTES} UTF-8 bytes or fewer"
            ),
            Self::Unavailable(tool) => write!(f, "register tool `{tool}` or remove it from needs"),
            Self::RepeatedSlot => write!(f, "use {SLOT} only once in product rules"),
        }
    }
}

impl std::error::Error for Invalid {}

fn display_name(field: &'static str, value: &str) -> Result<(), Invalid> {
    if value.chars().count() > 64
        || !value.starts_with(char::is_alphanumeric)
        || !value.ends_with(char::is_alphanumeric)
        || value.contains("  ")
        || !value
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '.' | '\'' | '’' | '-' | '_'))
    {
        return Err(Invalid::Name(field));
    }
    Ok(())
}

/// "29-year-old baker", "a retired teacher" or "Muslim woman from Busan": a
/// description of somebody, which does not read as a name.
fn descriptive(name: &str) -> bool {
    const LINKS: [&str; 14] = [
        "of", "the", "de", "da", "di", "la", "le", "van", "von", "der", "den", "bin", "al", "and",
    ];
    let first = name.split(' ').next().unwrap_or_default();
    let lower = |word: &str| word.starts_with(|c: char| c.is_lowercase());
    name.starts_with(|c: char| c.is_ascii_digit()) && name.contains([' ', '-'])
        || name.contains(' ')
            && (matches!(first.to_lowercase().as_str(), "a" | "an")
                || name
                    .split(' ')
                    .any(|word| lower(word) && !LINKS.contains(&word)))
}

impl Definition<'_> {
    /// Assemble the fixed instructions using the tools offered at session creation.
    ///
    /// # Errors
    /// Rejects incomplete, malformed or oversized definitions and unavailable tools.
    pub fn compile(&self, tools: &[&str]) -> Result<String, Invalid> {
        self.compile_with_specialist(tools, "")
    }

    /// Place a host-selected procedure after the common rules and before product text.
    /// A single legacy `{{shared}}` marker separates product sections.
    ///
    /// # Errors
    /// Rejects invalid definitions, unavailable tools or an oversized combined input.
    pub fn compile_with_specialist(
        &self,
        tools: &[&str],
        specialist: &str,
    ) -> Result<String, Invalid> {
        self.compile_as(Conduct::Work, tools, specialist)
    }

    /// Choose the common rules that open the instructions.
    ///
    /// # Errors
    /// Rejects invalid definitions, unavailable tools or an oversized combined input.
    pub fn compile_as(
        &self,
        conduct: Conduct,
        tools: &[&str],
        specialist: &str,
    ) -> Result<String, Invalid> {
        let talks = conduct == Conduct::Conversation;
        let Self {
            product,
            rules,
            name,
            voice,
            duties,
            method,
            needs,
        } = *self;
        let mut remaining = MAX_BYTES
            .checked_sub(specialist.len())
            .ok_or(Invalid::Oversize)?;
        for (field, value) in [
            ("product", product),
            ("name", name),
            ("voice", voice),
            ("duties", duties),
            ("method", method),
            ("rules", rules),
        ] {
            remaining = remaining
                .checked_sub(value.len())
                .ok_or(Invalid::Oversize)?;
            let optional =
                field == "rules" || (talks && matches!(field, "name" | "duties" | "method"));
            if !optional && value.trim().is_empty() {
                return Err(Invalid::Missing(field));
            }
        }
        display_name("product", product)?;
        // Blank only where the conduct allows it.
        let name = if name.trim().is_empty() { "" } else { name };
        if !name.is_empty() {
            display_name("name", name)?;
        }
        for &tool in needs {
            remaining = remaining.checked_sub(tool.len()).ok_or(Invalid::Oversize)?;
            if tool.trim().is_empty() {
                return Err(Invalid::Missing("tool name in needs"));
            }
            if !tools.contains(&tool) {
                return Err(Invalid::Unavailable(tool.into()));
            }
        }
        let (before, after) = rules.split_once(SLOT).unwrap_or((rules, ""));
        if after.contains(SLOT) {
            return Err(Invalid::RepeatedSlot);
        }
        let floor = if talks { CONVERSATION } else { SHARED };
        let mut base = floor.trim().to_owned();
        for section in [specialist.trim(), before.trim(), after.trim()] {
            if !section.is_empty() {
                base.push_str("\n\n");
                base.push_str(section);
            }
        }
        let mut identity = match (name, talks) {
            ("", _) => String::new(),
            (name, true) if descriptive(name) => format!("Your character: {name}."),
            (name, false) if descriptive(name) => format!("Your role: {name}, for {product}."),
            // A bookseller or a friend is not the product's agent.
            (name, true) => format!("You are {name}."),
            (name, false) => format!("You are {name}, a {product} agent."),
        };
        if !duties.trim().is_empty() {
            if !identity.is_empty() {
                identity.push('\n');
            }
            identity.push_str("Your domain: ");
            identity.push_str(duties.trim());
        }
        let mut manner = voice.trim().to_owned();
        if !method.trim().is_empty() {
            manner.push('\n');
            manner.push_str(method.trim());
        }
        Ok([base, identity, manner]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"))
    }
}
