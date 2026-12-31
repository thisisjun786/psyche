// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche logout`. Psyche deletes only what it made itself. An official
//! client is asked to sign out, and every file outside `PSYCHE_HOME` is its own.
use super::{
    SETTING, missing,
    registry::{self, Lookup},
    settings, signed_in, usual_folder, variable,
};
use crate::{cli::Exit, program::Failure};
use psys_model::{Provider, SignIn, Subscription, keychain::Entry};
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

const USAGE: &str = "use psyche logout claude|chatgpt|codex|grok|grok-direct [ACCOUNT], psyche logout key:NAME, or psyche logout [PROVIDER] --all for every sign-in that Psyche keeps itself";
/// How long an official client may take to sign out.
const PATIENCE: Duration = Duration::from_secs(60);

fn config(why: impl Into<String>) -> Failure {
    Failure(Exit::Config, why.into())
}

fn failed(why: impl Into<String>) -> Failure {
    Failure(Exit::Failed, why.into())
}

/// # Errors
/// Names a wrong argument, or why the sign-in is still there.
pub fn logout(args: &[String], out: &mut impl Write) -> Result<Exit, Failure> {
    let usage = || Failure::new(Exit::Usage, USAGE);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let words: Vec<_> = args.iter().skip(1).map(String::as_str).collect();
    let said = match words[..] {
        ["--all"] => runtime.block_on(all(&Provider::ALL, &variable))?,
        [name, "--all"] => {
            let provider = Provider::parse(name).ok_or_else(usage)?;
            runtime.block_on(all(&[provider], &variable))?
        }
        [name] if !name.starts_with('-') => runtime.block_on(one(name, None, &variable))?,
        [name, account] if !name.starts_with('-') && !account.starts_with('-') => {
            runtime.block_on(one(name, Some(account), &variable))?
        }
        _ => return Err(usage()),
    };
    writeln!(out, "{said}")?;
    Ok(Exit::Success)
}

/// Sign out of one account, or delete one stored key.
pub(crate) async fn one(
    name: &str,
    account: Option<&str>,
    lookup: Lookup<'_>,
) -> Result<String, Failure> {
    let Some(provider) = Provider::parse(name) else {
        if account.is_some() {
            return Err(Failure::new(Exit::Usage, USAGE));
        }
        let name = name.strip_prefix("key:").unwrap_or(name).to_owned();
        // The keychain can wait for a person.
        let deleted = tokio::task::spawn_blocking(move || delete(&name)).await;
        return deleted.map_err(|_| failed("the system keychain did not answer"))?;
    };
    let settings = settings(provider, lookup).map_err(config)?;
    let account = match account {
        Some(account) => account.to_owned(),
        None => match &settings.sign_ins[..] {
            [only] => only.account.clone(),
            several => {
                let names: Vec<_> = several.iter().map(|s| s.account.as_str()).collect();
                return Err(Failure(
                    Exit::Usage,
                    format!(
                        "{name} has several accounts. Name one of {}",
                        names.join(", ")
                    ),
                ));
            }
        },
    };
    let sign_in = settings.sign_ins.iter().find(|s| s.account == account);
    let Some(sign_in) = sign_in else {
        return Err(Failure(Exit::Usage, format!("{name} has no such account")));
    };
    leave(&settings, sign_in, lookup).await
}

fn delete(name: &str) -> Result<String, Failure> {
    let entry = Entry::parse(name).map_err(|why| Failure(Exit::Usage, why.to_string()))?;
    let deleted = entry.delete();
    deleted.map_err(|why| failed(format!("{name}: {why}")))?;
    Ok(format!("Deleted the stored key {name}."))
}

/// Every sign-in that Psyche keeps itself. The official clients' own ones are
/// named instead, because other programs use them too.
async fn all(providers: &[Provider], lookup: Lookup<'_>) -> Result<String, Failure> {
    let (mut said, mut trouble) = (Vec::new(), Vec::new());
    for provider in providers {
        let settings = settings(*provider, lookup).map_err(config)?;
        for sign_in in &settings.sign_ins {
            let name = provider.name();
            let there = signed_in(&settings, sign_in, lookup);
            if kept(&settings, sign_in, lookup)? {
                // A slot that nobody signed in to still leaves the list.
                if there == Some(false) && provider.name() == sign_in.account {
                    continue;
                }
                match leave(&settings, sign_in, lookup).await {
                    Ok(text) => said.push(text),
                    Err(Failure(_, why)) => {
                        trouble.push(format!("{name} (account: {}): {why}", sign_in.account));
                    }
                }
            } else if there == Some(true) && *provider != Provider::ChatGpt {
                said.push(format!(
                    "Left {name} (account: {}) alone, because its own client uses it. psyche logout {name} signs that out too.",
                    sign_in.account
                ));
            }
        }
    }
    if !trouble.is_empty() {
        said.extend(trouble);
        return Err(failed(said.join("\n")));
    }
    if said.is_empty() {
        said.push("Psyche keeps no sign-in.".into());
    }
    Ok(said.join("\n"))
}

