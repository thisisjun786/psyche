#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

use std::fmt;

pub mod adaptation;
pub mod advice;
mod assembly;
mod plugs;
pub use assembly::{Assembler, Evidence, Priority};
pub use plugs::{Behavior, Context};

const SHARED: &str = include_str!("../shared.md");
const SLOT: &str = "{{shared}}";
/// Combined input budget in UTF-8 bytes, including product rules.
pub const MAX_BYTES: usize = 128 * 1024;

/// Trusted, stable product configuration. Use notes for changing facts.
#[derive(Clone, Copy)]
pub struct Definition<'a> {
    /// Product display name.
    pub product: &'a str,
    /// Optional rules shared by the product's agents.
    pub rules: &'a str,
    /// Agent display name.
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

impl Definition<'_> {
    /// Assemble the fixed instructions using the tools offered at session creation.
    /// A single `{{shared}}` in product rules preserves an existing embedded layout.
    ///
    /// # Errors
    /// Rejects incomplete, malformed or oversized definitions and unavailable tools.
    pub fn compile(&self, tools: &[&str]) -> Result<String, Invalid> {
        let Self {
            product,
            rules,
            name,
            voice,
            duties,
            method,
            needs,
        } = *self;
        let mut remaining = MAX_BYTES;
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
            if field != "rules" && value.trim().is_empty() {
                return Err(Invalid::Missing(field));
            }
        }
        display_name("product", product)?;
        display_name("name", name)?;
        for &tool in needs {
            remaining = remaining.checked_sub(tool.len()).ok_or(Invalid::Oversize)?;
            if tool.trim().is_empty() {
                return Err(Invalid::Missing("tool name in needs"));
            }
            if !tools.contains(&tool) {
                return Err(Invalid::Unavailable(tool.into()));
            }
        }
        let shared = SHARED.trim();
        let base = match rules.trim().split_once(SLOT) {
            Some((_, after)) if after.contains(SLOT) => return Err(Invalid::RepeatedSlot),
            Some((before, after)) => format!("{before}{shared}{after}"),
            None if rules.trim().is_empty() => shared.to_owned(),
            None => format!("{shared}\n\n{}", rules.trim()),
        };
        Ok(format!(
            "{base}\n\nYou are {name}, a {product} agent.\nYour domain: {}\n\n{}\n{}",
            duties.trim(),
            voice.trim(),
            method.trim()
        ))
    }
}
