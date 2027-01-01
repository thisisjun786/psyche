// SPDX-License-Identifier: AGPL-3.0-only
//! Where the key of an optional service comes from. Without one this program
//! does what it always did.
use psys_model::Clock;
use psys_model::keychain::Entry;
use psys_outlets::receipt::{Receipts, SavingReceipt, Savings};
use psys_runtime::drive::receipts::{FileLanes, FileSavings};
use psys_types::{Owner, SessionKey};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
};

/// Where every send of an optional service for this owner leaves its receipt.
/// `psyche cache` shows them. A lost one costs a line of warning only.
pub(crate) fn receipts(dir: &Path, owner: &Owner) -> Receipts {
    let (files, owner) = (FileLanes::at(dir), owner.clone());
    Arc::new(move |receipt| {
        if let Err(cause) = files.append(&owner, &receipt) {
            crate::report()(&format!("missing a usage receipt ({})", cause.0));
        }
    })
}

/// Where a session leaves what the shortening of its tool results spared.
/// `psyche cache --all` sums it up. A lost one costs a line of warning only.
pub(crate) fn savings(dir: &Path, key: &SessionKey) -> Savings {
    let (files, key) = (FileSavings::at(dir), key.clone());
    Arc::new(move |saving| {
        let receipt = SavingReceipt {
            session: key.name.clone(),
            at_ms: crate::live::Wall.now().0,
            saving,
        };
        if let Err(cause) = files.append(&key.owner, &receipt) {
            crate::report()(&format!("missing a saving receipt ({})", cause.0));
        }
    })
}

/// The places of one key, in the order they count.
pub(crate) struct Keys {
    /// Settings that hold the key or a `RIYA_` reference to it.
    pub names: [&'static str; 2],
    /// Below the home folder.
    pub file: &'static str,
    /// Asking the keychain can open a dialog, so only the owner turns it on.
    pub keychain: &'static str,
}

/// The setting without spaces around it. An empty one counts as absent.
pub(crate) fn set(env: impl Fn(&str) -> Option<OsString>, name: &str) -> Option<String> {
    let value = env(name)?.into_string().ok()?;
    Some(value.trim().to_owned()).filter(|value| !value.is_empty())
}

/// Anything but a clear no.
pub(crate) fn on(env: impl Fn(&str) -> Option<OsString>, name: &str) -> bool {
    let value = set(env, name).unwrap_or_default().to_ascii_lowercase();
    !matches!(value.as_str(), "0" | "off" | "false" | "no")
}

pub(crate) fn in_keychain(account: &str) -> Result<String, String> {
    let entry = Entry::for_account(account).map_err(|why| why.to_string())?;
    entry.key().map_err(|why| why.to_string())
}

impl Keys {
    /// The name of the place and the key or a reference to it.
    ///
    /// # Errors
    /// Names what is wrong with the place, never the key.
    pub fn find(
        &self,
        env: impl Fn(&str) -> Option<OsString>,
        keychain: &dyn Fn() -> Result<String, String>,
    ) -> Result<Option<(String, String)>, String> {
        let named = self.names.into_iter();
        let mut named = named.filter_map(|name| Some((name.to_owned(), set(&env, name)?)));
        let file = env("HOME").map(|home| PathBuf::from(home).join(self.file));
        Ok(if let Some(found) = named.next() {
            Some(found)
        } else if let Some(file) = file.filter(|file| file.exists()) {
            Some((format!("~/{}", self.file), self.reference(&file)?))
        } else if set(&env, self.keychain).is_some() && on(&env, self.keychain) {
            Some(("the keychain".to_owned(), keychain()?))
        } else {
            None
        })
    }

    /// Nobody but the owner may read the file.
    fn reference(&self, file: &Path) -> Result<String, String> {
        use std::os::unix::fs::PermissionsExt;
        let name = self.file;
        let mode = file.metadata().map(|found| found.permissions().mode());
        match (mode, file.to_str()) {
            (Ok(mode), Some(path)) if mode & 0o077 == 0 => Ok(format!("RIYA_FILE:{path}")),
            (Ok(_), Some(_)) => Err(format!("others can read ~/{name}. Run chmod 600 on it")),
            _ => Err(format!("~/{name} cannot be read")),
        }
    }
}
