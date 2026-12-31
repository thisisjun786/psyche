// SPDX-License-Identifier: AGPL-3.0-only
//! A host registers one procedure per opening. Selection only narrows the
//! host's inventory. Bodies returned here belong to the opening journal.
use crate::Error;

#[derive(Clone, Copy)]
pub enum Procedure<'a> {
    Conversation(&'a str, &'a str),
    Goal(&'a str, &'a str),
    Worker(&'a str),
}

pub struct Registration<'a> {
    pub procedure: Procedure<'a>,
    pub capability: &'a str,
    pub tools: &'a [String],
    pub instructions: &'a str,
}

const CODE: &str = include_str!("../kits/code/working.md");

macro_rules! parts {
    ($folder:literal, $kind:literal, $key:expr, $($name:literal),+) => {
        match $key {
            $($name => include_str!(concat!("../workflows/", $folder, "/", $name, ".md")),)+
            name => return Err(Error::Unknown($kind, name.into())),
        }
    };
}

impl Registration<'_> {
    /// Whether every name in it exists, before any session selects it.
    ///
    /// # Errors
    /// The same as [`pin`](Self::pin), which names an unknown method, target or kit.
    pub fn check(&self) -> Result<(), Error> {
        self.pin(&[], &[]).map(drop)
    }

    /// Missing capabilities or tools disable a procedure. A malformed
    /// registration is a configuration error, never a fallback to another kit.
    pub fn pin(&self, declared: &[String], available: &[&str]) -> Result<Option<String>, Error> {
        use Procedure::*;
        if self.capability.trim().is_empty()
            || self.tools.is_empty()
            || self
                .tools
                .iter()
                .enumerate()
                .any(|(i, t)| t.trim().is_empty() || self.tools[..i].contains(t))
        {
            return Err(Error::Invalid("procedure requirements"));
        }
        // Validate the selected procedure even when its tools are unavailable.
        let mut body = match self.procedure {
            Conversation(how, what) | Goal(how, what) => {
                let method = parts!(
                    "how",
                    "workflow method",
                    how,
                    "write",
                    "work-on",
                    "proceed",
                    "investigate",
                    "find-cause",
                    "organize",
                    "review",
                    "verify",
                    "sharpen",
                    "watch"
                );
                let target = parts!(
                    "what",
                    "workflow target",
                    what,
                    "code",
                    "document",
                    "draft",
                    "media",
                    "operations",
                    "plan",
                    "record",
                    "topic"
                );
                let mut body = format!("{}\n\n{}", criteria(method)?, criteria(target)?);
                if what == "code" && how == "work-on" {
                    body.push_str("\n\n");
                    body.push_str(CODE.trim());
                }
                body
            }
            Worker("code") => format!(
                "{}\n\n{}",
                CODE.trim(),
                include_str!("../kits/code/handoff.md").trim()
            ),
            Worker("browser") => include_str!("../kits/browser/working.md").trim().into(),
            Worker("operations") => include_str!("../kits/operations/working.md").trim().into(),
            Worker("research") => include_str!("../kits/research/working.md").trim().into(),
            Worker(id) if !id.trim().is_empty() && !self.instructions.trim().is_empty() => {
                String::new()
            }
            // A kit of the product's own needs a name and instructions.
            Worker(id) if !id.trim().is_empty() => {
                return Err(Error::Unknown(
                    "worker kind without instructions",
                    id.into(),
                ));
            }
            Worker(_) => return Err(Error::Invalid("worker kind")),
        };
        let kind = match self.procedure {
            Conversation(_, target) | Goal(_, target) | Worker(target) => target,
        };
        let (capability, minimum): (_, &[&str]) = match kind {
            "code" => ("coding", &["read", "edit", "shell"]),
            "operations" => ("operations", &["read", "shell"]),
            "browser" => ("browser", &["browser"]),
            "research" => ("research", &["read", "web_search"]),
            _ => (self.capability, &[]),
        };
        if self.capability != capability
            || !declared.iter().any(|c| c == capability)
            || !minimum
                .iter()
                .all(|name| self.tools.iter().any(|t| t == name))
            || !self.tools.iter().all(|t| available.contains(&t.as_str()))
        {
            return Ok(None);
        }
        if !self.instructions.trim().is_empty() {
            if !body.is_empty() {
                body.push_str("\n\n");
            }
            body.push_str(self.instructions.trim());
        }
        Ok(Some(body))
    }
}

// Use the portable criteria from each reviewed part for both opening types.
// Whole turn scripts also refer to tools and routing owned by another host.
fn criteria(file: &str) -> Result<String, Error> {
    let invalid = || Error::Invalid("workflow part");
    let (header, body) = file
        .strip_prefix("---\n")
        .and_then(|s| s.split_once("\n---\n"))
        .ok_or_else(invalid)?;
    let metadata: serde_norway::Value = serde_norway::from_str(header).map_err(|_| invalid())?;
    let mut lines = body.lines();
    let mut result = lines.next().ok_or_else(invalid)?.to_owned();
    let items: Vec<_> = lines.filter(|s| !s.is_empty()).collect();
    for index in metadata["goal"].as_sequence().ok_or_else(invalid)? {
        let n = index
            .as_u64()
            .and_then(|n| n.checked_sub(1))
            .ok_or_else(invalid)?;
        result.push('\n');
        result.push_str(items.get(n as usize).ok_or_else(invalid)?);
    }
    Ok(result)
}
