// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Official subscriptions already signed in on this computer. This reads their
//! names and folders from the environment and never opens a credential.
use crate::program::Failure;
use crate::{cli::Exit, config};
use psyche_model::{OAuthClient, Provider, SignIn, Standing, Subscription};
use psyche_types::{At, Cancel, ModelError};
use serde_json::Value;
use std::{
    env,
    ffi::OsString,
    io::Write,
    path::{Path, PathBuf},
};

pub(crate) const SETTING: &str = "PSYCHE_SUBSCRIPTIONS";
const GATEWAY: &str = "PSYCHE_GATEWAY";
/// The product's own registration with xAI, for `grok-direct`.
const GROK_OAUTH: &str = "PSYCHE_GROK_OAUTH";
const LOGIN: &str = "use psyche login claude|codex|grok|grok-direct [ACCOUNT] [--device]";

/// The model for background work when nobody chose one. The usual default
/// belongs to another provider.
pub(crate) const fn background_model(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "haiku",
        Provider::Codex => "gpt-6-luna",
        Provider::Grok | Provider::GrokDirect => "grok-4.5",
    }
}

/// The variable that names the official client's executable, and the client's
/// own variable for its folder. `None` when Psyche signs in by itself.
const fn variables(provider: Provider) -> Option<(&'static str, &'static str)> {
    match provider {
        Provider::Claude => Some(("PSYCHE_CLAUDE_CLI", "CLAUDE_CONFIG_DIR")),
        Provider::Codex => Some(("PSYCHE_CODEX_CLI", "CODEX_HOME")),
        Provider::Grok => Some(("PSYCHE_GROK_CLI", "GROK_HOME")),
        Provider::GrokDirect => None,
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
        .ok_or("PSYCHE_GATEWAY names an unknown subscription. Use claude-subscription, codex-subscription, grok-subscription or grok-direct-subscription")
}

/// The client's folder inside the home folder when nothing else is chosen.
/// `None` when Psyche signs in by itself and keeps its own folder.
const fn usual_folder(provider: Provider) -> Option<&'static str> {
    match provider {
        Provider::Claude => Some(".claude"),
        Provider::Codex => Some(".codex"),
        Provider::Grok => Some(".grok"),
        Provider::GrokDirect => None,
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
        if found.iter().any(|known| {
            known.account == account
                || known.directory.as_deref().map(same) == directory.as_deref().map(same)
        }) {
            return refuse(" repeats an account or config_dir");
        }
        found.push(SignIn { account, directory });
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

/// Every sign-in the person listed for this provider. Without a list, only the
/// client's current one takes part.
pub(crate) fn settings(
    provider: Provider,
    lookup: impl Fn(&str) -> Result<Option<String>, String>,
) -> Result<Subscription, String> {
    let (client, own_folder) = variables(provider).unzip();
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
    let usual = usual.as_deref().map(same);
    // Naming the usual folder means the same sign-in as naming none.
    let named = |path: PathBuf| (Some(same(&path)) != usual).then_some(path);
    let listed = match lookup(SETTING)? {
        Some(raw) => listed(provider, &raw, named)?,
        None => None,
    };
    let Listed {
        mut sign_ins,
        pin,
        order,
    } = match listed {
        Some(listed) => listed,
        None => Listed {
            sign_ins: vec![SignIn {
                account: provider.name().into(),
                directory: path(own_folder)?.and_then(named),
            }],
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
    Ok(Subscription {
        provider,
        sign_ins,
        pin,
        order,
        program: path(client)?,
        state,
        oauth,
    })
}

pub(crate) fn variable(name: &str) -> Result<Option<String>, String> {
    match env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => Err(format!("{name} must be UTF-8")),
    }
}

pub(crate) fn missing(provider: Provider) -> String {
    match variables(provider) {
        Some((client, _)) => format!(
            "the official {} client was not found. Install it or set {client}",
            provider.name()
        ),
        None => format!(
            "grok-direct needs {GROK_OAUTH} with the client_id that xAI issued to this product, and \"paid_usage_off\" listing every account whose pay-as-you-go and prepaid credits are off, such as [\"grok-direct\"]. grok-subscription needs neither"
        ),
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
    let unpaid = fields.remove("paid_usage_off");
    let port = fields.remove("callback_port");
    if !fields.is_empty() {
        return Err(refuse(
            " has an unknown setting. Use client_id, scopes, callback_port, paid_usage_off, issuer and api",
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
    let accounts = match &unpaid {
        None => Some(Vec::new()),
        Some(Value::Array(names)) => names.iter().map(Value::as_str).collect(),
        Some(_) => None,
    };
    let accounts =
        accounts.ok_or_else(|| refuse(": paid_usage_off must be a list of account labels"))?;
    Ok(client.paid_usage_is_off(&accounts))
}

/// `psyche login PROVIDER [ACCOUNT]` runs the official client's own sign-in on
/// this terminal. The client prints a link and accepts a pasted code, so it
/// also works over a remote shell.
///
/// # Errors
/// Names a wrong argument or setting, or a client that is not installed.
pub fn login(args: &[String]) -> Result<Exit, Failure> {
    let usage = || Failure::new(Exit::Usage, LOGIN);
    let device = args.iter().any(|arg| arg == "--device");
    let named: Vec<_> = args.iter().filter(|arg| *arg != "--device").collect();
    let (provider, account) = match named[..] {
        [_, provider] => (provider, None),
        [_, provider, account] => (provider, Some(account.as_str())),
        _ => return Err(usage()),
    };
    let provider = Provider::parse(provider).ok_or_else(usage)?;
    // An official client chooses its own way to sign in.
    if device && provider != Provider::GrokDirect {
        return Err(usage());
    }
    let settings = settings(provider, variable).map_err(|why| Failure::new(Exit::Config, why))?;
    if account.is_some_and(|name| settings.sign_ins.iter().all(|s| s.account != name)) {
        return Err(Failure::new(
            Exit::Usage,
            format!("this account is not listed in {SETTING}"),
        ));
    }
    if provider == Provider::GrokDirect {
        return direct_login(&settings, account, device);
    }
    let status = settings
        .login(account)
        .map_err(|_| Failure::new(Exit::Config, missing(provider)))?
        .status()?;
    if !status.success() {
        return Ok(Exit::Failed);
    }
    settings.renewed(account);
    Ok(Exit::Success)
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
        let show = |prompt: &psyche_model::DevicePrompt| {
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
    settings.renewed(account);
    println!("Signed in.");
    Ok(Exit::Success)
}

fn describe(standing: &Standing) -> String {
    let mut parts = Vec::new();
    if standing.needs_sign_in {
        parts.push("sign in again".to_owned());
    }
    for (family, reset) in &standing.limits {
        let time = psyche_record::local_time(At(*reset)).unwrap_or_default();
        let scope = if family.is_empty() {
            String::new()
        } else {
            format!(" for {family}")
        };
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

/// `psyche accounts` shows what earlier requests learned. It asks no provider.
///
/// # Errors
/// Names an invalid setting.
pub fn accounts(out: &mut impl Write) -> Result<Exit, Failure> {
    let wrong = |why| Failure::new(Exit::Config, why);
    let selected = selected(|name| variable(name).ok().flatten())
        .map_err(|why| Failure::new(Exit::Config, why))?;
    let raw = variable(SETTING).map_err(wrong)?;
    let mut shown = Vec::new();
    for provider in Provider::ALL {
        let standings = settings(provider, variable).map_err(wrong)?.standings();
        let named = match &raw {
            Some(raw) => listed(provider, raw, Some).map_err(wrong)?.is_some(),
            None => false,
        };
        let used = |s: &Standing| s.needs_sign_in || s.used.is_some() || !s.limits.is_empty();
        let chosen = named || selected == Some(provider) || standings.iter().any(used);
        shown.push((provider, chosen, standings));
    }
    // Leave out a client that nobody set up or used, unless that is all.
    let any = shown.iter().any(|(_, chosen, _)| *chosen);
    for (provider, _, standings) in shown.into_iter().filter(|s| s.1 || !any) {
        for standing in standings {
            let (name, state) = (&standing.account, describe(&standing));
            writeln!(out, "{}  {name}  {state}", provider.name())?;
        }
    }
    Ok(Exit::Success)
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
    fn grok_uses_its_own_folder_or_the_products_registration() {
        let own = [("GROK_HOME", "/one"), ("PSYCHE_GROK_CLI", "/bin/g")];
        let grok = read_for(Provider::Grok, None, &own).unwrap();
        assert_eq!(grok.sign_ins[0].directory, Some("/one".into()));
        assert_eq!(grok.program, Some("/bin/g".into()));
        assert!(grok.oauth.is_none());
        let direct = |raw: &str| read_for(Provider::GrokDirect, None, &[(GROK_OAUTH, raw)]);
        let ready =
            direct(r#"{"client_id":"ours","paid_usage_off":["grok-direct"],"callback_port":7000}"#);
        let ready = ready.unwrap();
        let registered = OAuthClient::new("ours").unwrap();
        assert_eq!(
            ready.oauth,
            Some(Box::new(
                registered
                    .callback_port(7000)
                    .paid_usage_is_off(&["grok-direct"])
            ))
        );
        assert_eq!(
            ready.sign_ins[0].directory,
            Some("/state/subscriptions/grok-direct".into())
        );
        for wrong in [
            "marker",
            "{}",
            r#"{"client_id":"mark er"}"#,
            r#"{"client_id":"a","paid_usage_off":"marker"}"#,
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
            select(Some("codex-subscription")),
            Ok(Some(Provider::Codex))
        );
        assert_eq!(
            select(Some("grok-direct-subscription")),
            Ok(Some(Provider::GrokDirect))
        );
        assert!(select(Some("other-subscription")).is_err());
    }
}
