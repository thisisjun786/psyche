#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

use std::fmt;

mod plugs;
pub use plugs::{Behavior, Context};

const SHARED: &str = include_str!("../shared.md");
const SLOT: &str = "{{shared}}";
/// Combined input budget in UTF-8 bytes, including product rules.
pub const MAX_BYTES: usize = 128 * 1024;

/// Trusted, stable product configuration. Use notes for changing facts.
#[derive(Clone, Copy)]
pub struct Definition<'a> {
    /// Product identifier.
    pub product: &'a str,
    /// Optional rules shared by the product's agents.
    pub rules: &'a str,
    /// Agent identifier.
    pub name: &'a str,
    /// How the agent addresses the person.
    pub voice: &'a str,
    /// What the agent is responsible for.
    pub duties: &'a str,
    /// How it carries out those duties.
    pub method: &'a str,
}

/// A definition was rejected as a whole.
#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Invalid {
    /// A required field has no content.
    Missing(&'static str),
    /// An identifier could change the structure of the instructions.
    Name(&'static str),
    /// The combined definition exceeds the input budget.
    Oversize,
    /// A tool reference has no matching closing delimiter.
    Unclosed(&'static str),
    /// The session lacks a tool referenced in the definition.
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
                "use 1–64 letters or digits for {field}, with optional internal hyphens or underscores"
            ),
            Self::Oversize => write!(
                f,
                "shorten the definition to {MAX_BYTES} UTF-8 bytes or fewer"
            ),
            Self::Unclosed(field) => write!(f, "close the backtick in {field}"),
            Self::Unavailable(tool) => write!(f, "register tool `{tool}` or remove its rule"),
            Self::RepeatedSlot => write!(f, "use {SLOT} only once in product rules"),
        }
    }
}

impl std::error::Error for Invalid {}

fn identifier(field: &'static str, value: &str) -> Result<(), Invalid> {
    if value.chars().count() > 64
        || !value.starts_with(char::is_alphanumeric)
        || !value.ends_with(char::is_alphanumeric)
        || !value
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(Invalid::Name(field));
    }
    Ok(())
}

fn check_tools(field: &'static str, mut text: &str, tools: &[&str]) -> Result<(), Invalid> {
    while let Some((before, rest)) = text.split_once('`') {
        let (code, tail) = rest.split_once('`').ok_or(Invalid::Unclosed(field))?;
        // A Markdown link labels a resource, not a session tool.
        if !(before.ends_with('[') && tail.starts_with("]("))
            && !code.is_empty()
            && code
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            && !tools.contains(&code)
        {
            return Err(Invalid::Unavailable(code.into()));
        }
        text = tail;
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
        identifier("product", product)?;
        identifier("name", name)?;
        for (field, value) in [
            ("rules", rules),
            ("voice", voice),
            ("duties", duties),
            ("method", method),
        ] {
            check_tools(field, value, tools)?;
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
