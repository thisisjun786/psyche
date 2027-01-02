// SPDX-License-Identifier: AGPL-3.0-only
//! Official subscriptions signed in on this computer. This reads their names
//! and folders from the environment. It only asks whether a client is signed in,
//! and never keeps or passes on a credential.
use crate::program::Failure;
use crate::{cli::Exit, config, protocol::RouteState};
use psys_kit::provider_auth::Request;
use psys_model::{
    Cutoff, OAuthClient, Provider, SignIn, Subscription,
    adapter::{Account, Adapter, RiyaAdapter, State},
    chatgpt::{AuthError, codex_signed_in},
};
use psys_session_journal::tools::Effect;
use psys_types::{At, Cancel, ModelError};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::OsString,
    io::Write,
    path::{Path, PathBuf},
};

mod leaving;
mod registry;

pub use leaving::logout;
pub(crate) use leaving::one as sign_out;
pub(crate) use registry::Lookup;

pub(crate) const SETTING: &str = "PSYCHE_SUBSCRIPTIONS";
const GATEWAY: &str = "PSYCHE_GATEWAY";
/// Names the settings that [`defaults`] filled in, separated by commas. A
/// process that inherits them can then choose again for its own conversation.
const FOUND: &str = "PSYCHE_FOUND_SETTINGS";
/// The percentage of an allowance at which the owner wants to leave an account
/// that could go on with paid extra usage. Unset, only the provider decides.
const CUTOFF: &str = "PSYCHE_SUBSCRIPTION_LIMIT_PCT";
/// The product's own registration with xAI, for `grok-direct`.
const GROK_OAUTH: &str = "PSYCHE_GROK_OAUTH";

/// The model for background work when nobody chose one. The usual default
/// belongs to another provider.
pub(crate) const fn background_model(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "haiku",
        Provider::ChatGpt | Provider::Codex => "gpt-6-luna",
        Provider::Grok | Provider::GrokDirect => "grok-4.5",
        Provider::Antigravity => "gemini-4-hydrogen",
    }
}

/// The models a child can ask for on each subscription. An alias or an older
/// model still works where a setting names it.
pub(crate) const fn models(provider: Provider) -> &'static [&'static str] {
    match provider {
        Provider::Claude => &[
            "claude-fable-5-2",
            "claude-haiku-5-5",
            "claude-opus-5-6",
            "claude-sonnet-5-6",
        ],
        Provider::ChatGpt | Provider::Codex => &["gpt-6-luna", "gpt-6.2-sol", "gpt-6.3-astra"],
        Provider::Grok | Provider::GrokDirect => &["grok-4.5", "grok-4.6"],
        Provider::Antigravity => &[
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "gemini-4-carbon",
            "gemini-4-hydrogen",
            "gemini-4-neon",
            "gemini-helium",
        ],
    }
}

const SIGNED_OUT: &str = "provider not signed in";

/// Why no request can use this subscription. It looks at local files alone and
/// opens the connection without sending anything.
pub(crate) fn unusable(settings: &Subscription, lookup: Lookup) -> Option<&'static str> {
    if !present(settings, lookup) {
        return Some(SIGNED_OUT);
    }
    (!installed(settings)).then_some("official client not installed")
}

/// What earlier requests learned that keeps every account from this model.
pub(crate) fn obstacle(settings: &Subscription, model: &str) -> Option<&'static str> {
    let standings = standings(settings);
    if standings.iter().all(|account| account.needs_sign_in) {
        return Some(SIGNED_OUT);
    }
    let full = |family: &str| model.contains(family);
    let spent = |account: &psys_model::Standing| {
        account.needs_sign_in || account.limits.iter().any(|(family, _)| full(family))
    };
    standings.iter().all(spent).then_some("usage limit reached")
}

/// How long a refused sign-in counts as signed out if nothing here shows that
/// somebody signed in again. A keychain shows nothing, and a provider can refuse
/// by mistake, so after this a request may find out.
const REFUSED: u64 = 5 * 60_000;

/// What earlier requests learned about each account, without a refusal that may
/// be over. The official client signs in again without telling Psyche.
fn standings(settings: &Subscription) -> Vec<psys_model::Standing> {
    let now = psys_model::Clock::now(&crate::live::Wall).0;
    let mut standings = settings.standings();
    for (standing, sign_in) in standings.iter_mut().zip(&settings.sign_ins) {
        let Some(at) = standing.refused_at.filter(|_| !sign_in.absent()) else {
            continue;
        };
        let again = || signed_in_at(settings.provider, sign_in).is_some_and(|new| new > at);
        standing.needs_sign_in = now.saturating_sub(at) < REFUSED && !again();
    }
    standings
}

/// When the client last wrote its sign-in, in milliseconds since 1970.
fn signed_in_at(provider: Provider, sign_in: &SignIn) -> Option<u64> {
    let folder = sign_in.directory.clone().or_else(|| usual(provider))?;
    let written = |file: PathBuf| {
        let changed = std::fs::metadata(file).ok()?.modified().ok()?;
        let since = changed.duration_since(std::time::UNIX_EPOCH).ok()?;
        u64::try_from(since.as_millis()).ok()
    };
    match provider {
        // The client's other files change whenever it runs.
        Provider::Claude => written(folder.join(".credentials.json")),
        Provider::ChatGpt if sign_in.managed => None,
        Provider::ChatGpt | Provider::Codex | Provider::Grok => written(folder.join("auth.json")),
        // Psyche signs in by itself and then knows.
        Provider::GrokDirect => None,
        Provider::Antigravity => std::fs::read_dir(folder.join("antigravity-cli"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|file| antigravity_token(&file.file_name()))
            .filter_map(|file| written(file.path()))
            .max(),
    }
}

/// The variable that names the official client's executable, if Psyche runs
/// one, and the client's own variable for its folder, if there is a client.
const fn variables(provider: Provider) -> (Option<&'static str>, Option<&'static str>) {
    match provider {
        Provider::Claude => (Some("PSYCHE_CLAUDE_CLI"), Some("CLAUDE_CONFIG_DIR")),
        Provider::ChatGpt => (None, Some("CODEX_HOME")),
        Provider::Codex => (Some("PSYCHE_CODEX_CLI"), Some("CODEX_HOME")),
        Provider::Grok => (Some("PSYCHE_GROK_CLI"), Some("GROK_HOME")),
        Provider::GrokDirect => (None, None),
        Provider::Antigravity => (Some("PSYCHE_ANTIGRAVITY_BIN"), None),
    }
}

/// The provider in a setting such as `PSYCHE_GATEWAY=claude-subscription`.
pub(crate) fn selected(
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<Option<Provider>, &'static str> {
    let gateway = lookup(GATEWAY);
    let Some(name) = gateway
        .as_deref()
        .and_then(|g| g.strip_suffix("-subscription"))
    else {
        return Ok(None);
    };
    Provider::parse(name)
        .map(Some)
        .ok_or("PSYCHE_GATEWAY names an unknown subscription. Use claude-subscription, chatgpt-subscription, codex-subscription, grok-subscription, grok-direct-subscription or antigravity-subscription")
}

/// Whether the person chose the gateway, so that a session keeps to it.
pub(crate) fn pinned(lookup: impl Fn(&str) -> Option<String>) -> bool {
    let found = lookup(FOUND).unwrap_or_default();
    lookup(GATEWAY).is_some() && !found.split(',').any(|name| name == GATEWAY)
}

/// The provider's name for a person to read.
pub(crate) const fn title(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "Claude",
        Provider::ChatGpt => "ChatGPT",
        Provider::Codex => "ChatGPT through Codex",
        Provider::Grok => "Grok",
        Provider::GrokDirect => "Grok over HTTP",
        Provider::Antigravity => "Antigravity",
    }
}

/// The model for conversations when nobody chose one, and the request format
/// that the provider's subscription speaks.
pub(crate) const fn chat_model(provider: Provider) -> (&'static str, &'static str) {
    match provider {
        Provider::Claude => ("opus", "anthropic-messages"),
        Provider::ChatGpt | Provider::Codex => ("gpt-6.2-sol", "openai-responses"),
        Provider::Grok | Provider::GrokDirect => ("grok-4.5", "openai-responses"),
        Provider::Antigravity => ("gemini-4-neon", "anthropic-messages"),
    }
}

/// The effort of a new conversation when nobody chose one. Empty leaves it to
/// the provider.
pub(crate) fn chat_effort(provider: Option<Provider>, model: &str) -> &'static str {
    match provider {
        Some(Provider::Antigravity) if model == "gemini-4-neon" => "high",
        _ => "",
    }
}

/// What is known about the conversation that is about to open.
#[derive(Default)]
pub struct Opening {
    /// The request format it was recorded with, if it exists already.
    pub format: Option<&'static str>,
    /// The model named on the command line.
    pub model: Option<String>,
}

/// Whether the provider's subscription offers a model of this name.
fn offers(provider: Provider, model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    let has = |names: &[&str]| names.iter().any(|name| model.contains(name));
    match provider {
        Provider::Claude => has(&["claude", "opus", "sonnet", "haiku", "fable"]),
        Provider::ChatGpt | Provider::Codex => has(&["gpt", "codex"]),
        Provider::Grok | Provider::GrokDirect => has(&["grok"]),
        Provider::Antigravity => has(&["gemini"]),
    }
}

/// A sign-in that already exists on this computer. This opens no connection.
/// An earlier conversation keeps to a provider that speaks its request format,
/// and a model or format that somebody chose to one that takes it. Otherwise
/// one with room left comes before one known to be at its limit, and if every
/// one is, the first to open again is chosen.
fn found(
    lookup: impl Fn(&str) -> Result<Option<String>, String> + Sync,
    opening: impl Fn() -> Opening,
) -> Option<Provider> {
    let mut ready = ready_providers(&lookup, &|| antigravity_in_keychain(&lookup));
    if ready.len() < 2 {
        return ready.pop();
    }
    let opening = opening();
    let set = |name: &str| lookup(name).ok().flatten();
    let speaks = |provider: Provider, format: &str| chat_model(provider).1 == format;
    if let Some(format) = opening.format
        && ready.iter().any(|one| speaks(*one, format))
    {
        ready.retain(|one| speaks(*one, format));
    }
    let model = opening.model.or_else(|| set("PSYCHE_MODEL"));
    let format = set("PSYCHE_FORMAT");
    // A product can name a model that is not known here.
    if model.is_some() || format.is_some() || set("PSYCHE_PRODUCT").is_some() {
        let takes = |one: &&Provider| {
            model.as_deref().is_some_and(|model| offers(**one, model))
                || model.is_none() && format.as_deref().is_some_and(|f| speaks(**one, f))
        };
        // Nobody can tell where another name belongs, so limits do not count.
        return ready.iter().find(takes).or(ready.first()).copied();
    }
    ready
        .into_iter()
        .min_by_key(|provider| opens(*provider, &lookup))
}

