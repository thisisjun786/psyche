// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche hub`: answer the model calls of worker computers with the accounts
//! of this one. `PSYCHE_HUB` says which accounts that are. Only a person at
//! this computer can make a token.
use crate::{
    calls::{self, Endpoint},
    cli::Exit,
    config, live,
    program::Failure,
    subscription,
};
use psys_model::{Clock as _, Provider};
use psys_model_relay::{
    Certificate, Door, Grant, Grants, LONGEST_HOURS, Limits, Relay, Upstream, bind, spent,
};
use psys_types::At;
use serde_json::{Map, Value};
use std::{
    collections::BTreeMap,
    io::Write,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    time::Duration,
};
use tokio::signal::unix::{SignalKind, signal};

const SETTING: &str = "PSYCHE_HUB";
const HOUR_MS: u64 = 3_600_000;

pub const HELP: &str = "\
Answer model calls of worker computers with the accounts of this one.
Keys and sign-ins stay here. A worker gets a token that expires.
Usage:
  psyche hub serve [--bind ADDRESS] [--tls-cert FILE --tls-key FILE]
                   [--every-interface]
                               Serve workers until Ctrl-C
  psyche hub token --worker NAME --run ID --model M --account A
                   [--budget TOKENS] [--concurrency N] [--hours N]
                               Print a new token once. Repeat --model and
                               --account to allow more than one. Model use is
                               counted and has no limit without --budget
  psyche hub revoke ID         End a token and what it is running
  psyche hub status            List tokens with their use and time left

psyche fleet serve lends the same accounts to the jobs it gives out, without a
token to carry. This command is for programs that are no job of a hub.

