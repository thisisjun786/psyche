// SPDX-License-Identifier: AGPL-3.0-only
//! The accounts that Psyche remembers by itself, in
//! `PSYCHE_HOME/subscriptions/accounts.json`.
//!
//! The file has the form of `PSYCHE_SUBSCRIPTIONS`, which replaces it as a
//! whole while it is set. It holds labels, folders and their order. A
//! credential never goes in here.
use super::{SETTING, own_directory, settings, signed_in};
use crate::config;
use psys_model::{Provider, SignIn, Subscription};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};

const FILE: &str = "accounts.json";
const LONGEST: usize = 64;
const MAX_FILE: u64 = 1024 * 1024;

pub(crate) type Lookup<'a> = &'a (dyn Fn(&str) -> Result<Option<String>, String> + Sync);
/// A lookup that stays on this thread.
type Local<'a> = &'a dyn Fn(&str) -> Result<Option<String>, String>;

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    accounts: Vec<Known>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pin: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    order: Vec<String>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Known {
    account: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    config_dir: Option<PathBuf>,
}

impl Saved {
    fn lists(&self, account: &str) -> bool {
        self.accounts.iter().any(|known| known.account == account)
    }
}

/// Where Psyche keeps its own side of every subscription.
pub(super) fn state(lookup: Local) -> Result<PathBuf, String> {
    let home = config::home_from(|name| lookup(name).ok().flatten().map(OsString::from))?;
    std::path::absolute(home.join("subscriptions")).map_err(|_| "PSYCHE_HOME cannot be used".into())
}

fn damaged() -> String {
    format!("subscriptions/{FILE} in PSYCHE_HOME is damaged. Correct it or remove it")
}

fn read(state: &Path) -> Result<Map<String, Value>, String> {
    let mut text = String::new();
    match File::open(state.join(FILE)) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Map::new()),
        opened => opened.and_then(|file| file.take(MAX_FILE).read_to_string(&mut text)),
    }
    .map_err(|_| damaged())?;
    serde_json::from_str(&text).map_err(|_| damaged())
}

/// What the file says about one provider, in the form of `PSYCHE_SUBSCRIPTIONS`.
/// A newer version may know other providers, which are left alone.
pub(super) fn listing(provider: Provider, lookup: Local) -> Result<Option<String>, String> {
    let entry = read(&state(lookup)?)?.remove(provider.name());
    Ok(entry
        .map(|entry| Value::Object(Map::from_iter([(provider.name().into(), entry)])).to_string()))
}

fn folder(path: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(path)
}

/// Change one provider's accounts while no other process does. A change that
/// fails writes nothing.
fn update<T>(
    provider: Provider,
    lookup: Lookup,
    change: impl FnOnce(&mut Saved) -> Result<T, String>,
) -> Result<T, String> {
    editable(lookup)?;
    let failed = |_| format!("cannot save subscriptions/{FILE} in PSYCHE_HOME");
    let state = state(lookup)?;
    folder(&state).map_err(failed)?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(state.join("accounts.lock"))
        .map_err(failed)?;
    lock.lock().map_err(failed)?;
    let mut table = read(&state)?;
    let mut saved = match table.remove(provider.name()) {
        Some(Value::Array(accounts)) => Saved {
            accounts: serde_json::from_value(accounts.into()).map_err(|_| damaged())?,
            ..Saved::default()
        },
        Some(entry) => serde_json::from_value(entry).map_err(|_| damaged())?,
        None => found(provider, lookup)?,
    };
    let result = change(&mut saved)?;
    saved
        .order
        .retain(|name| saved.accounts.iter().any(|known| known.account == *name));
    let accounts = &saved.accounts;
    saved
        .pin
        .take_if(|pin| accounts.iter().all(|known| known.account != *pin));
    if !saved.accounts.is_empty() {
        let entry = serde_json::to_value(saved).map_err(|_| damaged())?;
        table.insert(provider.name().into(), entry);
    }
    write(&state, &table).map_err(failed)?;
    Ok(result)
}

/// Replace the file in one step. A new temporary file is readable only by its owner.
fn write(state: &Path, table: &Map<String, Value>) -> std::io::Result<()> {
    let mut next = tempfile::NamedTempFile::new_in(state)?;
    next.write_all(&serde_json::to_vec_pretty(table)?)?;
    next.as_file().sync_all()?;
    next.persist(state.join(FILE))?;
    Ok(())
}

/// The sign-in that takes part while the file says nothing, so that adding
/// another account does not drop it.
fn found(provider: Provider, lookup: Lookup) -> Result<Saved, String> {
    let current = settings(provider, lookup)?;
    let known = current
        .sign_ins
        .iter()
        .filter(|sign_in| signed_in(&current, sign_in, lookup) != Some(false))
        .map(|sign_in| known(provider, sign_in, &state(lookup)?))
        .collect::<Result<_, String>>()?;
    Ok(Saved {
        accounts: known,
        ..Saved::default()
    })
}

fn known(provider: Provider, sign_in: &SignIn, state: &Path) -> Result<Known, String> {
    let implied = sign_in.managed
        || (provider == Provider::GrokDirect
            && sign_in.directory.as_deref() == Some(&state.join(provider.name())));
    Ok(Known {
        account: sign_in.account.clone(),
        config_dir: sign_in.directory.clone().filter(|_| !implied),
    })
}