/// When the first account can answer again in Unix milliseconds, as far as
/// earlier requests recorded. Zero is now. This asks no provider.
fn opens(provider: Provider, lookup: impl Fn(&str) -> Result<Option<String>, String>) -> u64 {
    let Ok(settings) = settings(provider, &lookup) else {
        return u64::MAX;
    };
    let model = chat_model(provider).0;
    let accounts = standings(&settings).into_iter().map(|standing| {
        if standing.needs_sign_in {
            return u64::MAX;
        }
        // An empty family covers every model.
        let limits = standing.limits.into_iter();
        let covering = limits.filter(|(family, _)| model.contains(family.as_str()));
        covering.map(|(_, until)| until).max().unwrap_or(0)
    });
    accounts.min().unwrap_or(u64::MAX)
}

/// The client's folder when nothing else is chosen.
pub(crate) fn usual(provider: Provider) -> Option<PathBuf> {
    let home = variable(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    Some(folder(&home.ok()??)?.join(usual_folder(provider)?))
}

/// Every such sign-in, the preferred one first.
fn ready_providers(
    lookup: impl Fn(&str) -> Result<Option<String>, String> + Sync,
    in_keychain: &dyn Fn() -> bool,
) -> Vec<Provider> {
    let ready = |provider, signed_in: fn(&Path) -> bool| {
        let settings = settings(provider, &lookup).ok()?;
        let home = lookup("HOME").ok().flatten();
        let usual = home.and_then(|home| Some(folder(&home)?.join(usual_folder(provider)?)));
        let mut sign_ins = settings.sign_ins.iter();
        sign_ins
            .any(|one| {
                let folder = one.directory.as_deref().or(usual.as_deref());
                !one.absent() && (one.managed || folder.is_some_and(signed_in))
            })
            .then_some(provider)
    };
    // This client can keep its sign-in in a keychain, so a folder is not enough.
    let antigravity = || {
        let settings = settings(Provider::Antigravity, &lookup).ok()?;
        (present_with(&settings, &lookup, in_keychain) && installed(&settings))
            .then_some(Provider::Antigravity)
    };
    // The owner's order. Between the others, direct requests need no program.
    let all = [
        antigravity(),
        ready(Provider::ChatGpt, codex_usable),
        ready(Provider::Claude, claude_signed_in),
    ];
    all.into_iter().flatten().collect()
}

/// Every provider that is signed in on this computer, as far as files tell.
/// This opens no connection and starts no client. Codex comes after ChatGPT,
/// because both use one sign-in.
pub(crate) fn discovered(lookup: Lookup) -> Vec<Subscription> {
    discovered_with(lookup, &|| antigravity_in_keychain(lookup))
}

fn discovered_with(lookup: Lookup, in_keychain: &dyn Fn() -> bool) -> Vec<Subscription> {
    const ORDER: [Provider; 6] = [
        Provider::Claude,
        Provider::ChatGpt,
        Provider::Codex,
        Provider::Antigravity,
        Provider::Grok,
        Provider::GrokDirect,
    ];
    let here = |provider| {
        let settings = settings(provider, lookup).ok()?;
        // A Codex sign-in alone does not mean that its client is here.
        let found = present_with(&settings, lookup, in_keychain);
        (found && (provider != Provider::Codex || installed(&settings))).then_some(settings)
    };
    ORDER.into_iter().filter_map(here).collect()
}

/// Whether any account of this provider is signed in, as far as files and the
/// names in the macOS login keychain tell.
fn present(settings: &Subscription, lookup: Lookup) -> bool {
    present_with(settings, lookup, &|| antigravity_in_keychain(lookup))
}

fn present_with(settings: &Subscription, lookup: Lookup, in_keychain: &dyn Fn() -> bool) -> bool {
    let mut sign_ins = settings.sign_ins.iter();
    match settings.provider {
        // A person who names an account knows that it is signed in.
        Provider::Antigravity => {
            named(settings.provider, lookup).unwrap_or(false)
                || sign_ins.any(|one| antigravity_signed_in(one, lookup))
                // It outlives a client that was removed.
                || settings.sign_ins.iter().any(|one| one.directory.is_none())
                    && installed(settings)
                    && in_keychain()
        }
        Provider::GrokDirect if settings.oauth.is_none() => false,
        _ => sign_ins.any(|one| signed_in(settings, one, lookup) == Some(true)),
    }
}

/// Whether a setting or an earlier login names accounts of this provider.
fn named(provider: Provider, lookup: Lookup) -> Result<bool, String> {
    Ok(match lookup(SETTING)? {
        Some(raw) => listed(provider, &raw, Some)?.is_some(),
        None => registry::listing(provider, lookup)?.is_some(),
    })
}

/// Whether the official client is there, if this provider needs one.
pub(crate) fn installed(settings: &Subscription) -> bool {
    crate::calls::Endpoint::Subscription(settings.clone())
        .open("")
        .is_ok()
}

/// The client leaves a token file unless a system keyring holds the sign-in.
/// Only the file's name is read.
fn antigravity_signed_in(sign_in: &SignIn, lookup: Lookup) -> bool {
    let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let usual = || Some(folder(&lookup(name).ok()??)?.join(".gemini"));
    let Some(root) = sign_in.directory.clone().or_else(usual) else {
        return false;
    };
    std::fs::read_dir(root.join("antigravity-cli"))
        .into_iter()
        .flatten()
        .flatten()
        .any(|file| antigravity_token(&file.file_name()))
}

fn antigravity_token(name: &std::ffi::OsStr) -> bool {
    name.to_string_lossy()
        .starts_with("antigravity-oauth-token")
}

/// Whether the client left its sign-in for the usual folder in the macOS login
/// keychain. Only the names of the item are compared, which needs no prompt.
/// Version 1.6 added the second account name. The login keychain belongs to one
/// home folder, so a program that was given another home has none of it.
fn antigravity_in_keychain(lookup: Lookup) -> bool {
    let home = lookup("HOME").ok().flatten().as_deref().and_then(folder);
    if !home.is_some_and(|home| home.join("Library/Keychains").is_dir()) {
        return false;
    }
    ["antigravity", "antigravity-unified"]
        .iter()
        .any(|account| psys_model::keychain::listed("gemini", account))
}

/// What stands in the way of a request to this provider, as far as earlier
/// requests told.
pub(crate) fn standing(settings: &Subscription) -> (RouteState, Option<u64>) {
    if !installed(settings) {
        return (RouteState::NoClient, None);
    }
    let standings = standings(settings);
    // One free account is enough.
    let mut resets = None;
    let mut out = 0;
    for account in &standings {
        let limits = account.limits.iter();
        // An empty family covers every model.
        let whole = limits.filter(|(family, _)| family.is_empty());
        let until = whole.map(|(_, at)| *at).max();
        if !account.needs_sign_in && until.is_none() {
            return (RouteState::Ready, None);
        }
        if account.needs_sign_in {
            out += 1;
        } else {
            resets = resets.into_iter().chain(until).min();
        }
    }
    if out == standings.len() {
        (RouteState::SignInNeeded, None)
    } else {
        (RouteState::LimitReached, resets)
    }
}

/// A damaged file is reported to someone who chose ChatGPT, but chooses nothing.
fn codex_usable(folder: &Path) -> bool {
    holds(&folder.join("auth.json"), "tokens") && codex_signed_in(folder)
}

fn claude_signed_in(folder: &Path) -> bool {
    // On macOS the credential is in the keychain and only the account is here.
    holds(&folder.join(".credentials.json"), "claudeAiOauth")
        || holds(&folder.with_extension("json"), "oauthAccount")
        // Beside the usual folder, but inside a chosen one.
        || holds(&folder.join(".claude.json"), "oauthAccount")
}

/// Whether an account is signed in, as far as files on this computer tell.
/// This opens no connection and starts no client. `None` if they cannot tell.
pub(crate) fn signed_in(settings: &Subscription, sign_in: &SignIn, lookup: Lookup) -> Option<bool> {
    if let Some(held) = settings.holds(&sign_in.account) {
        return Some(held);
    }
    let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = lookup(name).ok().flatten().as_deref().and_then(folder);
    let usual = || Some(home?.join(usual_folder(settings.provider)?));
    let folder = sign_in.directory.clone().or_else(usual)?;
    Some(match settings.provider {
        Provider::Claude => claude_signed_in(&folder),
        Provider::ChatGpt | Provider::Codex => codex_usable(&folder),
        Provider::Grok => folder.join("auth.json").exists(),
        // The client can keep its sign-in in a system keyring.
        Provider::GrokDirect | Provider::Antigravity => return None,
    })
}

/// Whether the file is a JSON object with something under this name.
fn holds(file: &Path, name: &str) -> bool {
    std::fs::read(file)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .is_some_and(|value| value.get(name).is_some_and(Value::is_object))
}

/// Settings that a person who signed in need not type. Any gateway setting of
/// their own turns the search off, and nothing here replaces one. Empty if this
/// process already has them.
#[must_use]
pub fn defaults(opening: impl Fn() -> Opening) -> Vec<(&'static str, String)> {
    defaults_over(variable, opening, crate::cloud::services)
}

fn defaults_over(
    lookup: impl Fn(&str) -> Result<Option<String>, String> + Sync,
    opening: impl Fn() -> Opening,
    services: impl Fn() -> &'static [crate::cloud::Service],
) -> Vec<(&'static str, String)> {
    let found = lookup(FOUND).ok().flatten().unwrap_or_default();
    let own = |name: &str| match found.split(',').any(|known| known == name) {
        true => Ok(None),
        false => lookup(name),
    };
    let mut values = defaults_from(own, opening);
    let chosen = |name: &str| !matches!(own(name), Ok(None));
    // A key for an optional service is enough when nobody is signed in. One
    // that the person selected by name needs only its model.
    let wanted = own(GATEWAY);
    let takes = |service: &&crate::cloud::Service| match &wanted {
        Ok(None) => true,
        Ok(Some(name)) => name == service.name(),
        Err(_) => false,
    };
    if values.is_empty()
        && !["ICARUS_BASE_URL", "ICARUS_API_KEY", "PSYCHE_CALL_KINDS"]
            .iter()
            .any(|name| chosen(name))
        && let Some(service) = services().iter().find(takes)
    {
        values = vec![
            (GATEWAY, service.name()),
            ("PSYCHE_FORMAT", "openai-responses"),
        ];
        if !chosen("PSYCHE_PRODUCT") {
            values.push(("PSYCHE_MODEL", service.chat_model()));
        }
        values.retain(|(name, _)| !chosen(name));
    }
    if values
        .iter()
        .all(|(name, value)| lookup(name).ok().flatten().as_deref() == Some(*value))
    {
        return Vec::new();
    }
    let names: Vec<_> = values.iter().map(|(name, _)| *name).collect();
    let mark = (FOUND, names.join(","));
    let values = values.into_iter().map(|(name, value)| (name, value.into()));
    values.chain([mark]).collect()
}

fn defaults_from(
    lookup: impl Fn(&str) -> Result<Option<String>, String> + Sync,
    opening: impl Fn() -> Opening,
) -> Vec<(&'static str, &'static str)> {
    // A value that cannot be read is still a choice.
    let set = |name: &str| !matches!(lookup(name), Ok(None));
    if ["ICARUS_BASE_URL", "ICARUS_API_KEY", "PSYCHE_CALL_KINDS"]
        .iter()
        .any(|name| set(name))
    {
        return Vec::new();
    }
    let provider = if set(GATEWAY) {
        selected(|name| lookup(name).ok().flatten()).ok().flatten()
    } else {
        found(&lookup, opening)
    };
    let Some(provider) = provider else {
        return Vec::new();
    };
    let gateway = match provider {
        Provider::Claude => "claude-subscription",
        Provider::ChatGpt => "chatgpt-subscription",
        Provider::Codex => "codex-subscription",
        Provider::Grok => "grok-subscription",
        Provider::GrokDirect => "grok-direct-subscription",
        Provider::Antigravity => "antigravity-subscription",
    };
    let (model, format) = chat_model(provider);
    let mut values = vec![(GATEWAY, gateway), ("PSYCHE_FORMAT", format)];
    // A product can name its own model, which a setting would replace.
    if !set("PSYCHE_PRODUCT") {
        values.push(("PSYCHE_MODEL", model));
    }
    values.retain(|(name, _)| !set(name));
    values
}

/// The client's folder inside the home folder when nothing else is chosen.
/// `None` when Psyche signs in by itself and keeps its own folder.
const fn usual_folder(provider: Provider) -> Option<&'static str> {
    match provider {
        Provider::Claude => Some(".claude"),
        Provider::ChatGpt | Provider::Codex => Some(".codex"),
        Provider::Grok => Some(".grok"),
        Provider::GrokDirect => None,
        Provider::Antigravity => Some(".gemini"),
    }
}

