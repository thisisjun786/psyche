// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche telegram`: work with Psyche from Telegram.
//!
//! One loop asks Telegram for updates and never waits for anything else. Each
//! chat or topic has a worker with its own session and `psyche rpc` process,
//! and an outbox that respects Telegram's limits.
mod api;
mod channel;
mod chat;
mod core;
mod outbox;
mod route;
mod state;
mod text;

use crate::{cli::Exit, config, program::Failure, signals};
use api::{Backoff, Bot, Error, Update, User};
use chat::Inbound;
use psys_model::keychain::{Entry, KeychainError};
use route::Scope;
use serde_json::{Value, json};
use state::State;
use std::{
    collections::{BTreeSet, HashMap},
    io,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::{
    signal::unix::{Signal, SignalKind, signal},
    sync::mpsc::{UnboundedSender, unbounded_channel},
    task::JoinSet,
};

pub(crate) const TOKEN: &str = "PSYCHE_TELEGRAM_TOKEN";
const ALLOW: &str = "PSYCHE_TELEGRAM_ALLOW";
/// The entry that `psyche key set telegram` writes.
pub(crate) const ACCOUNT: &str = "telegram";
/// How long the last messages may take when the gateway stops.
const FLUSH: Duration = Duration::from_secs(5);
const USAGE: &str =
    "use psyche telegram [--allow-user ID[,ID]] [--idle-minutes N] [--base-url URL]";

pub(crate) const HELP: &str = "\
Work on the current folder from Telegram
Usage:
  psyche telegram [--allow-user ID[,ID]] [--idle-minutes N] [--base-url URL]

  --allow-user ID[,ID]   Numeric Telegram user IDs that may use the bot
                         (repeatable, default: PSYCHE_TELEGRAM_ALLOW)
  --idle-minutes N       Let go of a session after N quiet minutes (default: 10)
  --base-url URL         Use another Bot API server
  -h, --help             Show this help

Store the bot token with psyche key set telegram, or set PSYCHE_TELEGRAM_TOKEN.
";

struct Options {
    allowed: BTreeSet<i64>,
    idle: Duration,
    base: String,
}

/// What every chat shares.
struct Gateway {
    bot: Arc<Bot>,
    state: Mutex<State>,
    program: PathBuf,
    /// Where new sessions work.
    folder: PathBuf,
    sessions: PathBuf,
    /// The path settings, resolved here because a session may work elsewhere.
    paths: Vec<(&'static str, PathBuf)>,
    /// A quiet session closes, so that another program can open it.
    idle: Duration,
}

impl Gateway {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn users(list: &str) -> Result<BTreeSet<i64>, &'static str> {
    list.split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(|id| id.parse().ok().filter(|id| *id > 0))
        .collect::<Option<_>>()
        .ok_or("a Telegram user is a positive number, not a name")
}

fn options(args: &[String], allow: Option<String>) -> Result<Options, Failure> {
    let usage = |cause: &str| Failure::new(Exit::Usage, cause);
    let (mut allowed, mut idle, mut base) = (None, None, None);
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let value = args.next().ok_or_else(|| usage(USAGE))?;
        match flag.as_str() {
            "--allow-user" => allowed
                .get_or_insert_with(BTreeSet::new)
                .append(&mut users(value).map_err(usage)?),
            "--idle-minutes" if idle.is_none() => {
                let minutes = value.parse::<u32>().map_err(|_| usage(USAGE))?;
                idle = Some(Duration::from_secs(u64::from(minutes) * 60));
            }
            "--base-url" if base.is_none() => base = Some(value.clone()),
            _ => return Err(usage(USAGE)),
        }
    }
    let allowed = match allowed {
        Some(allowed) => allowed,
        None => users(&allow.unwrap_or_default()).map_err(|e| Failure::new(Exit::Config, e))?,
    };
    if allowed.is_empty() {
        return Err(Failure::new(
            Exit::Config,
            format!(
                "nobody may use the bot yet. Give your numeric Telegram user ID with --allow-user or {ALLOW}"
            ),
        ));
    }
    Ok(Options {
        allowed,
        idle: idle.unwrap_or(Duration::from_secs(600)),
        base: base.unwrap_or_else(|| api::HOST.into()),
    })
}

/// The keychain first, then the environment.
fn token() -> Result<String, Failure> {
    let set = std::env::var(TOKEN).ok().filter(|token| !token.is_empty());
    let stored = Entry::parse(ACCOUNT).and_then(|entry| entry.key());
    match (stored, set) {
        (Ok(token), _) | (Err(_), Some(token)) => Ok(token),
        (Err(KeychainError::Missing | KeychainError::Unavailable), None) => Err(Failure::new(
            Exit::Config,
            format!("no bot token. Store it with psyche key set {ACCOUNT}, or set {TOKEN}"),
        )),
        (Err(error), None) => Err(Failure::new(Exit::Config, error.to_string())),
    }
}

fn paths(home: PathBuf) -> io::Result<Vec<(&'static str, PathBuf)>> {
    let mut paths = vec![("PSYCHE_HOME", home)];
    for name in [
        "PSYCHE_PRODUCT",
        "PSYCHE_RECOVERY",
        "PSYCHE_MIND_CACHE",
        "PSYCHE_POSTGRES_PROGRAMS",
    ] {
        if let Some(path) = std::env::var_os(name).filter(|path| !path.is_empty()) {
            paths.push((name, std::path::absolute(path)?));
        }
    }
    Ok(paths)
}

/// # Errors
/// Names a wrong setting, or why Telegram refused the bot. Never the token.
pub fn execute(args: &[String]) -> Result<Exit, Failure> {
    let options = options(args.get(1..).unwrap_or_default(), std::env::var(ALLOW).ok())?;
    let wrong = |cause: &str| Failure::new(Exit::Config, cause);
    let bot = Bot::new(&options.base, &token()?).map_err(wrong)?;
    let home = std::path::absolute(config::home().map_err(wrong)?)?;
    let state = State::open(&home.join("telegram"))
        .map_err(|error| Failure::new(Exit::Config, error.to_string()))?;
    let gateway = Gateway {
        bot: Arc::new(bot),
        state: Mutex::new(state),
        program: std::env::current_exe()?,
        folder: std::env::current_dir()?,
        sessions: home.join("sessions"),
        paths: paths(home)?,
        idle: options.idle,
    };
    let runtime = tokio::runtime::Runtime::new()?;
    let ended = runtime.block_on(serve(Arc::new(gateway), &options.allowed));
    runtime.shutdown_timeout(Duration::from_secs(1));
    ended
}

struct Signals([Signal; 2], Option<Signal>);

impl Signals {
    fn new() -> io::Result<Self> {
        let stops = [
            signal(SignalKind::interrupt())?,
            signal(SignalKind::terminate())?,
        ];
        Ok(Self(stops, signals::hangup()?))
    }

    async fn next(&mut self) -> Exit {
        let Self([interrupt, terminate], hangup) = self;
        tokio::select! {
            _ = interrupt.recv() => Exit::Stopped,
            _ = terminate.recv() => Exit::Terminated,
            _ = signals::heard(hangup) => Exit::Terminated,
        }
    }
}

async fn serve(gateway: Arc<Gateway>, allowed: &BTreeSet<i64>) -> Result<Exit, Failure> {
    let mut signals = Signals::new()?;
    let mut chats = Chats {
        gateway: gateway.clone(),
        open: HashMap::new(),
        workers: JoinSet::new(),
    };
    let ended = tokio::select! {
        exit = signals.next() => Ok(exit),
        failure = poll(&gateway, allowed, &mut chats) => Err(failure),
    };
    // Closing their inboxes stops the workers and their processes.
    chats.open.clear();
    tokio::select! {
        () = async { while chats.workers.join_next().await.is_some() {} } => {}
        _ = signals.next() => gateway.bot.log("a tool may still be running"),
    }
    ended
}

fn refused(error: &Error) -> Failure {
    Failure::new(
        Exit::Config,
        match error {
            Error::Refused(401 | 404, _) => {
                "Telegram does not know this bot token. Get one from @BotFather".into()
            }
            error => error.to_string(),
        },
    )
}

/// Runs until Telegram refuses the bot itself.
async fn poll(gateway: &Gateway, allowed: &BTreeSet<i64>, chats: &mut Chats) -> Failure {
    let bot = &gateway.bot;
    let mut pause = Backoff::default();
    let me = loop {
        // The network may come up after this program.
        match bot.call("getMe", &json!({})).await {
            Ok(me) => break me,
            Err(error @ Error::Refused(..)) => return refused(&error),
            Err(error) => {
                bot.log(&format!("{error}. Trying again"));
                tokio::time::sleep(pause.after(&error)).await;
            }
        }
    };
    let Ok(me) = serde_json::from_value::<User>(me) else {
        return Failure::new(Exit::Failed, "Telegram sent an unreadable answer");
    };
    gateway.state().serve(me.id);
    let menu: Vec<Value> = route::MENU
        .iter()
        .map(|(name, about)| json!({"command": name, "description": about}))
        .collect();
    if let Err(error) = bot.call("setMyCommands", &json!({"commands": menu})).await {
        bot.log(&format!("setMyCommands: {error}"));
    }
    bot.log(&format!(
        "@{} is ready for {} user(s) in {}",
        me.username,
        allowed.len(),
        gateway.folder.display()
    ));

    pause.reset();
    loop {
        let offset = gateway.state().offset();
        let updates = match bot.updates(offset).await {
            Ok(updates) => updates,
            Err(error @ Error::Refused(401 | 404, _)) => return refused(&error),
            Err(error) => {
                if !pause.failing() {
                    bot.log(&match error {
                        Error::Refused(409, _) => {
                            "another program or a webhook receives this bot's messages. Trying again".into()
                        }
                        ref error => format!("{error}. Trying again"),
                    });
                }
                tokio::time::sleep(pause.after(&error)).await;
                continue;
            }
        };
        pause.reset();
        let Some(last) = updates.iter().map(|(number, _)| *number).max() else {
            continue;
        };
        let received = gateway.state().received(last);
        if let Err(error) = received {
            // Acting now could repeat the messages after a restart.
            bot.log(&format!("cannot write telegram/state.json: {error}"));
            tokio::time::sleep(FLUSH).await;
            continue;
        }
        for (_, update) in updates {
            if let Some((scope, message)) = update.and_then(|update| admit(update, allowed, &me)) {
                chats.deliver(scope, message);
            }
        }
    }
}

/// The one gate for everything from Telegram. A stranger gets no reaction.
fn admit(update: Update, allowed: &BTreeSet<i64>, me: &User) -> Option<(Scope, Inbound)> {
    if let Some(press) = update.callback_query {
        if !allowed.contains(&press.from.id) {
            return None;
        }
        let scope = Scope::of(press.message.as_ref()?)?;
        let data = press.data?;
        let (answer, token) = data.split_once(':')?;
        let allow = match answer {
            "a" => true,
            "d" => false,
            _ => return None,
        };
        let (id, token) = (press.id, token.into());
        return Some((scope, Inbound::Press { id, token, allow }));
    }
    let message = update.message?;
    if !allowed.contains(&message.from.as_ref()?.id) {
        return None;
    }
    let scope = Scope::of(&message)?;
    let text = route::addressed(&message, scope, me)?;
    if message.has_media() {
        return Some((scope, Inbound::Media));
    }
    (!text.is_empty()).then_some((scope, Inbound::Text(text)))
}

struct Chats {
    gateway: Arc<Gateway>,
    open: HashMap<Scope, UnboundedSender<Inbound>>,
    workers: JoinSet<()>,
}

impl Chats {
    fn deliver(&mut self, scope: Scope, message: Inbound) {
        let mut message = Some(message);
        if let Some(worker) = self.open.get(&scope) {
            message = message.and_then(|message| worker.send(message).err().map(|lost| lost.0));
        }
        // The first message, or the worker failed.
        if let Some(message) = message {
            let (inbox, inbound) = unbounded_channel();
            let _ = inbox.send(message);
            self.open.insert(scope, inbox);
            self.workers
                .spawn(chat::run(self.gateway.clone(), scope, inbound));
        }
        while self.workers.try_join_next().is_some() {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(args: &[&str], allow: Option<&str>) -> Result<Options, Failure> {
        let args: Vec<_> = args.iter().map(ToString::to_string).collect();
        options(&args, allow.map(Into::into))
    }

    #[test]
    fn nobody_is_allowed_by_default() {
        for allow in [None, Some(""), Some(" , ")] {
            let Err(Failure(exit, cause)) = read(&[], allow) else {
                panic!("started without an allowed user");
            };
            assert_eq!(exit, Exit::Config);
            assert!(cause.contains("--allow-user") && cause.contains(ALLOW));
        }
        for wrong in ["@jo", "0", "-5", "1,x", "1.5"] {
            assert!(read(&["--allow-user", wrong], None).is_err());
            assert!(read(&[], Some(wrong)).is_err());
        }
    }

    #[test]
    fn users_come_from_the_flag_or_the_environment() {
        let ids = |options: Options| options.allowed.into_iter().collect::<Vec<_>>();
        assert_eq!(ids(read(&[], Some("3, 4")).unwrap()), [3, 4]);
        let flags = ["--allow-user", "1,2", "--allow-user", "5"];
        assert_eq!(ids(read(&flags, Some("3")).unwrap()), [1, 2, 5]);
        let options = read(&["--idle-minutes", "0"], Some("3")).unwrap();
        assert_eq!(
            (options.idle, options.base.as_str()),
            (Duration::ZERO, api::HOST)
        );
        for args in [
            &["--allow-user"][..],
            &["--idle-minutes", "x"],
            &["--x", "1"],
            &["x"],
        ] {
            assert!(read(args, Some("3")).is_err());
        }
    }

    #[test]
    fn strangers_and_other_buttons_are_dropped() {
        let me = User {
            id: 9,
            username: "plum_bot".into(),
        };
        let admitted = |update: Value| {
            let update = serde_json::from_value(update).unwrap();
            admit(update, &BTreeSet::from([5]), &me).is_some()
        };
        let chat = json!({"id": 5, "type": "private"});
        let message = |from: Value| json!({"message": {"chat": chat, "from": from, "text": "hi"}});
        assert!(admitted(message(json!({"id": 5}))));
        assert!(!admitted(message(json!({"id": 6}))));
        assert!(!admitted(message(Value::Null)));
        let press = |from: i64, data: &str| {
            json!({"callback_query": {"id": "1", "from": {"id": from}, "data": data,
                "message": {"chat": chat}}})
        };
        assert!(admitted(press(5, "a:0")));
        assert!(!admitted(press(6, "a:0")));
        assert!(!admitted(press(5, "x:0")));
        assert!(!admitted(
            json!({"edited_message": {"chat": chat, "from": {"id": 5}, "text": "hi"}})
        ));
    }
}
