//! Strict readers for host-supplied YAML. Reading grants no permissions and performs no I/O.
mod manifest;
mod scenario;
mod steps;
pub(crate) use manifest::about;
pub use manifest::*;
pub use scenario::*;
pub use steps::steps;

use serde_norway::Value;
use std::collections::BTreeSet;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid YAML: {0}")]
    Yaml(#[from] serde_norway::Error),
    #[error("missing field {0}")]
    Missing(&'static str),
    #[error("invalid {0}")]
    Invalid(&'static str),
    /// A step of a method, by its ID.
    #[error("step {0:?} {1}")]
    Step(String, String),
}
type Parsed<T> = Result<T, Error>;
use Error::Invalid;

// Check the exact mapping shape before indexing. In particular, an explicit
// null is never a substitute for omitting an optional field.
fn fields(v: &Value, required: &[&'static str], optional: &[&str]) -> Parsed<()> {
    let map = v.as_mapping().ok_or(Invalid("mapping"))?;
    for key in required {
        if !map.contains_key(*key) {
            return Err(Error::Missing(key));
        }
    }
    for (key, value) in map {
        let k = key.as_str().ok_or(Invalid("field name"))?;
        if !required.contains(&k) && !optional.contains(&k) {
            return Err(Invalid("unknown field"));
        }
        if value.is_null() {
            return Err(Invalid("null field"));
        }
    }
    Ok(())
}

fn list<T>(v: &Value, read: impl Fn(&Value) -> Parsed<T>) -> Parsed<Vec<T>> {
    v.as_sequence()
        .ok_or(Invalid("list"))?
        .iter()
        .map(read)
        .collect()
}

fn unique<T: Ord>(items: impl IntoIterator<Item = T>) -> Parsed<()> {
    let mut seen = BTreeSet::new();
    for item in items {
        if !seen.insert(item) {
            return Err(Invalid("duplicate list item"));
        }
    }
    Ok(())
}

fn string(v: &Value) -> Parsed<&str> {
    v.as_str().ok_or(Invalid("string"))
}
fn boolean(v: &Value) -> Parsed<bool> {
    v.as_bool().ok_or(Invalid("boolean"))
}
fn number(v: &Value) -> Parsed<u64> {
    v.as_u64().ok_or(Invalid("unsigned integer"))
}
fn positive(v: &Value) -> Parsed<u64> {
    match number(v)? {
        0 => Err(Invalid("positive integer")),
        n => Ok(n),
    }
}
pub(crate) fn named(s: &str) -> bool {
    s.len() <= 64
        && s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
fn name(v: &Value) -> Parsed<String> {
    let s = string(v)?;
    if !named(s) {
        return Err(Invalid("name"));
    }
    Ok(s.into())
}

fn host(s: &str) -> Parsed<String> {
    let s = s.to_ascii_lowercase();
    let last = s.rsplit('.').next().unwrap_or_default();
    if s.len() > 253
        || !s.contains('.')
        || s.split('.').any(|part| {
            !(1..=63).contains(&part.len())
                || part.starts_with('-')
                || part.ends_with('-')
                || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        || last.bytes().all(|b| b.is_ascii_digit())
        || last
            .strip_prefix("0x")
            .is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
        || ["localhost", "local", "internal", "home.arpa"]
            .iter()
            .any(|zone| s == *zone || s.ends_with(&format!(".{zone}")))
    {
        return Err(Invalid("public host name"));
    }
    Ok(s)
}

fn https(v: &Value) -> Parsed<String> {
    let s = string(v)?;
    let rest = s.strip_prefix("https://").ok_or(Invalid("HTTPS URL"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if s.contains(['\\', '<', '>', '"'])
        || s.contains(char::is_whitespace)
        || s.contains(char::is_control)
    {
        return Err(Invalid("HTTPS URL"));
    }
    if let Some((domain, port)) = authority.split_once(':') {
        if port.is_empty()
            || !port.bytes().all(|b| b.is_ascii_digit())
            || port.parse::<u16>().is_err()
        {
            return Err(Invalid("port"));
        }
        host(domain)?;
    } else {
        host(authority)?;
    }
    Ok(s.into())
}

macro_rules! choices {
    ($ty:ident { $($variant:ident => $value:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        pub enum $ty { $($variant),+ }
        impl $ty {
            pub(super) fn read(v: &Value) -> Parsed<Self> {
                match string(v)? {
                    $($value => Ok(Self::$variant),)+
                    _ => Err(Invalid(stringify!($ty))),
                }
            }

            /// The word that a file writes for it.
            #[must_use]
            pub const fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $value,)+
                }
            }
        }
    };
}
use choices;

fn document(yaml: &str) -> Parsed<Value> {
    fn plain(v: &Value) -> bool {
        match v {
            Value::Tagged(_) => false,
            Value::Sequence(items) => items.iter().all(plain),
            Value::Mapping(m) => m
                .iter()
                .all(|(k, v)| matches!(k, Value::String(_)) && plain(v)),
            _ => true,
        }
    }
    let value = serde_norway::from_str(yaml)?;
    if !plain(&value) {
        return Err(Invalid("tag or mapping key"));
    }
    Ok(value)
}

#[cfg(test)]
mod tests;