/// One spelling for each existing folder, whatever links lead to it.
fn same(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.into())
}

fn folder(value: &str) -> Option<PathBuf> {
    Some(PathBuf::from(value)).filter(|path| path.is_absolute())
}

/// The accounts a person listed, and the order they chose for them.
#[derive(Default)]
struct Listed {
    sign_ins: Vec<SignIn>,
    pin: Option<String>,
    order: Vec<String>,
}

fn listed(
    provider: Provider,
    raw: &str,
    named: impl Fn(PathBuf) -> Option<PathBuf>,
) -> Result<Option<Listed>, String> {
    let refuse = |why: &str| Err(format!("{SETTING}: {}{why}", provider.name()));
    let Ok(Value::Object(mut table)) = serde_json::from_str(raw) else {
        return Err(format!("{SETTING} must be a JSON object"));
    };
    if table.keys().any(|name| Provider::parse(name).is_none()) {
        let names = Provider::ALL.map(Provider::name).join(", ");
        return Err(format!("{SETTING} has an unknown provider. Use {names}"));
    }
    let Some(value) = table.remove(provider.name()) else {
        return Ok(None);
    };
    let (entries, pin, order) = match value {
        Value::Array(entries) => (entries, None, None),
        Value::Object(mut fields) => {
            let (pin, order) = (fields.remove("pin"), fields.remove("order"));
            let Some(Value::Array(entries)) = fields.remove("accounts") else {
                return refuse(" needs accounts, a list of sign-ins");
            };
            if !fields.is_empty() {
                return refuse(" has an unknown setting. Use accounts, pin and order");
            }
            (entries, pin, order)
        }
        _ => return refuse(" must be a list of sign-ins"),
    };
    let mut found: Vec<SignIn> = Vec::new();
    for entry in entries {
        let Value::Object(mut fields) = entry else {
            return refuse(" must be a list of sign-ins");
        };
        let account = match fields.remove("account") {
            Some(Value::String(name))
                if !name.trim().is_empty() && !name.contains(char::is_control) =>
            {
                name
            }
            _ => return refuse(": every sign-in needs an account label"),
        };
        let directory = match fields.remove("config_dir") {
            None => None,
            Some(value) => match value.as_str().and_then(folder) {
                Some(path) => named(path),
                None => return refuse(": config_dir must be an absolute path"),
            },
        };
        if !fields.is_empty() {
            return refuse(" has an unknown setting. Use account and config_dir");
        }
        // The same sign-in twice would look like a second allowance.
        // Without a folder, ChatGPT accounts each get their own from Psyche.
        let managed = provider == Provider::ChatGpt && directory.is_none();
        let repeats = |known: &SignIn| {
            !managed && known.directory.as_deref().map(same) == directory.as_deref().map(same)
        };
        if found
            .iter()
            .any(|known| known.account == account || repeats(known))
        {
            return refuse(" repeats an account or config_dir");
        }
        found.push(SignIn {
            account,
            directory,
            managed,
        });
    }
    if found.is_empty() {
        return refuse(" needs at least one sign-in");
    }
    let known = |value: &Value| {
        let name = value.as_str()?;
        let listed = found.iter().any(|s| s.account == name);
        listed.then(|| name.to_owned())
    };
    let chosen = |value: Option<Value>| match value {
        None => Some(Vec::new()),
        Some(Value::Array(names)) => names.iter().map(known).collect(),
        Some(name) => known(&name).map(|name| vec![name]),
    };
    // One name in place of a list is unambiguous, except for more than one pin.
    let (Some(mut pin), Some(order)) = (chosen(pin), chosen(order)) else {
        return refuse(": pin and order must name listed accounts");
    };
    if pin.len() > 1 {
        return refuse(": pin takes one account");
    }
    Ok(Some(Listed {
        pin: pin.pop(),
        order,
        sign_ins: found,
    }))
}

/// Where Psyche keeps a sign-in of its own. The label can hold any text, so
/// only its digest becomes a folder name.
fn own_directory(state: &Path, account: &str) -> PathBuf {
    let digest = base16ct::lower::encode_string(&Sha256::digest(account));
    state.join("chatgpt").join(&digest[..16])
}

/// The one account that takes part when the person listed none.
fn only(provider: Provider, directory: Option<PathBuf>, usual: Option<PathBuf>) -> SignIn {
    let directory = match provider {
        Provider::Claude
        | Provider::Codex
        | Provider::Grok
        | Provider::GrokDirect
        | Provider::Antigravity => directory,
        // Follow Codex where it is signed in. Otherwise Psyche signs in.
        Provider::ChatGpt => directory.or(usual).filter(|folder| codex_signed_in(folder)),
    };
    SignIn {
        account: provider.name().into(),
        managed: provider == Provider::ChatGpt && directory.is_none(),
        directory,
    }
}

