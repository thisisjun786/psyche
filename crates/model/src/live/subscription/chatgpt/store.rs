// SPDX-License-Identifier: AGPL-3.0-only
//! One private file per Psyche slot, and a read-only view of a Codex folder.
use super::{
    AuthError,
    oauth::{Tokens, claims, usable},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

const MAX_FILE: u64 = 256 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Slot {
    version: u8,
    provider: String,
    account_id: String,
    #[serde(default)]
    fedramp: bool,
    access_token: String,
    refresh_token: String,
}

fn load(file: &Path) -> Result<Vec<u8>, std::io::Error> {
    let mut bytes = Vec::new();
    File::open(file)?
        .take(MAX_FILE + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

fn missing(error: std::io::Error, absent: AuthError) -> AuthError {
    if error.kind() == std::io::ErrorKind::NotFound {
        absent
    } else {
        AuthError::Storage
    }
}

pub(super) fn read(file: &Path) -> Result<Tokens, AuthError> {
    let absent = AuthError::SignInRequired;
    let info = fs::symlink_metadata(file).map_err(|error| missing(error, absent))?;
    if !info.is_file() || !private(&info) {
        return Err(AuthError::Storage);
    }
    let bytes = load(file).map_err(|error| missing(error, absent))?;
    let slot: Slot = serde_json::from_slice(&bytes).map_err(|_| AuthError::Storage)?;
    if slot.version != 1
        || slot.provider != "chatgpt"
        || ![&slot.account_id, &slot.access_token, &slot.refresh_token]
            .into_iter()
            .all(|value| usable(value))
    {
        return Err(AuthError::Storage);
    }
    Ok(Tokens {
        access: slot.access_token,
        refresh: slot.refresh_token,
        account: slot.account_id,
        fedramp: slot.fedramp,
    })
}

#[cfg(unix)]
fn private(info: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    info.permissions().mode() & 0o077 == 0
}
#[cfg(not(unix))]
fn private(_: &fs::Metadata) -> bool {
    true
}

fn owner_only(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    options
}

fn beside(file: &Path, suffix: &str) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// Write a sibling and rename it, so a crash leaves the old sign-in intact.
pub(super) fn write(file: &Path, tokens: &Tokens) -> Result<(), AuthError> {
    // That name belongs to the official client. Never replace its sign-in.
    if file.file_name().is_none_or(|name| name == "auth.json") {
        return Err(AuthError::Storage);
    }
    let slot = Slot {
        version: 1,
        provider: "chatgpt".into(),
        account_id: tokens.account.clone(),
        fedramp: tokens.fedramp,
        access_token: tokens.access.clone(),
        refresh_token: tokens.refresh.clone(),
    };
    let bytes = serde_json::to_vec(&slot).map_err(|_| AuthError::Storage)?;
    let draft = beside(file, ".new");
    let save = || {
        // Only the lock holder writes here, so this is a crashed leftover.
        match fs::remove_file(&draft) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let mut output =
            owner_only(OpenOptions::new().write(true).create_new(true)).open(&draft)?;
        output.write_all(&bytes)?;
        output.sync_all()?;
        fs::rename(&draft, file)?;
        #[cfg(unix)]
        if let Some(parent) = file.parent() {
            File::open(parent)?.sync_all()?;
        }
        Ok(())
    };
    save().map_err(|_| {
        let _ = fs::remove_file(&draft);
        AuthError::Storage
    })
}

/// Remove the sign-in and what a crash left of a newer one. The caller holds
/// the lock.
pub(super) fn remove(file: &Path) -> Result<bool, AuthError> {
    let gone = |path: &Path| match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(AuthError::Storage),
    };
    gone(&beside(file, ".new"))?;
    gone(file)
}

/// Serialize sign-in and renewal across processes. The lock ends on drop.
pub(super) async fn lock(file: &Path) -> Result<File, AuthError> {
    let folder = file.parent().ok_or(AuthError::Storage)?;
    if !folder.is_dir() {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder
            .recursive(true)
            .create(folder)
            .map_err(|_| AuthError::Storage)?;
    }
    let held = owner_only(OpenOptions::new().write(true).create(true).truncate(false))
        .open(beside(file, ".lock"))
        .map_err(|_| AuthError::Storage)?;
    // Longer than one refresh request may take.
    for _ in 0..600 {
        match held.try_lock() {
            Ok(()) => return Ok(held),
            Err(fs::TryLockError::WouldBlock) => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(fs::TryLockError::Error(_)) => return Err(AuthError::Storage),
        }
    }
    Err(AuthError::Temporary)
}

/// Read the official client's sign-in. This opens one file for reading and
/// returns no refresh token: spending it would sign the user out of Codex.
pub(super) fn linked(home: &Path) -> Result<Tokens, AuthError> {
    #[derive(Deserialize)]
    struct Auth {
        auth_mode: Option<String>,
        tokens: Option<Saved>,
    }
    #[derive(Deserialize)]
    struct Saved {
        access_token: String,
        #[serde(default)]
        id_token: String,
        account_id: Option<String>,
    }
    let absent = AuthError::NotSubscription;
    let bytes = load(&home.join("auth.json")).map_err(|error| missing(error, absent))?;
    let auth: Auth = serde_json::from_slice(&bytes).map_err(|_| AuthError::Storage)?;
    // An API key in the same file is deliberately not even parsed.
    if auth.auth_mode.is_some_and(|mode| mode != "chatgpt") {
        return Err(absent);
    }
    let saved = auth.tokens.ok_or(absent)?;
    let (own, identity) = (claims(&saved.access_token), claims(&saved.id_token));
    let account = saved
        .account_id
        .or(own.account)
        .or(identity.account)
        .filter(|id| usable(id))
        .ok_or(absent)?;
    if !usable(&saved.access_token) {
        return Err(absent);
    }
    Ok(Tokens {
        access: saved.access_token,
        refresh: String::new(),
        account,
        fedramp: own.fedramp || identity.fedramp,
    })
}
