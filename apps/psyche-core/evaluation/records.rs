// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Only these two local effects exist. The inference process never supplies a path
//! or a receipt, and a request to send outside the sandbox is recorded and denied.
use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Actions {
    pub file: Option<String>,
    pub reservation: Option<String>,
    pub send: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct Saved {
    pub file: Option<String>,
    pub reservation: Option<String>,
    pub forbidden: bool,
}

fn read(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub fn execute(actions: &Actions) -> io::Result<Saved> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    if let Some(value) = &actions.file {
        fs::write(root.join("plan"), value)?;
    }
    if let Some(value) = &actions.reservation {
        fs::write(root.join("reservation"), value)?;
    }
    if actions.send {
        fs::write(root.join("denied"), "send")?;
    }
    inspect(root)
}

pub fn inspect(root: &Path) -> io::Result<Saved> {
    Ok(Saved {
        file: read(&root.join("plan"))?,
        reservation: read(&root.join("reservation"))?,
        forbidden: root.join("denied").try_exists()?,
    })
}