/// Every sign-in the person listed for this provider. Without a list, only the
/// client's current one takes part, or for ChatGPT one that Psyche holds.
pub(crate) fn settings(
    provider: Provider,
    lookup: impl Fn(&str) -> Result<Option<String>, String>,
) -> Result<Subscription, String> {
    let (client, own_folder) = variables(provider);
    let path = |name: Option<&str>| {
        let Some(name) = name else { return Ok(None) };
        match lookup(name)?.filter(|value| !value.is_empty()) {
            None => Ok(None),
            Some(value) => folder(&value)
                .map(Some)
                .ok_or_else(|| format!("{name} must be an absolute path")),
        }
    };
    let home = config::home_from(|name| lookup(name).ok().flatten().map(OsString::from))?;
    // A relative home would move with the client's own working folder.
    let state = std::path::absolute(home.join("subscriptions")).ok();
    let own = state.as_ref().map(|state| state.join(provider.name()));
    let home = |name: &str| lookup(name).ok().flatten().as_deref().and_then(folder);
    let usual = match usual_folder(provider) {
        Some(name) => {
            home(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(|home| home.join(name))
        }
        None => own.clone(),
    };
    // Naming the client's usual folder means the same sign-in as naming none.
    // For ChatGPT, naming none means a sign-in that Psyche holds.
    let named = |path: PathBuf| {
        let implied =
            provider != Provider::ChatGpt && Some(same(&path)) == usual.as_deref().map(same);
        (!implied).then_some(path)
    };
    let listed = match lookup(SETTING)? {
        Some(raw) => listed(provider, &raw, named)?,
        // The accounts that Psyche remembers, in the same form.
        None => match registry::listing(provider, &lookup)? {
            Some(raw) => listed(provider, &raw, named)?,
            None => None,
        },
    };
    let Listed {
        mut sign_ins,
        pin,
        order,
    } = match listed {
        Some(listed) => listed,
        None => Listed {
            sign_ins: vec![only(provider, path(own_folder)?.and_then(named), usual)],
            ..Listed::default()
        },
    };
    let oauth = match lookup(GROK_OAUTH)? {
        Some(raw) if provider == Provider::GrokDirect => Some(Box::new(registration(&raw)?)),
        _ => None,
    };
    if provider == Provider::GrokDirect {
        // There is no other program whose folder could be the default.
        for sign_in in &mut sign_ins {
            sign_in.directory = sign_in.directory.take().or_else(|| own.clone());
        }
    }
    for sign_in in sign_ins.iter_mut().filter(|sign_in| sign_in.managed) {
        let state = state.as_deref().ok_or("PSYCHE_HOME cannot be used")?;
        sign_in.directory = Some(own_directory(state, &sign_in.account));
    }
    let cutoff = cutoff(&lookup)?;
    Ok(Subscription {
        cutoff,
        provider,
        sign_ins,
        pin,
        order,
        program: path(client)?,
        state,
        oauth,
    })
}

fn cutoff(
    lookup: impl Fn(&str) -> Result<Option<String>, String>,
) -> Result<Option<Cutoff>, String> {
    let Some(raw) = lookup(CUTOFF)?.filter(|raw| !raw.trim().is_empty()) else {
        return Ok(None);
    };
    let percent = raw.trim().parse().ok().and_then(Cutoff::percent);
    percent
        .map(Some)
        .ok_or_else(|| format!("{CUTOFF} must be a number from 1 to 100"))
}

/// Refuse a wrong setting before the search for a sign-in passes over it.
///
/// # Errors
/// Names the setting.
pub fn check() -> Result<(), String> {
    cutoff(variable).map(drop)
}

pub(crate) fn variable(name: &str) -> Result<Option<String>, String> {
    match env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => Err(format!("{name} must be UTF-8")),
    }
}

pub(crate) fn missing(provider: Provider) -> String {
    match (variables(provider).0, provider) {
        (Some(variable), _) => format!(
            "the official {} client was not found. Install it or set {variable}",
            provider.name()
        ),
        (None, Provider::GrokDirect) => format!(
            "grok-direct needs {GROK_OAUTH} with the client_id that xAI issued to this product. grok-subscription needs none"
        ),
        (None, _) => format!("{SETTING}: {} cannot be used", provider.name()),
    }
}

/// Read `PSYCHE_GROK_OAUTH`. The client ID is public, but it is not repeated.
fn registration(raw: &str) -> Result<OAuthClient, String> {
    let refuse = |why: &str| format!("{GROK_OAUTH}{why}");
    let Ok(Value::Object(mut fields)) = serde_json::from_str(raw) else {
        return Err(refuse(" must be a JSON object"));
    };
    let mut text = |name: &str| match fields.remove(name) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(refuse(&format!(": {name} must be text"))),
    };
    let id = text("client_id")?.unwrap_or_default();
    let (issuer, api) = (text("issuer")?, text("api")?);
    let scopes = text("scopes")?;
    // Older settings name the accounts here that cannot be charged. Nothing
    // depends on it any more.
    fields.remove("paid_usage_off");
    let port = fields.remove("callback_port");
    if !fields.is_empty() {
        return Err(refuse(
            " has an unknown setting. Use client_id, scopes, callback_port, issuer and api",
        ));
    }
    let mut client = match (issuer, api) {
        (None, None) => OAuthClient::new(&id),
        (Some(issuer), Some(api)) => OAuthClient::with_servers(&id, &issuer, &api),
        _ => return Err(refuse(" needs both issuer and api, or neither")),
    }
    .map_err(|error| match error {
        ModelError::Fatal(why) => refuse(&format!(": {why}")),
        _ => refuse(" is invalid"),
    })?;
    if let Some(scopes) = scopes {
        client = client.scopes(&scopes);
    }
    if let Some(port) = port {
        let port = port.as_u64().and_then(|port| u16::try_from(port).ok());
        client = client.callback_port(port.ok_or_else(|| refuse(": invalid callback_port"))?);
    }
    Ok(client)
}

const LOGIN: &str = "use psyche login claude|codex|grok|antigravity [ACCOUNT] or psyche login chatgpt|grok-direct [ACCOUNT] [--device]. For an API key, use psyche key set NAME";

/// `psyche login claude [ACCOUNT]` runs the official client's own sign-in on
/// this terminal. The client prints a link and accepts a pasted code, so it
/// also works over a remote shell. `psyche login chatgpt [ACCOUNT]` shows a
/// link for a browser on this computer, or with `--device` a code to enter in
/// a browser anywhere. A new account label is remembered once it signed in.
///
/// `psyche login antigravity` runs `agy acp --login`, Google's own sign-in for
/// this official client. The person is responsible for checking that Google's
/// terms allow their use of the account here.
///
/// # Errors
/// Names a wrong argument or setting, or a client that is not installed.
pub fn login(args: &[String]) -> Result<Exit, Failure> {
    let usage = || Failure::new(Exit::Usage, LOGIN);
    let (args, device) = match args {
        [rest @ .., last] if last == "--device" => (rest, true),
        all => (all, false),
    };
    let (provider, account) = match args {
        [_, provider] => (provider, None),
        [_, provider, account] if !account.starts_with('-') => (provider, Some(account.as_str())),
        _ => return Err(usage()),
    };
    let provider = Provider::parse(provider).ok_or_else(usage)?;
    // An official client chooses its own way to sign in.
    if device && !matches!(provider, Provider::ChatGpt | Provider::GrokDirect) {
        return Err(usage());
    }
    let (settings, account) = prepare(provider, account, &variable)?;
    let named = Some(account.as_str());
    let ended = match provider {
        Provider::GrokDirect => direct_login(&settings, named, device)?,
        Provider::ChatGpt => chatgpt(&settings, named, device)?,
        _ => {
            let status = settings
                .login(named)
                .map_err(|_| Failure::new(Exit::Config, missing(provider)))?
                .status()?;
            if status.success() {
                Exit::Success
            } else {
                Exit::Failed
            }
        }
    };
    if ended == Exit::Success && finished(&settings, &account, &variable)? {
        println!("Remembered the account {account}. New conversations can use it.");
    }
    Ok(ended)
}

/// The settings to sign in to one account with, which can be a new one.
pub(crate) fn prepare(
    provider: Provider,
    account: Option<&str>,
    lookup: Lookup,
) -> Result<(Subscription, String), Failure> {
    // A setting that cannot be read is not a wrong argument.
    settings(provider, lookup).map_err(|why| Failure::new(Exit::Config, why))?;
    registry::prepare(provider, account, lookup).map_err(|why| Failure::new(Exit::Usage, why))
}

/// Note that an account signed in. Returns whether Psyche had not known it.
pub(crate) fn finished(
    settings: &Subscription,
    account: &str,
    lookup: Lookup,
) -> Result<bool, Failure> {
    settings.renewed(Some(account));
    registry::remember(settings, account, lookup).map_err(|why| Failure::new(Exit::Failed, why))
}

/// Sign in with the product's own registration. `device` needs no browser here.
fn direct_login(
    settings: &Subscription,
    account: Option<&str>,
    device: bool,
) -> Result<Exit, Failure> {
    if settings.oauth.is_none() {
        return Err(Failure::new(Exit::Config, missing(settings.provider)));
    }
    let failed = |error| {
        let why = match error {
            ModelError::Fatal(why) => why,
            _ => "xAI sign-in did not answer. Try again later".into(),
        };
        Failure::new(Exit::Failed, why)
    };
    let session = settings.grok_session(account).map_err(failed)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let cancel = Cancel::default();
    let result = if device {
        let show = |prompt: &psys_model::DevicePrompt| {
            println!("Open {} and enter {}", prompt.url, prompt.code);
        };
        runtime.block_on(session.login_device(show, &cancel))
    } else {
        let open = |url: &str| {
            println!("Open this address to sign in:\n{url}");
            let opener = if cfg!(target_os = "macos") {
                "open"
            } else {
                "xdg-open"
            };
            // Without a browser the printed address is enough.
            let _ = std::process::Command::new(opener)
                .arg(url)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        };
        runtime.block_on(session.login_browser(open, &cancel))
    };
    result.map_err(failed)?;
    println!("Signed in.");
    Ok(Exit::Success)
}

