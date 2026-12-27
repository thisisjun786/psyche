// SPDX-License-Identifier: MIT
//! Compare a worker's claims to the approved output list and the files left
//! in its fresh private directory. The caller must first reap the entire tree.
use psyche_outlets::worker::Artifact;
use std::{fs, path::Path};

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
