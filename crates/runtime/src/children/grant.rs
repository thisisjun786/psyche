// SPDX-License-Identifier: AGPL-3.0-only
use super::invalid;
use psyche_types::ChildGrant;
use std::{collections::HashMap, fs::File, io, path::Path};

pub(super) fn validate(grant: &ChildGrant) -> io::Result<()> {
    if !Path::new(&grant.folder).is_absolute()
        || !grant.is_subset_of(grant)
        || grant.tools.iter().any(|t| t.trim().is_empty())
    {
        return Err(invalid("invalid grant root or tool"));
    }
    Ok(())
}

// The journal holds the resolved path. Keep the directory alive during a
// dispatch session so that a replacement cannot even reuse its inode.
#[derive(Default)]
pub(super) struct Roots(HashMap<String, File>);

impl Roots {
    pub fn check(&mut self, parent: &ChildGrant, child: &ChildGrant) -> io::Result<()> {
        validate(child)?;
        if !child.is_subset_of(parent) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "child exceeds parent grant",
            ));
        }
        for folder in [&parent.folder, &child.folder] {
            let path = Path::new(folder);
            if path.canonicalize()?.as_os_str() != path.as_os_str() || !path.metadata()?.is_dir() {
                return Err(invalid("expected an existing canonical directory"));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let file = File::open(path)?;
                let current = file.metadata()?;
                let original = self.0.entry(folder.clone()).or_insert(file).metadata()?;
                if !current.is_dir()
                    || (current.dev(), current.ino()) != (original.dev(), original.ino())
                {
                    return Err(invalid("grant directory changed"));
                }
            }
        }
        Ok(())
    }
}
