// SPDX-License-Identifier: AGPL-3.0-only
//! Compare a worker's claims to the approved output list and the files left
//! in its fresh private directory. The caller must first reap the entire tree.
use psyche_outlets::worker::Artifact;
use std::{fs, path::Path};

/// Trusted instructions for a fresh worker. A kit can narrow a grant,
/// never enlarge it. None retains the host's normal child restrictions.
pub struct Worker {
    pub fixed: String,
    pub kit_tools: Option<Vec<String>>,
}

impl Worker {
    pub fn permits(&self, tool: &str) -> bool {
        self.kit_tools
            .as_ref()
            .is_none_or(|tools| tools.iter().any(|name| name == tool))
    }

    pub fn compatible(&self, grant: &psyche_types::ChildGrant) -> bool {
        self.kit_tools.as_ref().is_none_or(|tools| {
            !tools.is_empty()
                && tools.len() == grant.tools.len()
                && tools.iter().all(|t| grant.tools.contains(t))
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
pub fn settlement(items: &[psyche_types::Item]) -> (&'static str, Option<String>) {
    use psyche_types::{Entry, How};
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
