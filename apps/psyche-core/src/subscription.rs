// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Official subscriptions already signed in on this computer. This reads their
//! names and folders from the environment and never opens a credential.
use crate::program::Failure;
use crate::{cli::Exit, config};
use psyche_model::{Provider, SignIn, Standing, Subscription};
use psyche_types::At;
use serde_json::Value;
use std::{
    env,
    ffi::OsString,
    io::Write,
    path::{Path, PathBuf},
};

pub(crate) const SETTING: &str = "PSYCHE_SUBSCRIPTIONS";
const GATEWAY: &str = "PSYCHE_GATEWAY";

/// The model for background work when nobody chose one. The usual default
/// belongs to another provider.
pub(crate) const fn background_model(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "haiku",
        Provider::Codex => "gpt-6-luna",
    }
}

/// The variable that names the official client's executable, and the client's
/// own variable for its folder.
const fn variables(provider: Provider) -> (&'static str, &'static str) {
    match provider {
        Provider::Claude => ("PSYCHE_CLAUDE_CLI", "CLAUDE_CONFIG_DIR"),
        Provider::Codex => ("PSYCHE_CODEX_CLI", "CODEX_HOME"),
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
        .ok_or("PSYCHE_GATEWAY names an unknown subscription. Use claude-subscription or codex-subscription")
}

/// The client's folder inside the home folder when nothing else is chosen.
const fn usual_folder(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => ".claude",
        Provider::Codex => ".codex",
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
    let (client, own_folder) = variables(provider);
    let path = |name: &str| match lookup(name)?.filter(|value| !value.is_empty()) {
        None => Ok(None),
        Some(value) => folder(&value)
            .map(Some)
            .ok_or_else(|| format!("{name} must be an absolute path")),
    };
    let home = |name: &str| lookup(name).ok().flatten().as_deref().and_then(folder);
    let usual = home(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(|home| same(&home.join(usual_folder(provider))));
    // Naming the usual folder means the same sign-in as naming none.
    let named = |path: PathBuf| (Some(same(&path)) != usual).then_some(path);
    let listed = match lookup(SETTING)? {
        Some(raw) => listed(provider, &raw, named)?,
        None => None,
    };
    let Listed {
        sign_ins,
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
    let home = config::home_from(|name| lookup(name).ok().flatten().map(OsString::from))?;
    // A relative home would move with the client's own working folder.
    let state = std::path::absolute(home.join("subscriptions")).ok();
    Ok(Subscription {
        provider,
        sign_ins,
        pin,
        order,
        program: path(client)?,
        state,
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
    format!(
        "the official {} client was not found. Install it or set {}",
        provider.name(),
        variables(provider).0
    )
}

/// `psyche login PROVIDER [ACCOUNT]` runs the official client's own sign-in on
/// this terminal. The client prints a link and accepts a pasted code, so it
/// also works over a remote shell.
///
/// # Errors
/// Names a wrong argument or setting, or a client that is not installed.
pub fn login(args: &[String]) -> Result<Exit, Failure> {
    const USE: &str = "use psyche login claude|codex [ACCOUNT]";
    let (provider, account) = match args {
        [_, provider] => (provider, None),
        [_, provider, account] => (provider, Some(account.as_str())),
        _ => {
            return Err(Failure::new(Exit::Usage, USE));
        }
    };
    let provider = Provider::parse(provider).ok_or_else(|| Failure::new(Exit::Usage, USE))?;
    let settings = settings(provider, variable).map_err(|why| Failure::new(Exit::Config, why))?;
    if account.is_some_and(|name| settings.sign_ins.iter().all(|s| s.account != name)) {
        return Err(Failure::new(
            Exit::Usage,
            format!("this account is not listed in {SETTING}"),
        ));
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
        settings(Provider::Claude, |name| {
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
        assert!(select(Some("other-subscription")).is_err());
    }
}