/// Whether Psyche made this sign-in's folder or holds its file.
fn kept(settings: &Subscription, sign_in: &SignIn, lookup: Lookup) -> Result<bool, Failure> {
    Ok(settings.holds(&sign_in.account).is_some() || slotted(settings, sign_in, lookup)?)
}

/// Whether an official client signed in to a folder that Psyche made for it.
fn slotted(settings: &Subscription, sign_in: &SignIn, lookup: Lookup) -> Result<bool, Failure> {
    if usual_folder(settings.provider).is_none() || settings.provider == Provider::ChatGpt {
        return Ok(false);
    }
    let state = registry::state(lookup).map_err(config)?;
    let slot = registry::slot(settings.provider, &sign_in.account, &state);
    Ok(sign_in.directory.as_deref() == Some(&slot))
}

async fn leave(
    settings: &Subscription,
    sign_in: &SignIn,
    lookup: Lookup<'_>,
) -> Result<String, Failure> {
    let (provider, account) = (settings.provider, sign_in.account.as_str());
    let name = provider.name();
    let who = format!("{name} (account: {account})");
    let mut notes = Vec::new();
    let mut was = signed_in(settings, sign_in, lookup) != Some(false);
    if settings.holds(account).is_some() {
        was = settings
            .sign_out(account)
            .await
            .map_err(|_| failed("the sign-in file could not be removed"))?;
    } else if provider == Provider::ChatGpt {
        // Psyche reads the Codex sign-in but never changes it. It can only
        // stop using it, while another account is there to take its place.
        let others = settings.sign_ins.len() > 1;
        if !others || !registry::forget(provider, account, lookup).map_err(config)? {
            return Err(config(
                "this ChatGPT sign-in belongs to Codex, and Psyche only reads it. psyche logout codex signs Codex out",
            ));
        }
        settings.left(account, false);
        return Ok(format!(
            "Psyche no longer uses {who}. Codex itself is still signed in on this computer."
        ));
    } else {
        let slotted = slotted(settings, sign_in, lookup)?;
        match settings.logout(account) {
            // An empty slot has nothing to sign out.
            _ if slotted && !was => {}
            Ok(command) => {
                if !run(command).await {
                    return Err(failed(format!(
                        "the official {name} client did not confirm the sign-out, so {who} may still be signed in"
                    )));
                }
                if !slotted {
                    notes.push(format!(
                        "The {name} client itself is signed out on this computer too."
                    ));
                }
            }
            Err(_) if provider == Provider::Antigravity && slotted => notes.push(
                "Only the folder here was removed. A sign-in that the client keeps in a system keyring can still be there."
                    .into(),
            ),
            Err(_) if provider == Provider::Antigravity && sign_in.directory.is_some() => {
                return Err(config(format!(
                    "the official {name} client can only sign out of its usual folder, so {who} is still signed in"
                )));
            }
            Err(_) if slotted => notes.push(format!(
                "The official {name} client was not found, so only the files here were removed."
            )),
            Err(_) => return Err(config(missing(provider))),
        }
        if slotted && let Some(folder) = &sign_in.directory {
            remove(folder)
                .map_err(|_| failed(format!("the folder of {who} could not be removed")))?;
        }
    }
    let listed = registry::forget(provider, account, lookup).map_err(config)?;
    settings.left(account, !listed);
    if lookup(SETTING).map_err(config)?.is_some() {
        notes.push(format!("{SETTING} may still list it."));
    }
    let done = if was {
        format!("Signed out of {who}.")
    } else {
        format!("{who} was not signed in.")
    };
    notes.insert(0, done);
    Ok(notes.join(" "))
}

/// Remove a folder that Psyche made. A link in its place is only unlinked.
fn remove(folder: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(folder) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(kind) if kind.is_dir() => std::fs::remove_dir_all(folder),
        Ok(_) => std::fs::remove_file(folder),
    }
}

/// Run a client's sign-out. Its words can name the account, so none are kept.
async fn run(command: Command) -> bool {
    let mut command = tokio::process::Command::from(command);
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn();
    let Ok(mut child) = child else { return false };
    let ended = tokio::time::timeout(PATIENCE, child.wait()).await;
    matches!(ended, Ok(Ok(status)) if status.success())
}