/// While the variable is set, it alone decides.
pub(super) fn editable(lookup: Lookup) -> Result<(), String> {
    match lookup(SETTING)? {
        None => Ok(()),
        Some(_) => Err(format!(
            "{SETTING} is set and decides the accounts. Change it there, or unset it"
        )),
    }
}

/// The folder of a named account that Psyche made for it. The label can hold
/// any text, so an unusual one becomes a digest.
pub(super) fn slot(provider: Provider, account: &str, state: &Path) -> PathBuf {
    if provider == Provider::ChatGpt {
        return own_directory(state, account);
    }
    // Some disks do not tell upper and lower case apart.
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_');
    let name = if account.len() <= LONGEST && account.bytes().all(plain) {
        account.to_owned()
    } else {
        let digest = base16ct::lower::encode_string(&Sha256::digest(account));
        format!("account.{}", &digest[..16])
    };
    state.join(provider.name()).join(name)
}

/// The settings to sign in with, and the account's label. A new label gets a
/// folder of its own at once, but is remembered only by [`remember`].
pub(super) fn prepare(
    provider: Provider,
    account: Option<&str>,
    lookup: Lookup,
) -> Result<(Subscription, String), String> {
    let mut settings = settings(provider, lookup)?;
    let account = match account {
        Some(account) => account,
        None => &settings.sign_ins[0].account.clone(),
    };
    if settings
        .sign_ins
        .iter()
        .any(|known| known.account == account)
    {
        return Ok((settings, account.into()));
    }
    if lookup(SETTING)?.is_some() {
        return Err(format!("this account is not listed in {SETTING}"));
    }
    if account.trim().is_empty()
        || account.chars().count() > LONGEST
        || account.contains(char::is_control)
        || account.starts_with('-')
    {
        return Err(format!(
            "an account label is at most {LONGEST} characters, without control characters or a leading hyphen"
        ));
    }
    if let Some(client) = &settings.oauth
        && !client.stays_free(account)
    {
        return Err(
            "add this account to paid_usage_off in PSYCHE_GROK_OAUTH first, once its pay-as-you-go and prepaid credits are off".into(),
        );
    }
    let state = state(lookup)?;
    // The provider's own name means the client's usual sign-in.
    let usual = account == provider.name();
    let directory = match provider {
        Provider::GrokDirect if usual => Some(state.join(provider.name())),
        _ if usual && provider != Provider::ChatGpt => None,
        _ => Some(slot(provider, account, &state)),
    };
    if let Some(directory) = &directory {
        folder(directory).map_err(|_| "cannot create a folder for this account in PSYCHE_HOME")?;
    }
    settings.sign_ins.push(SignIn {
        account: account.into(),
        directory,
        managed: provider == Provider::ChatGpt,
    });
    Ok((settings, account.into()))
}

/// Remember an account that has just signed in. Returns whether it is new.
pub(super) fn remember(
    settings: &Subscription,
    account: &str,
    lookup: Lookup,
) -> Result<bool, String> {
    let provider = settings.provider;
    if lookup(SETTING)?.is_some() {
        return Ok(false);
    }
    // One sign-in under its usual name needs no list.
    let listed = listing(provider, lookup)?.is_some();
    if !listed && account == provider.name() {
        return Ok(false);
    }
    let sign_in = settings.sign_ins.iter().find(|s| s.account == account);
    let sign_in = sign_in.ok_or("unknown account")?;
    let new = known(provider, sign_in, &state(lookup)?)?;
    update(provider, lookup, |saved| {
        if saved.lists(account) {
            return Ok(false);
        }
        saved.accounts.push(new);
        Ok(true)
    })
}

/// Take an account off the list. Returns whether it was there.
pub(super) fn forget(provider: Provider, account: &str, lookup: Lookup) -> Result<bool, String> {
    if lookup(SETTING)?.is_some() || listing(provider, lookup)?.is_none() {
        return Ok(false);
    }
    update(provider, lookup, |saved| {
        let before = saved.accounts.len();
        saved.accounts.retain(|known| known.account != account);
        Ok(saved.accounts.len() < before)
    })
}

fn unlisted(provider: Provider, saved: &Saved) -> String {
    let names: Vec<_> = saved.accounts.iter().map(|known| &*known.account).collect();
    let name = provider.name();
    if names.is_empty() {
        format!("{name} has no account yet. Sign in with psyche login {name} ACCOUNT")
    } else {
        format!("{name} has no such account. It has {}", names.join(", "))
    }
}

/// Start new conversations on this account, or on none in particular.
pub(super) fn pin(provider: Provider, account: Option<&str>, lookup: Lookup) -> Result<(), String> {
    update(provider, lookup, |saved| {
        if account.is_some_and(|account| !saved.lists(account)) {
            return Err(unlisted(provider, saved));
        }
        saved.pin = account.map(str::to_owned);
        Ok(())
    })
}

/// Use these accounts first. An empty list goes back to the room they have left.
pub(super) fn order(provider: Provider, accounts: &[String], lookup: Lookup) -> Result<(), String> {
    update(provider, lookup, |saved| {
        if accounts.iter().any(|account| !saved.lists(account)) {
            return Err(unlisted(provider, saved));
        }
        let mut seen = Vec::new();
        for account in accounts {
            if seen.contains(account) {
                return Err("name each account once".into());
            }
            seen.push(account.clone());
        }
        saved.order = seen;
        Ok(())
    })
}