PSYCHE_HUB lists the accounts that workers may use, as JSON:
  {\"api\":{\"research\":{\"url\":\"https://api.example.com\",
                       \"wire_format\":\"openai-chat\",
                       \"api_key_env\":\"PSYCHE_KEY_RESEARCH\"}},
   \"subscriptions\":{\"claude\":[\"work\"]},
   \"per_account\":4,\"clients\":8}
wire_format is anthropic-messages, openai-responses or openai-chat. A token
names an API key as research and a subscription as claude/work. No subscription
serves workers until its account is listed here. PSYCHE_SUBSCRIPTIONS names the
accounts. An account listed nowhere has its provider's name, as in claude/claude.
per_account limits the requests one account answers at once, and clients limits
the official clients that run at once.

ADDRESS is an IP address with an optional port (default: 127.0.0.1:7979). The
address of a Tailscale or WireGuard interface works without TLS. Any other
private address needs a certificate. 0.0.0.0 also needs --every-interface. A
hub never serves the public internet.

A token allows 1000000 tokens, 4 requests at once and 12 hours unless you choose
otherwise, and at most 168 hours. A request reserves its largest possible use
first and gets back what it did not use.

On the worker computer:
  PSYCHE_GATEWAY=hub           Send model calls to a hub
  ICARUS_BASE_URL=URL          The address that serve prints
  ICARUS_API_KEY=TOKEN         The token, or its keychain entry
  RIYA_ACCOUNT=ROUTE           research or claude, if the token allows several
  RIYA_HUB_CA=FILE             The certificate authority of a hub with TLS
  PSYCHE_FORMAT, PSYCHE_MODEL and PSYCHE_BACKGROUND_MODEL
                               A format and models that the token's route takes
";

fn usage(why: &'static str) -> Failure {
    Failure::new(Exit::Usage, format!("hub: {why}. See psyche hub --help"))
}

fn wrong(why: impl Into<String>) -> Failure {
    Failure::new(Exit::Config, why.into())
}

/// Each option at most once, except the ones a person may repeat.
struct Options(BTreeMap<&'static str, Vec<String>>);

impl Options {
    fn read(args: &[String], known: &[&'static str], flags: &[&str]) -> Result<Self, Failure> {
        let mut found = BTreeMap::<_, Vec<String>>::new();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let Some(&name) = known.iter().find(|&&name| name == arg) else {
                return Err(usage("unknown option"));
            };
            let value = if flags.contains(&name) {
                String::new()
            } else {
                let value = args.next().filter(|value| !value.is_empty());
                value
                    .ok_or_else(|| usage("an option needs a value"))?
                    .clone()
            };
            let values = found.entry(name).or_default();
            if !values.is_empty() && !["--model", "--account"].contains(&name) {
                return Err(usage("an option is repeated"));
            }
            values.push(value);
        }
        Ok(Self(found))
    }

    fn all(&mut self, name: &str) -> Vec<String> {
        self.0.remove(name).unwrap_or_default()
    }

    fn one(&mut self, name: &str) -> Option<String> {
        self.all(name).pop()
    }

    fn number(&mut self, name: &str, default: u64) -> Result<u64, Failure> {
        let Some(text) = self.one(name) else {
            return Ok(default);
        };
        positive(&text)
    }
}

fn positive(text: &str) -> Result<u64, Failure> {
    let number = text.parse().ok().filter(|&number| number > 0);
    number.ok_or_else(|| usage("expected a positive whole number"))
}

/// What `PSYCHE_HUB` offers. Reading it opens nothing.
#[derive(Debug)]
pub(crate) struct Offered {
    api: Map<String, Value>,
    subscriptions: Vec<(Provider, Vec<String>)>,
    pub limits: Limits,
}

impl Offered {
    /// What this computer offers, if its owner set anything.
    pub fn here() -> Result<Option<Self>, String> {
        let raw = subscription::variable(SETTING)?;
        raw.map(|raw| Self::read(&raw)).transpose()
    }

    /// A mistyped account would otherwise first show up on the worker.
    pub fn check(accounts: &[String]) -> Result<(), String> {
        let Some(offered) = Self::here()? else {
            return Ok(());
        };
        let offered = offered.accounts();
        if accounts.iter().all(|account| offered.contains(account)) {
            return Ok(());
        }
        Err(format!("{SETTING} offers only {}", offered.join(", ")))
    }

    fn read(raw: &str) -> Result<Self, String> {
        let refuse = |why: &str| Err(format!("{SETTING}{why}"));
        let Ok(Value::Object(mut fields)) = serde_json::from_str(raw) else {
            return refuse(" must be a JSON object");
        };
        let mut table = |name: &str| match fields.remove(name) {
            None => Ok(Map::new()),
            Some(Value::Object(table)) => Ok(table),
            Some(_) => Err(format!("{SETTING}: {name} must be an object")),
        };
        let (api, listed) = (table("api")?, table("subscriptions")?);
        let mut limits = Limits::default();
        for (name, limit) in [
            ("per_account", &mut limits.per_account),
            ("clients", &mut limits.clients),
        ] {
            if let Some(value) = fields.remove(name) {
                let number = value.as_u64().and_then(|n| usize::try_from(n).ok());
                let Some(number) = number.filter(|&number| number > 0) else {
                    return refuse(&format!(": {name} must be a positive whole number"));
                };
                *limit = number;
            }
        }
        if !fields.is_empty() {
            return refuse(
                " has an unknown setting. Use api, subscriptions, per_account and clients",
            );
        }
        let mut subscriptions = Vec::new();
        for (name, accounts) in listed {
            let Some(provider) = Provider::parse(&name) else {
                let names = Provider::ALL.map(Provider::name).join(", ");
                return refuse(&format!(": subscriptions takes {names}"));
            };
            let accounts = accounts.as_array().and_then(|accounts| {
                let names = accounts.iter().map(|name| name.as_str().map(str::to_owned));
                names.collect::<Option<Vec<_>>>()
            });
            let Some(accounts) = accounts.filter(|accounts| !accounts.is_empty()) else {
                return refuse(&format!(": subscriptions.{name} must list account labels"));
            };
            subscriptions.push((provider, accounts));
        }
        if api.is_empty() && subscriptions.is_empty() {
            return refuse(" offers no account. Add one to api or subscriptions");
        }
        Ok(Self {
            api,
            subscriptions,
            limits,
        })
    }

    /// The names that a token uses.
    pub fn accounts(&self) -> Vec<String> {
        let lent = self.subscriptions.iter().flat_map(|(provider, accounts)| {
            let own = |account| format!("{}/{account}", provider.name());
            accounts.iter().map(own)
        });
        self.api.keys().cloned().chain(lent).collect()
    }

    /// Open every connection without sending anything.
    pub fn open(
        self,
        lookup: impl Fn(&str) -> Result<Option<String>, String>,
    ) -> Result<Vec<Upstream>, String> {
        let mut routes = Vec::new();
        for (name, value) in self.api {
            // The label is not repeated. It could be a misplaced key.
            let at = format!("{SETTING}: api");
            let Endpoint::Http(mut connection) = calls::endpoint(&at, value, &lookup)? else {
                return Err(format!("{at} takes no subscription. Use subscriptions"));
            };
            connection.account.clone_from(&name);
            let gateway = Endpoint::Http(connection).open("");
            let gateway = gateway.map_err(|_| format!("{at} has an invalid url, key or label"))?;
            routes.push(Upstream::api(&name, gateway));
        }
        for (provider, shared) in self.subscriptions {
            let settings = subscription::settings(provider, &lookup)?;
            let gateway = Endpoint::Subscription(settings).open("");
            let gateway = gateway.map_err(|_| subscription::missing(provider))?;
            routes.push(Upstream::subscription(provider.name(), gateway, &shared));
        }
        Ok(routes)
    }
}

fn address(text: &str) -> Option<SocketAddr> {
    let ip = |ip: IpAddr| SocketAddr::new(ip, bind::DEFAULT.port());
    text.parse().ok().or_else(|| text.parse().ok().map(ip))
}

fn state() -> Result<PathBuf, Failure> {
    Ok(config::home().map_err(wrong)?.join("hub"))
}

/// # Errors
/// Fails on wrong arguments or settings, or if the hub cannot run.
pub fn execute(args: &[String], out: &mut impl Write) -> Result<Exit, Failure> {
    let args = args.get(1..).unwrap_or_default();
    let Some((action, rest)) = args.split_first() else {
        return Err(usage("use serve, token, revoke or status"));
    };
    match action.as_str() {
        "serve" => serve(rest, out),
        "token" => token(rest, out),
        "revoke" => {
            let [id] = rest else {
                return Err(usage("name one token ID from psyche hub status"));
            };
            let id = Grants::open(&state()?)?.revoke(id);
            let id = id.map_err(|error| Failure::new(Exit::Failed, format!("hub: {error}")))?;
            writeln!(out, "revoked {}", id.short())?;
            Ok(Exit::Success)
        }
        "status" if rest.is_empty() => status(out),
        _ => Err(usage("use serve, token, revoke or status")),
    }
}

fn serve(args: &[String], out: &mut impl Write) -> Result<Exit, Failure> {
    const EVERYWHERE: &str = "--every-interface";
    let known = ["--bind", "--tls-cert", "--tls-key", EVERYWHERE];
    let mut options = Options::read(args, &known, &[EVERYWHERE])?;
    let address = match options.one("--bind") {
        None => bind::DEFAULT,
        Some(text) => address(&text)
            .ok_or_else(|| usage("--bind takes an IP address with an optional port"))?,
    };
    let certificate = match (options.one("--tls-cert"), options.one("--tls-key")) {
        (None, None) => None,
        (Some(chain), Some(key)) => Some(Certificate {
            chain: chain.into(),
            key: key.into(),
        }),
        _ => return Err(usage("give --tls-cert and --tls-key together")),
    };
    let everywhere = options.one(EVERYWHERE).is_some();
    let offered = Offered::here().map_err(wrong)?;
    let offered = offered.ok_or_else(|| {
        wrong(format!(
            "set {SETTING} to the accounts that workers may use. See psyche hub --help"
        ))
    })?;
    let (limits, accounts) = (offered.limits, offered.accounts());

    let runtime = tokio::runtime::Runtime::new()?;
    let ended = runtime.block_on(async {
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;
        // Refuse a wrong address before opening an account.
        let door = Door::open(address, certificate.as_ref(), everywhere)
            .await
            .map_err(|error| wrong(format!("hub: {error}")))?;
        let routes = offered.open(subscription::variable).map_err(wrong)?;
        let log = |line: &str| eprintln!("psyche: {line}");
        let relay = Relay::open(&state()?, routes, limits, log)
            .map_err(|error| wrong(format!("hub: {error}")))?;
        let scheme = if certificate.is_some() {
            "https"
        } else {
            "http"
        };
        let ready = format!("hub ready at {scheme}://{}", door.address()?);
        // A reader that leaves after the address must not end the hub.
        let _ = writeln!(out, "{ready}\naccounts: {}", accounts.join(", "));
        let _ = out.flush();
        let mut exit = Exit::Stopped;
        let stop = async {
            tokio::select! {
                _ = interrupt.recv() => {}
                _ = terminate.recv() => exit = Exit::Terminated,
            }
        };
        door.serve(relay, stop).await;
        Ok::<_, Failure>(exit)
    });
    runtime.shutdown_timeout(Duration::from_secs(2));
    ended
}

fn token(args: &[String], out: &mut impl Write) -> Result<Exit, Failure> {
    let known = [
        "--worker",
        "--run",
        "--model",
        "--account",
        "--budget",
        "--concurrency",
        "--hours",
    ];
    let mut options = Options::read(args, &known, &[])?;
    let (Some(worker), Some(run)) = (options.one("--worker"), options.one("--run")) else {
        return Err(usage("token needs --worker and --run"));
    };
    let (models, accounts) = (options.all("--model"), options.all("--account"));
    if models.is_empty() || accounts.is_empty() {
        return Err(usage("token needs at least one --model and one --account"));
    }
    Offered::check(&accounts).map_err(wrong)?;
    let max_tokens = options.one("--budget");
    let max_tokens = max_tokens.as_deref().map(positive).transpose()?;
    let max_concurrent = usize::try_from(options.number("--concurrency", 4)?)
        .map_err(|_| usage("--concurrency is too large"))?;
    let hours = options.number("--hours", 12)?;
    if hours > LONGEST_HOURS {
        return Err(usage("a token lives at most 168 hours"));
    }
    let At(now) = live::Wall.now();
    let issued = Grants::open(&state()?)?.issue(Grant {
        worker,
        run,
        models,
        accounts,
        max_tokens,
        max_concurrent,
        expires_at_ms: now + hours * HOUR_MS,
    });
    let issued = issued.map_err(|error| Failure::new(Exit::Usage, format!("hub: {error}")))?;
    // Only the token goes to stdout, so it can go straight into a keychain.
    writeln!(out, "{}", issued.token)?;
    eprintln!(
        "psyche: token {} ends in {hours} hours. It is not shown again. End it early with psyche hub revoke {}",
        issued.id.short(),
        issued.id.short()
    );
    Ok(Exit::Success)
}

fn status(out: &mut impl Write) -> Result<Exit, Failure> {
    let folder = state()?;
    let listed = Grants::open(&folder)?.list()?;
    if listed.is_empty() {
        writeln!(out, "no tokens")?;
        return Ok(Exit::Success);
    }
    let used = spent(&folder)?;
    let At(now) = live::Wall.now();
    for one in listed {
        let grant = one.grant;
        let left = grant.expires_at_ms.saturating_sub(now);
        let standing = if one.revoked {
            "revoked".to_owned()
        } else if left == 0 {
            "expired".to_owned()
        } else {
            format!("{}h {}m left", left / HOUR_MS, left % HOUR_MS / 60_000)
        };
        let cap = grant.max_tokens.map(|most| format!(" of {most}"));
        writeln!(
            out,
            "{}  {}/{}  {standing}  {}{} tokens  {}  {}",
            one.id.short(),
            grant.worker,
            grant.run,
            used(&one.id),
            cap.unwrap_or_default(),
            grant.accounts.join(","),
            grant.models.join(","),
        )?;
    }
    Ok(Exit::Success)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hub_offers_only_what_its_owner_lists() {
        let raw = r#"{"api":{"research":{"url":"https://api.example.com",
            "wire_format":"openai-chat","api_key_env":"PSYCHE_KEY_R"}},
            "subscriptions":{"claude":["work"]},"per_account":2}"#;
        let offered = Offered::read(raw).unwrap();
        assert_eq!(offered.accounts(), ["research", "claude/work"]);
        assert_eq!((offered.limits.per_account, offered.limits.clients), (2, 8));
    }

    #[test]
    fn a_wrong_setting_is_named_without_repeating_values() {
        for raw in [
            "private-input",
            "{}",
            r#"{"private-input":1}"#,
            r#"{"api":["private-input"]}"#,
            r#"{"subscriptions":{"private-input":["work"]}}"#,
            r#"{"subscriptions":{"claude":[]}}"#,
            r#"{"subscriptions":{"claude":"private-input"}}"#,
            r#"{"subscriptions":{"claude":["work"]},"clients":0}"#,
        ] {
            let error = Offered::read(raw).unwrap_err();
            assert!(error.starts_with(SETTING), "{error}");
            assert!(!error.contains("private-input"), "{error}");
        }
        let raw = r#"{"api":{"private-input":{"url":"https://api.example.com",
            "wire_format":"openai-chat","api_key_env":"private-input"}}}"#;
        let error = Offered::read(raw)
            .unwrap()
            .open(|_| Ok(None))
            .err()
            .unwrap();
        assert!(!error.contains("private-input"), "{error}");
    }

    #[test]
    fn the_port_may_be_left_out() {
        for (text, expected) in [
            ("100.64.0.5", Some("100.64.0.5:7979")),
            ("127.0.0.1:0", Some("127.0.0.1:0")),
            ("::1", Some("[::1]:7979")),
            ("[::1]:80", Some("[::1]:80")),
            ("example.com", None),
        ] {
            assert_eq!(address(text), expected.map(|text| text.parse().unwrap()));
        }
    }
}