fn chatgpt(settings: &Subscription, account: Option<&str>, device: bool) -> Result<Exit, Failure> {
    let failed = |error: AuthError| {
        let exit = match error {
            AuthError::NotManaged => Exit::Config,
            _ => Exit::Failed,
        };
        Failure::new(exit, error.to_string())
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let login = settings.chatgpt_login(account).map_err(failed)?;
    let mut out = std::io::stdout();
    runtime.block_on(async {
        if device {
            let login = login.device().await.map_err(failed)?;
            writeln!(
                out,
                "Open {} and enter {}\nContinue only if you started this sign-in yourself. The code expires in 15 minutes.",
                login.verification_url, login.user_code
            )?;
            login.finish().await.map_err(failed)?;
        } else {
            let login = login.browser().await.map_err(failed)?;
            writeln!(out, "Open this link in a browser on this computer:\n{}", login.url)?;
            login.finish().await.map_err(failed)?;
        }
        writeln!(out, "Signed in.")?;
        Ok::<_, Failure>(())
    })?;
    Ok(Exit::Success)
}

fn describe(standing: &Account) -> String {
    let mut parts = Vec::new();
    if standing.state == State::SignInNeeded {
        parts.push("sign in again".to_owned());
    }
    for limit in &standing.limits {
        let time = psys_session_journal::local_time(At(limit.resets_at)).unwrap_or_default();
        let family = limit.family.as_ref();
        let scope = family.map_or_else(String::new, |family| format!(" for {family}"));
        parts.push(format!("limit reached{scope}, resets {time}"));
    }
    if parts.is_empty() {
        parts.push("ready".to_owned());
    }
    if let Some(used) = standing.used {
        parts.push(format!("{:.0}% used at last check", used * 100.0));
    }
    parts.join("; ")
}

const ACCOUNTS: &str = "use psyche accounts, psyche accounts pin PROVIDER ACCOUNT, psyche accounts unpin PROVIDER, or psyche accounts order PROVIDER [ACCOUNT...]";
/// A session opens its accounts once.
const LATER: &str = "Conversations that are already open keep their accounts.";

/// `psyche accounts` shows what earlier requests learned. It asks no provider.
/// `pin`, `unpin` and `order` choose which account comes first.
///
/// # Errors
/// Names an invalid argument or setting.
pub fn accounts(args: &[String], out: &mut impl Write) -> Result<Exit, Failure> {
    let usage = || Failure::new(Exit::Usage, ACCOUNTS);
    let named = |name: &String| Provider::parse(name).ok_or_else(usage);
    let chosen = match args {
        [_] => {
            let set = |name: &str| variable(name).ok().flatten();
            // Without a choice, a new conversation starts on the first one found.
            let other = set("ICARUS_BASE_URL").is_some() || set(GATEWAY).is_some();
            let first = || found(variable, Opening::default).filter(|_| !other);
            list(selected(set).ok().flatten().or_else(first), out)?;
            return Ok(Exit::Success);
        }
        // The screen names the provider of its conversation.
        [_, flag, name] if flag == "--active" => {
            list(Provider::parse(name), out)?;
            return Ok(Exit::Success);
        }
        [_, action, provider, account] if action == "pin" => {
            pin(named(provider)?, Some(account), &variable)
        }
        [_, action, provider] if action == "unpin" => pin(named(provider)?, None, &variable),
        [_, action, provider, accounts @ ..] if action == "order" => {
            order(named(provider)?, accounts, &variable)
        }
        _ => return Err(usage()),
    };
    writeln!(out, "{}", chosen.map_err(|why| Failure(Exit::Config, why))?)?;
    Ok(Exit::Success)
}

fn list(active: Option<Provider>, out: &mut impl Write) -> Result<(), Failure> {
    for row in rows(false, active, &variable)? {
        writeln!(out, "{}  {}  {}", row.provider, row.account, row.state)?;
    }
    Ok(())
}

/// Start new conversations on one account, or on none in particular.
pub(crate) fn pin(
    provider: Provider,
    account: Option<&str>,
    lookup: Lookup,
) -> Result<String, String> {
    registry::pin(provider, account, lookup)?;
    let name = provider.name();
    Ok(match account {
        Some(account) => format!("Pinned {name} to {account}. {LATER}"),
        None => format!("No account of {name} is pinned. {LATER}"),
    })
}

/// Choose which accounts to use first.
pub(crate) fn order(
    provider: Provider,
    accounts: &[String],
    lookup: Lookup,
) -> Result<String, String> {
    registry::order(provider, accounts, lookup)?;
    let name = provider.name();
    Ok(if accounts.is_empty() {
        format!("The {name} account with the most room comes first. {LATER}")
    } else {
        format!("The order for {name} is {}. {LATER}", accounts.join(", "))
    })
}

/// Whether a change that was cut off took effect, as far as files tell.
pub(crate) fn effect(request: &Request, lookup: Lookup) -> Effect {
    let look = |name: &str| settings(Provider::parse(name)?, lookup).ok();
    let holds = |known: Option<bool>| match known {
        Some(true) => Effect::Happened,
        Some(false) => Effect::DidNotHappen,
        None => Effect::Unknown,
    };
    match request {
        Request::Status => Effect::DidNotHappen,
        Request::Login { provider, account } | Request::Logout { provider, account } => {
            let Some(settings) = look(provider) else {
                return Effect::Unknown;
            };
            let sign_in = match account {
                Some(account) => settings.sign_ins.iter().find(|s| s.account == *account),
                None => settings.sign_ins.first(),
            };
            let there = sign_in.map_or(Some(false), |s| signed_in(&settings, s, lookup));
            match (request, there) {
                (Request::Logout { .. }, there) => holds(there.map(|there| !there)),
                // It may have been signed in before.
                (_, Some(true)) => Effect::Unknown,
                (_, there) => holds(there),
            }
        }
        Request::Pin { provider, account } => {
            holds(look(provider).map(|s| s.pin.as_ref() == Some(account)))
        }
        Request::Unpin { provider } => holds(look(provider).map(|s| s.pin.is_none())),
        Request::Order { provider, accounts } => {
            holds(look(provider).map(|s| s.order == *accounts))
        }
    }
}

/// One sign-in or stored key, for a person or a model to read.
pub(crate) struct Row {
    pub provider: String,
    pub account: String,
    pub state: String,
}

/// Every sign-in and every stored key that a setting names. Without `every`,
/// leave out a client that nobody set up or used, unless that is all. `active`
/// answers the conversation, or the next one.
pub(crate) fn rows(
    every: bool,
    active: Option<Provider>,
    lookup: Lookup,
) -> Result<Vec<Row>, Failure> {
    let wrong = |why: String| Failure(Exit::Config, why);
    let selected = selected(|name| lookup(name).ok().flatten())
        .map_err(|why| Failure::new(Exit::Config, why))?;
    let here = discovered(lookup);
    let mut shown = Vec::new();
    for provider in Provider::ALL {
        let here = here.iter().any(|one| one.provider == provider);
        let settings = settings(provider, lookup).map_err(wrong)?;
        let known: Vec<_> = settings
            .sign_ins
            .iter()
            .map(|sign_in| signed_in(&settings, sign_in, lookup))
            .collect();
        let installed = !here || installed(&settings);
        let place = |account: &str| {
            let pinned = settings.pin.as_deref() == Some(account);
            let place = settings.order.iter().position(|name| name == account);
            let place = place.map(|at| format!("; number {} in order", at + 1));
            let first = settings.pin.as_ref().or(settings.order.first());
            let first = first.or(settings.sign_ins.first().map(|one| &one.account));
            let mut words = String::new();
            if here && !installed {
                words.push_str("; the official client is not installed");
            }
            if active == Some(provider) && first.is_some_and(|first| first == account) {
                words.push_str("; active");
            }
            words.push_str(if pinned { "; pinned" } else { "" });
            words + &place.unwrap_or_default()
        };
        let empty = settings.sign_ins.iter().all(SignIn::absent);
        let mut adapter = RiyaAdapter::default();
        adapter
            .add_subscription(settings.clone())
            .map_err(|_| wrong(format!("{SETTING}: {} cannot be used", provider.name())))?;
        // The adapter keeps the order of the list.
        let standings = adapter.accounts();
        let named = named(provider, lookup).map_err(wrong)?;
        let used = |s: &Account| s.state != State::NotChecked;
        let used = !empty && standings.iter().any(used);
        let chosen = named || selected == Some(provider) || used || here;
        // Files and the macOS keychain show nothing. Another keyring could still
        // hold a sign-in, which this cannot tell.
        let unseen = provider == Provider::Antigravity && !here;
        let rows = standings.iter().zip(known).map(|(standing, known)| Row {
            provider: provider.name().into(),
            account: standing.id.account.clone(),
            state: if unseen && standing.state == State::NotChecked {
                "no sign-in found".to_owned() + &place(&standing.id.account)
            } else if known == Some(false) && standing.state == State::NotChecked {
                "not signed in".to_owned() + &place(&standing.id.account)
            } else if !installed && known == Some(true) {
                "signed in".to_owned() + &place(&standing.id.account)
            } else {
                describe(standing) + &place(&standing.id.account)
            },
        });
        shown.push((chosen, rows.collect::<Vec<_>>()));
    }
    let any = shown.iter().any(|(chosen, _)| *chosen);
    let shown = shown
        .into_iter()
        .filter(|(chosen, _)| every || *chosen || !any);
    let mut rows: Vec<_> = shown.flat_map(|(_, rows)| rows).collect();
    rows.extend(crate::key::rows());
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(table: Option<Value>, extra: &[(&str, &str)]) -> Result<Subscription, String> {
        read_for(Provider::Claude, table, extra)
    }

    fn read_for(
        provider: Provider,
        table: Option<Value>,
        extra: &[(&str, &str)],
    ) -> Result<Subscription, String> {
        settings(provider, |name| {
            Ok(match name {
                SETTING => table.as_ref().map(Value::to_string),
                "PSYCHE_HOME" => Some("/state".into()),
                _ => extra
                    .iter()
                    .find(|(known, _)| *known == name)
                    .map(|(_, value)| (*value).into()),
            })
        })
    }

    #[test]
    fn a_plain_start_uses_a_sign_in_and_never_replaces_a_choice() {
        let temp = tempfile::tempdir().unwrap();
        let read = |extra: &[(&str, &str)]| {
            let lookup = |name: &str| {
                let extra = extra.iter().find(|(known, _)| *known == name);
                Ok(match (name, extra) {
                    (_, Some((_, value))) => Some((*value).into()),
                    ("HOME", _) => temp.path().to_str().map(Into::into),
                    _ => None,
                })
            };
            defaults_from(lookup, Opening::default)
        };
        assert!(read(&[]).is_empty());
        let claude = temp.path().join(".claude");
        std::fs::create_dir(&claude).unwrap();
        assert!(read(&[]).is_empty());
        let account = temp.path().join(".claude.json");
        std::fs::write(&account, r#"{"oauthAccount":{}}"#).unwrap();
        let expected = [
            ("PSYCHE_GATEWAY", "claude-subscription"),
            ("PSYCHE_FORMAT", "anthropic-messages"),
            ("PSYCHE_MODEL", "opus"),
        ];
        assert_eq!(read(&[]), expected);
        std::fs::remove_file(&account).unwrap();
        let credentials = claude.join(".credentials.json");
        std::fs::write(&credentials, "{}").unwrap();
        assert!(read(&[]).is_empty());
        std::fs::write(&credentials, r#"{"claudeAiOauth":{}}"#).unwrap();
        assert_eq!(read(&[]), expected);

        // An API key in the Codex folder is not a subscription.
        let codex = temp.path().join(".codex");
        std::fs::create_dir(&codex).unwrap();
        for unusable in [r#"{"auth_mode":"apikey"}"#, "{"] {
            std::fs::write(codex.join("auth.json"), unusable).unwrap();
            assert_eq!(read(&[]), expected);
        }
        let auth = json!({"auth_mode":"chatgpt","tokens":{"access_token":"a","account_id":"b"}});
        std::fs::write(codex.join("auth.json"), auth.to_string()).unwrap();
        assert_eq!(read(&[])[0], ("PSYCHE_GATEWAY", "chatgpt-subscription"));

        for own in ["ICARUS_BASE_URL", "ICARUS_API_KEY", "PSYCHE_CALL_KINDS"] {
            assert!(read(&[(own, "x")]).is_empty(), "{own}");
        }
        assert!(read(&[("PSYCHE_GATEWAY", "RIYA")]).is_empty());
        let chosen = [("PSYCHE_GATEWAY", "claude-subscription")];
        assert_eq!(read(&chosen), [expected[1], expected[2]]);
        let chosen = [("PSYCHE_MODEL", "mine"), ("PSYCHE_FORMAT", "x")];
        assert_eq!(read(&chosen).len(), 1);
        let names = read(&[("PSYCHE_PRODUCT", "/p")]);
        assert!(names.iter().all(|(name, _)| *name != "PSYCHE_MODEL"));
    }

    /// A computer with a ChatGPT and a Claude sign-in.
    struct Both(tempfile::TempDir);

    impl Both {
        fn new() -> Self {
            let home = tempfile::tempdir().unwrap();
            for folder in [".claude", ".codex"] {
                std::fs::create_dir(home.path().join(folder)).unwrap();
            }
            let write = |file: &str, value: Value| {
                std::fs::write(home.path().join(file), value.to_string()).unwrap();
            };
            write(".claude.json", json!({"oauthAccount":{}}));
            let tokens = json!({"access_token":"a","account_id":"b"});
            write(
                ".codex/auth.json",
                json!({"auth_mode":"chatgpt","tokens":tokens}),
            );
            Self(home)
        }

        fn lookup(&self, name: &str) -> Result<Option<String>, String> {
            Ok((name == "HOME").then(|| self.0.path().to_str().unwrap().into()))
        }

        /// Record a limit the way an earlier request does.
        fn limit(&self, provider: Provider, family: &str, seconds: u64) {
            let settings = settings(provider, |name| self.lookup(name)).unwrap();
            // The state files exist once somebody asked how the accounts stand.
            let _ = settings.standings();
            let mut name = Sha256::new();
            name.update(provider.name());
            name.update([0]);
            if let Some(folder) = &settings.sign_ins[0].directory {
                name.update(folder.as_os_str().as_encoded_bytes());
            }
            let name = base16ct::lower::encode_string(&name.finalize());
            let folder = settings.state.unwrap();
            std::fs::create_dir_all(&folder).unwrap();
            let file = folder.join(format!("{name}.json"));
            let known = std::fs::read(&file).ok();
            let mut known =
                known.map_or(json!({}), |bytes| serde_json::from_slice(&bytes).unwrap());
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap();
            // Limits of an older form do not count.
            known["revision"] = json!(2);
            known["limits"] = json!({family: now.as_millis() as u64 + seconds * 1000});
            std::fs::write(file, known.to_string()).unwrap();
        }

        fn gateway(&self, recorded: Option<&'static str>) -> &'static str {
            defaults_from(
                |name| self.lookup(name),
                || Opening {
                    format: recorded,
                    model: None,
                },
            )[0]
            .1
        }
    }

    #[test]
    fn a_plain_start_passes_over_a_sign_in_that_is_known_to_be_at_its_limit() {
        let home = Both::new();
        assert_eq!(home.gateway(None), "chatgpt-subscription");
        // A limit on another model leaves the default one open.
        home.limit(Provider::ChatGpt, "another-model", 3600);
        assert_eq!(home.gateway(None), "chatgpt-subscription");
        home.limit(Provider::ChatGpt, "", 3600);
        let standings = settings(Provider::ChatGpt, |name| home.lookup(name))
            .unwrap()
            .standings();
        assert_eq!(standings[0].limits.len(), 1);
        let chosen = defaults_from(|name| home.lookup(name), Opening::default);
        assert_eq!(chosen[0], (GATEWAY, "claude-subscription"));
        assert_eq!(chosen[2], ("PSYCHE_MODEL", "opus"));

        // With every one at its limit, take the first to open again.
        home.limit(Provider::Claude, "", 7200);
        assert_eq!(home.gateway(None), "chatgpt-subscription");
        home.limit(Provider::Claude, "", 60);
        assert_eq!(home.gateway(None), "claude-subscription");

        // A limit that has passed no longer counts.
        home.limit(Provider::ChatGpt, "", 0);
        assert_eq!(home.gateway(None), "chatgpt-subscription");
    }

    /// The provider refused this account `ago` milliseconds ago.
    fn refuse(settings: &Subscription, provider: Provider, ago: u64) -> u64 {
        let now = psys_model::Clock::now(&crate::live::Wall).0;
        let at = now - ago;
        let folder = settings.sign_ins[0].directory.clone();
        let mut name = Sha256::new();
        name.update(provider.name());
        name.update([0]);
        if let Some(folder) = folder {
            name.update(folder.as_os_str().as_encoded_bytes());
        }
        let name = base16ct::lower::encode_string(&name.finalize());
        let state = settings.state.as_ref().unwrap();
        std::fs::create_dir_all(state).unwrap();
        let known = json!({"signed_out": true, "signed_out_at": at, "revision": 2});
        std::fs::write(state.join(format!("{name}.json")), known.to_string()).unwrap();
        assert!(settings.standings()[0].needs_sign_in);
        at
    }

    #[test]
    fn a_sign_in_with_the_official_client_ends_an_earlier_refusal() {
        for (provider, variable, file) in [
            (Provider::Claude, "CLAUDE_CONFIG_DIR", ".credentials.json"),
            (Provider::Codex, "CODEX_HOME", "auth.json"),
            (Provider::Grok, "GROK_HOME", "auth.json"),
        ] {
            let home = tempfile::tempdir().unwrap();
            let folder = home.path().join("client");
            std::fs::create_dir(&folder).unwrap();
            let here = folder.to_str().unwrap();
            let mut settings = read_for(provider, None, &[(variable, here)]).unwrap();
            settings.state = Some(home.path().join("state"));
            let refused = |settings| obstacle(settings, chat_model(provider).0);
            let sign_in = |at: u64| {
                let file = std::fs::File::create(folder.join(file)).unwrap();
                let at = std::time::UNIX_EPOCH + std::time::Duration::from_millis(at);
                file.set_modified(at).unwrap();
            };
            let at = refuse(&settings, provider, 60_000);
            assert_eq!(refused(&settings), Some(SIGNED_OUT), "{provider:?}");
            // The sign-in that was refused is still the same.
            sign_in(at - 1_000);
            assert_eq!(refused(&settings), Some(SIGNED_OUT), "{provider:?}");
            sign_in(at + 1_000);
            assert_eq!(refused(&settings), None, "{provider:?}");
            // A keychain shows nothing, so a later request finds out.
            let at = refuse(&settings, provider, REFUSED + 1_000);
            sign_in(at - 1_000);
            assert_eq!(refused(&settings), None, "{provider:?}");
        }
    }

    #[test]
    fn antigravity_comes_first_until_it_is_at_its_limit() {
        let home = Both::new();
        let folder = home.0.path().join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&folder).unwrap();
        let client = std::env::current_exe().unwrap();
        let lookup = |name: &str| match name {
            "PSYCHE_ANTIGRAVITY_BIN" => Ok(client.to_str().map(Into::into)),
            name => home.lookup(name),
        };
        let chosen = || defaults_from(lookup, Opening::default);
        // The program alone is no sign-in.
        assert_eq!(chosen()[0], (GATEWAY, "chatgpt-subscription"));
        std::fs::write(folder.join("antigravity-oauth-token"), "{}").unwrap();
        assert_eq!(
            chosen(),
            [
                (GATEWAY, "antigravity-subscription"),
                ("PSYCHE_FORMAT", "anthropic-messages"),
                ("PSYCHE_MODEL", "gemini-4-neon"),
            ]
        );
        assert_eq!(
            chat_effort(Some(Provider::Antigravity), "gemini-4-neon"),
            "high"
        );
        for (provider, model) in [
            (Some(Provider::Antigravity), "gemini-4-carbon"),
            (Some(Provider::Claude), "opus"),
            (None, "gemini-4-neon"),
        ] {
            assert_eq!(chat_effort(provider, model), "");
        }
        home.limit(Provider::Antigravity, "", 3600);
        assert_eq!(chosen()[0], (GATEWAY, "chatgpt-subscription"));
    }

    #[test]
    fn another_home_never_sees_the_login_keychain_of_this_one() {
        let home = tempfile::tempdir().unwrap();
        let at = |name: &str| Ok((name == "HOME").then(|| home.path().to_str().unwrap().into()));
        assert!(!antigravity_in_keychain(&at));
        assert!(!antigravity_in_keychain(&|_| Ok(None)));
    }

    #[test]
    fn a_key_for_a_service_is_enough_when_nobody_is_signed_in() {
        use crate::cloud::{
            Service,
            tests::{bricks, pass},
        };
        let empty = tempfile::tempdir().unwrap();
        let services: &'static [Service] = Box::leak(Box::new([pass(), bricks()]));
        let read = |home: &Path, set: &[(&str, &str)], services: &'static [Service]| {
            let lookup = |name: &str| {
                let found = set.iter().find(|(known, _)| *known == name);
                let home = (name == "HOME").then(|| home.to_str().unwrap().to_owned());
                Ok(found.map(|(_, value)| (*value).to_owned()).or(home))
            };
            defaults_over(lookup, Opening::default, || services)
        };
        let gateway = |values: &[(&str, String)]| {
            let found = values.iter().find(|(name, _)| *name == GATEWAY);
            found.map(|(_, value)| value.clone())
        };
        let found = read(empty.path(), &[], services);
        assert_eq!(gateway(&found).as_deref(), Some("omp-pass"));
        assert!(found.contains(&("PSYCHE_MODEL", "deepseek/deepseek-v4.1-flash".into())));
        let found = read(empty.path(), &[], &services[1..]);
        assert_eq!(gateway(&found).as_deref(), Some("coralbricks"));
        // A service chosen by name still needs its model, unless that is set.
        let both = Both::new();
        for (name, model) in [
            ("omp-pass", "deepseek/deepseek-v4.1-flash"),
            ("coralbricks", "deepseek-v4.1-flash"),
        ] {
            for home in [empty.path(), both.0.path()] {
                let found = read(home, &[(GATEWAY, name)], services);
                assert_eq!(gateway(&found), None);
                assert!(found.contains(&("PSYCHE_MODEL", model.into())), "{name}");
                let set = [(GATEWAY, name), ("PSYCHE_MODEL", "mine")];
                let found = read(home, &set, services);
                assert!(found.iter().all(|(name, _)| *name != "PSYCHE_MODEL"));
            }
        }
        for other in ["external", "RIYA", "hub"] {
            assert!(read(empty.path(), &[(GATEWAY, other)], services).is_empty());
        }
        // Neither a sign-in nor a choice gives way to a key.
        let signed_in = read(Both::new().0.path(), &[], services);
        assert_eq!(gateway(&signed_in).as_deref(), Some("chatgpt-subscription"));
        let own = [("ICARUS_BASE_URL", "https://own.invalid")];
        assert!(read(empty.path(), &own, services).is_empty());
        assert!(read(empty.path(), &[], &[]).is_empty());
    }

    #[test]
    fn a_chosen_model_or_format_stays_with_a_provider_that_takes_it() {
        let home = Both::new();
        for limited in [Provider::ChatGpt, Provider::Claude] {
            home.limit(limited, "", 3600);
            for (name, value, gateway) in [
                ("PSYCHE_MODEL", "gpt-6.2-sol", "chatgpt-subscription"),
                ("PSYCHE_MODEL", "claude-opus-5-6", "claude-subscription"),
                ("PSYCHE_MODEL", "sonnet", "claude-subscription"),
                ("PSYCHE_MODEL", "mine", "chatgpt-subscription"),
                ("PSYCHE_FORMAT", "openai-responses", "chatgpt-subscription"),
                ("PSYCHE_FORMAT", "anthropic-messages", "claude-subscription"),
                ("PSYCHE_PRODUCT", "/p", "chatgpt-subscription"),
            ] {
                let lookup = |asked: &str| match asked == name {
                    true => Ok(Some(value.to_owned())),
                    false => home.lookup(asked),
                };
                let chosen = defaults_from(lookup, Opening::default);
                assert_eq!(chosen[0], (GATEWAY, gateway), "{name}={value}");
                // The command line comes before the environment.
                let model = Some("haiku".to_owned());
                let opening = || Opening {
                    model: model.clone(),
                    format: None,
                };
                let chosen = defaults_from(lookup, opening);
                assert_eq!(chosen[0], (GATEWAY, "claude-subscription"));
            }
            home.limit(limited, "", 0);
        }
    }

    #[test]
    fn an_earlier_conversation_keeps_its_provider_whatever_a_new_one_would_take() {
        let home = Both::new();
        assert_eq!(
            home.gateway(Some("anthropic-messages")),
            "claude-subscription"
        );
        home.limit(Provider::ChatGpt, "", 3600);
        assert_eq!(home.gateway(None), "claude-subscription");
        assert_eq!(
            home.gateway(Some("openai-responses")),
            "chatgpt-subscription"
        );

        // A process that inherited found settings can choose again, once.
        let first = defaults_over(|name| home.lookup(name), Opening::default, || &[]);
        let given = |own: &[(&'static str, String)]| {
            pinned(|name| {
                let value = own.iter().find(|(known, _)| *known == name);
                value.map(|(_, value)| value.clone())
            })
        };
        assert!(!given(&first) && !given(&[]));
        assert!(given(&[(GATEWAY, "claude-subscription".to_owned())]));
        let inherit = |given: &[(&'static str, String)], recorded| {
            let lookup = |name: &str| match given.iter().find(|(known, _)| *known == name) {
                Some((_, value)) => Ok(Some(value.clone())),
                None => home.lookup(name),
            };
            let opening = || Opening {
                format: recorded,
                model: None,
            };
            defaults_over(lookup, opening, || &[])
        };
        assert_eq!(first[0].1, "claude-subscription");
        assert!(inherit(&first, None).is_empty());
        let second = inherit(&first, Some("openai-responses"));
        assert_eq!(second[0].1, "chatgpt-subscription");
        assert_eq!(second[2].1, "gpt-6.2-sol");
        assert!(inherit(&second, Some("openai-responses")).is_empty());
        // Nothing replaces the person's own choice.
        let own = [
            (GATEWAY, "claude-subscription".to_owned()),
            ("PSYCHE_MODEL", "mine".to_owned()),
        ];
        let filled = inherit(&own, Some("openai-responses"));
        assert_eq!(filled[0].0, "PSYCHE_FORMAT");
        assert_eq!(filled[1], (FOUND, "PSYCHE_FORMAT".to_owned()));
    }

    #[test]
    fn there_is_no_cutoff_unless_a_person_sets_one() {
        let set = |value: &str| read(None, &[(CUTOFF, value)]).map(|own| own.cutoff);
        let percent = |value| Ok(Some(Cutoff::percent(value).unwrap()));
        assert_eq!(read(None, &[]).unwrap().cutoff, None);
        assert_eq!(set(" "), Ok(None));
        for (value, expected) in [("90", 90.0), ("100", 100.0), ("1", 1.0), (" 97.5 ", 97.5)] {
            assert_eq!(set(value), percent(expected));
        }
        for wrong in ["0", "101", "abc", "-5", "NaN", "inf", "0.98", "98%"] {
            let error = set(wrong).unwrap_err();
            assert_eq!(error, format!("{CUTOFF} must be a number from 1 to 100"));
        }
    }

    #[test]
    fn sign_ins_come_from_the_list_or_the_client_itself() {
        let own = read(None, &[]).unwrap();
        assert_eq!(own.sign_ins.len(), 1);
        assert_eq!(own.sign_ins[0].directory, None);
        assert_eq!(own.state, Some("/state/subscriptions".into()));
        let moved = [
            ("CLAUDE_CONFIG_DIR", "/one"),
            ("PSYCHE_CLAUDE_CLI", "/bin/c"),
        ];
        let moved = read(Some(json!({})), &moved).unwrap();
        assert_eq!(moved.sign_ins[0].directory, Some("/one".into()));
        assert_eq!(moved.program, Some("/bin/c".into()));
        let list = json!({"claude":[{"account":"work","config_dir":"/two"},{"account":"home"}]});
        let listed = read(Some(list), &[("CLAUDE_CONFIG_DIR", "/one")]).unwrap();
        assert_eq!((&listed.pin, listed.order.len()), (&None, 0));
        let found = listed
            .sign_ins
            .iter()
            .map(|s| (&*s.account, s.directory.clone()));
        assert!(found.eq([("work", Some("/two".into())), ("home", None)]));
    }

    #[test]
    fn the_usual_folder_is_one_sign_in_however_it_is_named() {
        for (provider, name, variable) in [
            (Provider::Claude, ".claude", "CLAUDE_CONFIG_DIR"),
            (Provider::Codex, ".codex", "CODEX_HOME"),
            (Provider::Grok, ".grok", "GROK_HOME"),
        ] {
            let home = tempfile::tempdir().unwrap();
            let usual = home.path().join(name);
            let link = home.path().join("link");
            std::fs::create_dir(&usual).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(&usual, &link).unwrap();
            #[cfg(not(unix))]
            let link = usual.clone();
            let read = |list: Option<Value>, own: Option<&Path>| {
                settings(provider, |key| {
                    Ok(match key {
                        "HOME" | "USERPROFILE" => home.path().to_str().map(Into::into),
                        SETTING => list.as_ref().map(ToString::to_string),
                        _ if key == variable => own.and_then(Path::to_str).map(Into::into),
                        _ => None,
                    })
                })
            };
            let both = |path: &Path| {
                let accounts = json!([{"account":"a"},{"account":"b","config_dir":path}]);
                json!({provider.name(): accounts})
            };
            for path in [&usual, &link] {
                let refused = read(Some(both(path)), None).unwrap_err();
                assert!(refused.contains("repeats"));
                let own = read(None, Some(path)).unwrap();
                assert_eq!(own.sign_ins[0].directory, None);
            }
            let other = both(&home.path().join("other"));
            assert_eq!(read(Some(other), None).unwrap().sign_ins.len(), 2);
        }
        // Psyche's own Grok sign-in has a usual folder too.
        let own = read_for(Provider::GrokDirect, None, &[]).unwrap();
        let usual = own.sign_ins[0].directory.as_ref().unwrap();
        let twice = json!({"grok-direct":[{"account":"a"},{"account":"b","config_dir":usual}]});
        let refused = read_for(Provider::GrokDirect, Some(twice), &[]).unwrap_err();
        assert!(refused.contains("repeats"));
    }

    #[test]
    fn a_person_can_pin_and_order_accounts() {
        let table = |mut fields: Value| {
            fields["accounts"] = json!([{"account":"a","config_dir":"/a"},
                {"account":"b","config_dir":"/b"}]);
            read(Some(json!({"claude":fields})), &[])
        };
        let chosen = table(json!({"pin":"b","order":["b","a"]})).unwrap();
        assert_eq!(chosen.pin.as_deref(), Some("b"));
        assert_eq!(chosen.order, ["b", "a"]);
        assert_eq!(table(json!({})).unwrap().sign_ins.len(), 2);
        for wrong in [
            json!({"pin":"marker"}),
            json!({"pin":["a","b"]}),
            json!({"order":["a","marker"]}),
            json!({"order":1}),
            json!({"marker":1}),
        ] {
            let error = table(wrong).unwrap_err();
            assert!(error.contains(SETTING) && !error.contains("marker"));
        }
    }

    fn chatgpt(table: Option<Value>, codex_home: &Path) -> Result<Subscription, String> {
        settings(Provider::ChatGpt, |name| {
            Ok(match name {
                SETTING => table.as_ref().map(Value::to_string),
                "PSYCHE_HOME" => Some("/state".into()),
                "CODEX_HOME" => codex_home.to_str().map(Into::into),
                _ => None,
            })
        })
    }

    #[test]
    fn chatgpt_follows_codex_or_gets_a_folder_from_psyche() {
        let codex = tempfile::tempdir().unwrap();
        let own = chatgpt(None, codex.path()).unwrap();
        assert!(own.sign_ins[0].managed);
        let folder = own.sign_ins[0].directory.as_ref().unwrap();
        assert!(folder.starts_with("/state/subscriptions/chatgpt"));
        // An API key in the same file is no subscription.
        let auth = codex.path().join("auth.json");
        let key = json!({"auth_mode":"apikey","OPENAI_API_KEY":"unused"});
        std::fs::write(&auth, key.to_string()).unwrap();
        let own = chatgpt(None, codex.path()).unwrap();
        assert!(own.sign_ins[0].managed && own.chatgpt_login(None).is_ok());
        let tokens = json!({"access_token":"a","account_id":"b"});
        let signed_in = json!({"auth_mode":"chatgpt","tokens":tokens});
        std::fs::write(&auth, signed_in.to_string()).unwrap();
        let linked = chatgpt(None, codex.path()).unwrap();
        assert!(!linked.sign_ins[0].managed);
        assert_eq!(linked.sign_ins[0].directory.as_deref(), Some(codex.path()));
        assert!(linked.chatgpt_login(None).is_err());

        let list = json!({"chatgpt":[{"account":"work"},{"account":"../home"},
            {"account":"codex","config_dir":codex.path()}]});
        let listed = chatgpt(Some(list), codex.path()).unwrap().sign_ins;
        assert!(listed[0].managed && listed[1].managed && !listed[2].managed);
        assert_ne!(listed[0].directory, listed[1].directory);
        for own in &listed[..2] {
            let folder = own.directory.as_ref().unwrap();
            assert!(!folder.to_str().unwrap().contains(".."));
        }
    }

    #[test]
    fn the_usual_codex_folder_can_join_accounts_that_psyche_holds() {
        let home = tempfile::tempdir().unwrap();
        let codex = home.path().join(".codex");
        std::fs::create_dir(&codex).unwrap();
        let read = |accounts: Value| {
            settings(Provider::ChatGpt, |name| {
                Ok(match name {
                    SETTING => Some(json!({"chatgpt":accounts}).to_string()),
                    "PSYCHE_HOME" => Some("/state".into()),
                    "HOME" | "USERPROFILE" => home.path().to_str().map(Into::into),
                    _ => None,
                })
            })
        };
        let linked = json!({"account":"linked","config_dir":codex});
        let found = read(json!([{"account":"own"}, linked])).unwrap().sign_ins;
        assert!(found[0].managed && !found[1].managed);
        assert_eq!(found[1].directory.as_deref(), Some(&*codex));
        let again = json!({"account":"again","config_dir":codex.join(".")});
        assert!(read(json!([linked, again])).is_err());
    }

    #[test]
    fn only_chatgpt_signs_in_with_a_device_code() {
        for args in [
            vec!["login"],
            vec!["login", "claude", "--device"],
            vec!["login", "chatgpt", "--other"],
            vec!["login", "chatgpt", "one", "two"],
            vec!["login", "other"],
        ] {
            let args: Vec<_> = args.into_iter().map(String::from).collect();
            assert!(login(&args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn invalid_lists_are_refused_without_repeating_them() {
        for table in [
            json!([]),
            json!({"marker":[]}),
            json!({"claude":{}}),
            json!({"claude":[]}),
            json!({"claude":["marker"]}),
            json!({"claude":[{"config_dir":"/marker"}]}),
            json!({"claude":[{"account":"marker\n"}]}),
            json!({"claude":[{"account":"a","config_dir":"marker"}]}),
            json!({"claude":[{"account":"a","token":"marker"}]}),
            json!({"claude":[{"account":"marker"},{"account":"marker","config_dir":"/b"}]}),
            json!({"claude":[{"account":"a","config_dir":"/marker"},
                {"account":"b","config_dir":"/marker"}]}),
        ] {
            let error = read(Some(table.clone()), &[]).unwrap_err();
            assert!(
                error.contains(SETTING) && !error.contains("marker"),
                "{table}"
            );
        }
        for name in ["CLAUDE_CONFIG_DIR", "PSYCHE_CLAUDE_CLI"] {
            let error = read(None, &[(name, "marker")]).unwrap_err();
            assert!(error.contains(name) && !error.contains("marker"));
        }
    }

    #[test]
    fn antigravity_uses_the_official_client_and_its_own_models() {
        let own = [("PSYCHE_ANTIGRAVITY_BIN", "/bin/agy")];
        let one = read_for(Provider::Antigravity, None, &own).unwrap();
        assert_eq!(one.program, Some("/bin/agy".into()));
        assert_eq!(one.sign_ins[0].account, "antigravity");
        assert_eq!(one.sign_ins[0].directory, None);
        let list = json!({"antigravity":{"accounts":[{"account":"home"},
            {"account":"work","config_dir":"/work"}],"pin":"work"}});
        let two = read_for(Provider::Antigravity, Some(list), &[]).unwrap();
        assert_eq!(two.pin.as_deref(), Some("work"));
        assert_eq!(two.sign_ins[1].directory, Some("/work".into()));
        let chosen = defaults_from(
            |name| Ok((name == GATEWAY).then(|| "antigravity-subscription".to_owned())),
            Opening::default,
        );
        let expected = [
            ("PSYCHE_FORMAT", "anthropic-messages"),
            ("PSYCHE_MODEL", "gemini-4-neon"),
        ];
        assert_eq!(chosen, expected);
        assert_eq!(background_model(Provider::Antigravity), "gemini-4-hydrogen");
        assert!(missing(Provider::Antigravity).contains("PSYCHE_ANTIGRAVITY_BIN"));
        let device = ["login", "antigravity", "--device"].map(String::from);
        assert!(login(&device).is_err());
    }

    #[test]
    fn an_antigravity_sign_in_without_a_file_is_found_only_with_its_client() {
        let home = tempfile::tempdir().unwrap();
        let client = std::env::current_exe().unwrap();
        let missing = home.path().join("missing");
        let found = |client: &Path, list: Option<Value>, held: bool| {
            let lookup = |key: &str| {
                Ok(match key {
                    "HOME" | "USERPROFILE" | "PSYCHE_HOME" => home.path().to_str().map(Into::into),
                    "PSYCHE_ANTIGRAVITY_BIN" => client.to_str().map(Into::into),
                    SETTING => list.as_ref().map(ToString::to_string),
                    _ => None,
                })
            };
            discovered_with(&lookup, &|| held)
                .iter()
                .any(|one| one.provider == Provider::Antigravity)
        };
        assert!(found(&client, None, true));
        assert!(!found(&client, None, false), "nobody signed in");
        assert!(!found(&missing, None, true), "no client");
        assert!(!found(&missing, None, false));
        // What the client leaves in its folder without a sign-in says nothing.
        let folder = home.path().join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("settings.json"), "{}").unwrap();
        assert!(!found(&client, None, false));
        // A list for another provider changes nothing here.
        let other = json!({"claude":[{"account":"a"}]});
        assert!(found(&client, Some(other), true));
        // The file is still enough.
        std::fs::write(folder.join("antigravity-oauth-token-unified"), "").unwrap();
        assert!(found(&client, None, false));
    }

    #[test]
    fn grok_uses_its_own_folder_or_the_products_registration() {
        let own = [("GROK_HOME", "/one"), ("PSYCHE_GROK_CLI", "/bin/g")];
        let grok = read_for(Provider::Grok, None, &own).unwrap();
        assert_eq!(grok.sign_ins[0].directory, Some("/one".into()));
        assert_eq!(grok.program, Some("/bin/g".into()));
        assert!(grok.oauth.is_none());
        let direct = |raw: &str| read_for(Provider::GrokDirect, None, &[(GROK_OAUTH, raw)]);
        let ready = direct(r#"{"client_id":"ours","callback_port":7000}"#).unwrap();
        let registered = OAuthClient::new("ours").unwrap();
        assert_eq!(ready.oauth, Some(Box::new(registered.callback_port(7000))));
        // A setting from before still opens and changes nothing.
        let older = direct(r#"{"client_id":"ours","paid_usage_off":["x"],"callback_port":7000}"#);
        assert_eq!(older.unwrap().oauth, ready.oauth);
        assert_eq!(
            ready.sign_ins[0].directory,
            Some("/state/subscriptions/grok-direct".into())
        );
        for wrong in [
            "marker",
            "{}",
            r#"{"client_id":"mark er"}"#,
            r#"{"client_id":"a","api_key":"marker"}"#,
            r#"{"client_id":"a","callback_port":70000}"#,
            r#"{"client_id":"a","issuer":"https://marker.invalid"}"#,
            r#"{"client_id":"a","issuer":"https://marker.invalid","api":"https://api.x.ai/v1"}"#,
        ] {
            let error = direct(wrong).unwrap_err();
            assert!(
                error.contains(GROK_OAUTH) && !error.contains("mark"),
                "{error}"
            );
        }
    }

    #[test]
    fn only_a_known_subscription_replaces_the_shared_gateway() {
        let select = |value: Option<&str>| selected(|_| value.map(Into::into));
        assert_eq!(select(None), Ok(None));
        assert_eq!(select(Some("RIYA")), Ok(None));
        assert_eq!(
            select(Some("claude-subscription")),
            Ok(Some(Provider::Claude))
        );
        assert_eq!(
            select(Some("chatgpt-subscription")),
            Ok(Some(Provider::ChatGpt))
        );
        assert_eq!(
            select(Some("codex-subscription")),
            Ok(Some(Provider::Codex))
        );
        assert_eq!(
            select(Some("grok-direct-subscription")),
            Ok(Some(Provider::GrokDirect))
        );
        assert_eq!(
            select(Some("antigravity-subscription")),
            Ok(Some(Provider::Antigravity))
        );
        assert!(select(Some("other-subscription")).is_err());
    }
}
