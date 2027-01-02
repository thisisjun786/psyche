// SPDX-License-Identifier: AGPL-3.0-only
//! A host registers one procedure per opening. Selection only narrows the
//! host's inventory. Bodies returned here belong to the opening journal.
use crate::Error;
use crate::compose::WorkKit;
use crate::pack::Packs;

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

macro_rules! parts {
    ($keys:ident, $find:ident, $folder:literal, $($name:literal),+ $(,)?) => {
        /// The keys of `workflows/index.yaml` on this axis.
        pub(crate) const $keys: &[&str] = &[$($name),+];
        fn $find(key: &str) -> Option<&'static str> {
            Some(match key {
                $($name => include_str!(concat!("../workflows/", $folder, "/", $name, ".md")),)+
                _ => return None,
            })
        }
    };
}

// How a request is sorted. These parts belong to no subject, so both packs and
// every scenario can refer to them.
parts!(
    HOW,
    how_part,
    "how",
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
parts!(
    WHAT,
    what_part,
    "what",
    "code",
    "document",
    "draft",
    "media",
    "operations",
    "plan",
    "record",
    "topic"
);

impl Registration<'_> {
    /// Whether every name in it exists, before any session selects it.
    ///
    /// # Errors
    /// The same as [`pin`](Self::pin), which names an unknown method, target or kit.
    pub fn check(&self, packs: &Packs) -> Result<(), Error> {
        self.pin(packs, &[], &[]).map(drop)
    }

    /// Missing capabilities or tools disable a procedure. A malformed
    /// registration is a configuration error, never a fallback to another kit.
    /// The text of a kit comes from `packs`.
    pub fn pin(
        &self,
        packs: &Packs,
        declared: &[String],
        available: &[&str],
    ) -> Result<Option<String>, Error> {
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
        let unknown = |what, name: &str| Error::Unknown(what, name.into());
        // Validate the selected procedure even when its tools are unavailable.
        let mut needs = Vec::new();
        let mut body = match self.procedure {
            Conversation(how, what) | Goal(how, what) => {
                let method = how_part(how).ok_or_else(|| unknown("workflow method", how))?;
                let target = what_part(what).ok_or_else(|| unknown("workflow target", what))?;
                let mut body = format!("{}\n\n{}", criteria(method)?, criteria(target)?);
                if what == "code" && how == "work-on" {
                    let kit = packs.kit("code").ok_or_else(|| unknown("kit", "code"))?;
                    body.push_str("\n\n");
                    body.push_str(WorkKit::packed(kit)?.opening());
                }
                body
            }
            Worker(id) if id.trim().is_empty() => return Err(Error::Invalid("worker kind")),
            Worker(id) => match packs.kit(id) {
                Some(kit) => {
                    let kit = WorkKit::packed(kit)?;
                    needs.clone_from(&kit.needs);
                    kit.run().into()
                }
                // A kit of the product's own needs a name and instructions.
                None if self.instructions.trim().is_empty() => {
                    return Err(unknown("worker kind without instructions", id));
                }
                None => String::new(),
            },
        };
        let (Conversation(_, kind) | Goal(_, kind) | Worker(kind)) = self.procedure;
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
            || !needs.iter().all(|name| self.tools.contains(name))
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

/// What a good result of this playbook has, for work outside a conversation.
pub(crate) fn playbook(how: &str, what: Option<&str>) -> Option<String> {
    let mut text = criteria(how_part(how)?).ok()?;
    if let Some(target) = what {
        text += "\n\n";
        text += &criteria(what_part(target)?).ok()?;
    }
    Some(text)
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
