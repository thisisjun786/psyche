// SPDX-License-Identifier: AGPL-3.0-only
//! Compare a worker's claims to the approved output list and the files left
//! in its fresh private directory. The caller must first reap the entire tree.
use psys_outlets::worker::Artifact;
use psys_types::output::LOOK_BACK;
use std::{fs, path::Path};

/// Trusted instructions for a fresh worker. A kit can narrow a grant,
/// never enlarge it. None retains the host's normal child restrictions.
pub struct Worker {
    pub fixed: String,
    pub kit_tools: Option<Vec<String>>,
}

impl Worker {
    /// Reading back its own results is no tool of the work, so no kit has to
    /// name it.
    pub fn permits(&self, tool: &str) -> bool {
        tool == LOOK_BACK
            || self
                .kit_tools
                .as_ref()
                .is_none_or(|tools| tools.iter().any(|name| name == tool))
    }

    pub fn compatible(&self, grant: &psys_types::ChildGrant) -> bool {
        let count = |tools: &[String]| tools.iter().filter(|t| *t != LOOK_BACK).count();
        self.kit_tools.as_ref().is_none_or(|tools| {
            !tools.is_empty()
                && count(tools) == count(&grant.tools)
                && tools
                    .iter()
                    .all(|t| t == LOOK_BACK || grant.tools.contains(t))
        })
    }
}

pub fn valid_outputs(outputs: &[String]) -> bool {
    !outputs.is_empty()
        && outputs.iter().enumerate().all(|(i, name)| {
            !name.trim().is_empty()
                && !name.contains(['/', '\\', '\0'])
                && name != "."
                && name != ".."
                && !outputs[..i].contains(name)
        })
}

/// Return the actual bytes in approval order, never a path for later reopening.
pub fn verify(root: &Path, outputs: &[String], claims: Vec<Artifact>) -> Option<Vec<Artifact>> {
    if !valid_outputs(outputs) || outputs.len() != claims.len() {
        return None;
    }
    outputs
        .iter()
        .map(|name| {
            let claim = claims.iter().find(|a| a.path == *name)?;
            let path = root.join(name);
            let meta = fs::symlink_metadata(&path).ok()?;
            if !meta.is_file() || meta.len() == 0 || meta.len() != claim.text.len() as u64 {
                return None;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.nlink() != 1 {
                    return None;
                }
            }
            let text = fs::read_to_string(path).ok()?;
            (text == claim.text).then(|| Artifact {
                path: name.clone(),
                text,
            })
        })
        .collect()
}

/// A dedicated external child delivers the checked receipts in journal order.
/// Its model cannot substitute an answer for a missing or uncertain result.
pub fn settlement(items: &[psys_types::Item]) -> (&'static str, Option<String>) {
    use psys_types::{Entry, How};
    let mut receipts = Vec::new();
    let mut failed = false;
    for item in items {
        if let Entry::ToolResult { how, text, .. } | Entry::LateTool { how, text, .. } = &item.event
        {
            match how {
                How::Done => receipts.push(text.as_str()),
                How::Unknown | How::Cut => return ("unknown", None),
                How::Blocked | How::Failed => failed = true,
            }
        }
    }
    if failed || receipts.is_empty() {
        ("failed", None)
    } else {
        ("done", Some(receipts.join("\n")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looking_back_fits_every_kit_and_every_saved_child() {
        let names = |tools: &[&str]| tools.iter().map(|t| (*t).to_owned()).collect::<Vec<_>>();
        let worker = Worker {
            fixed: String::new(),
            kit_tools: Some(names(&["read", "grep"])),
        };
        assert!(worker.permits(LOOK_BACK) && worker.permits("read"));
        assert!(!worker.permits("shell"));
        let fits = |tools: &[&str]| {
            worker.compatible(&psys_types::ChildGrant {
                tools: names(tools),
                folder: String::new(),
                limits: psys_types::Limits {
                    turns: 1,
                    retries: 1,
                    deaths: 1,
                    all_deaths: 1,
                    ms: 1,
                },
            })
        };
        assert!(fits(&["grep", "read"]) && fits(&["grep", LOOK_BACK, "read"]));
        assert!(!fits(&["read", LOOK_BACK]) && !fits(&["grep", "read", "shell"]));
    }
}
