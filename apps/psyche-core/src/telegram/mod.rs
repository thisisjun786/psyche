// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche telegram`: work with Psyche from Telegram.
//!
//! One loop asks Telegram for updates and never waits for anything else. Each
//! chat or topic has a worker with its own session and `psyche rpc` process,
//! and an outbox that respects Telegram's limits.
mod chat;
mod core;
mod files;
mod outbox;
mod promises;

use crate::{cli::Exit, config, program::Failure, protocol::Speaker, signals::Stops, voice::Voice};
use api::{Backoff, Bot, Error, Update, User};
use chat::{Inbound, Sent};
use promises::Courier;
use psys_channel_telegram::{api, channel, route, state, text};
use psys_model::keychain::{Entry, KeychainError};
use psys_types::Owner;
use route::Scope;
use serde_json::{Value, json};
use state::State;
pub(crate) use state::{Standing, standing};
use std::{
    collections::{BTreeSet, HashMap},
    io,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::{
    sync::{
        Notify,
        mpsc::{UnboundedSender, unbounded_channel},
        watch,
    },
    task::JoinSet,
    time::timeout,
};

pub(crate) const TOKEN: &str = "PSYCHE_TELEGRAM_TOKEN";
const ALLOW: &str = "PSYCHE_TELEGRAM_ALLOW";
/// The entry that `psyche key set telegram` writes.
pub(crate) const ACCOUNT: &str = "telegram";
/// How long the last messages may take when the gateway stops.
const FLUSH: Duration = Duration::from_secs(5);
/// How long a start waits for the records of earlier reports.
const SETTLE: Duration = Duration::from_secs(10);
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
    voice: Voice,
    state: Mutex<State>,
    program: PathBuf,
    /// Where new sessions work.
    folder: PathBuf,
    sessions: PathBuf,
    /// Files from Telegram on their way to a session.
    incoming: PathBuf,
    /// The path settings, resolved here because a session may work elsewhere.
    paths: Vec<(&'static str, PathBuf)>,
    /// A quiet session closes, so that another program can open it.
    idle: Duration,
    /// Telegram has accepted the bot.
    ready: Notify,
}

fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Gateway {
    fn complete(&self, id: i64) {
        if let Err(error) = self.state().complete(id) {
            self.bot
                .log(&format!("cannot finish Telegram update {id}: {error}"));
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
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
    let incoming = home.join("telegram/incoming");
    files::prepare(&incoming)?;
    let courier = promising()?;
    let voice = Voice::open(|name| std::env::var_os(name), |line| bot.log(line));
    let gateway = Gateway {
        voice,
        bot: Arc::new(bot),
        state: Mutex::new(state),
        program: std::env::current_exe()?,
        folder: std::env::current_dir()?,
        sessions: home.join("sessions"),
        incoming,
        paths: paths(home)?,
        idle: options.idle,
        ready: Notify::new(),
    };
    let runtime = tokio::runtime::Runtime::new()?;
    let ended = runtime.block_on(serve(Arc::new(gateway), &options.allowed, courier));
    runtime.shutdown_timeout(Duration::from_secs(1));
    ended
}

/// Whose promises this gateway keeps. `None` if its conversations make none.
fn promising() -> Result<Option<Owner>, Failure> {
    let product = crate::contexts::product()?;
    let engines = product.engines(None)?;
    let on = engines.iter().any(|name| name == "pieria")
        && product
            .switches(product.opens_spaces(None)?)?
            .contacts
            .is_some();
    Ok(on.then_some(product.owner))
}

async fn serve(
    gateway: Arc<Gateway>,
    allowed: &BTreeSet<i64>,
    owner: Option<Owner>,
) -> Result<Exit, Failure> {
    let mut signals = Stops::new()?;
    let chats = Arc::new(Mutex::new(Chats {
        gateway: gateway.clone(),
        allowed: allowed.clone(),
        me: None,
        open: HashMap::new(),
        workers: JoinSet::new(),
    }));
    let courier = owner.map(|owner| Courier::new(gateway.clone(), chats.clone(), owner));
    if let Some(courier) = &courier {
        tokio::select! {
            exit = signals.next() => return Ok(exit),
            done = timeout(SETTLE, courier.settle()) => if done.is_err() {
                gateway.bot.log("the records of promised reports are slow. Going on without them");
            },
        }
    }
    let (stop, stopped) = watch::channel(false);
    let reports = async {
        let Some(courier) = &courier else { return };
        let mut early = stopped.clone();
        tokio::select! {
            () = gateway.ready.notified() => courier.run(stopped).await,
            _ = early.wait_for(|stop| *stop) => {}
        }
    };
    let mut reports = std::pin::pin!(reports);
    let mut waiting = true;
    let mut polling = std::pin::pin!(poll(&gateway, &chats));
    let ended = loop {
        tokio::select! {
            exit = signals.next() => break Ok(exit),
            failure = &mut polling => break Err(failure),
            () = &mut reports, if waiting => waiting = false,
        }
    };
    let _ = stop.send(true);
    if waiting {
        // A report on its way still gets its receipt.
        let _ = timeout(FLUSH, reports).await;
    }
    // Closing their inboxes stops the workers and their processes.
    let mut workers = {
        let mut chats = lock(&chats);
        chats.open.clear();
        std::mem::take(&mut chats.workers)
    };
    tokio::select! {
        () = async { while workers.join_next().await.is_some() {} } => {}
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
async fn poll(gateway: &Gateway, chats: &Mutex<Chats>) -> Failure {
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
    let users = {
        let mut chats = lock(chats);
        chats.me = Some(me.clone());
        let waiting = gateway.state().waiting();
        chats.dispatch(waiting);
        chats.allowed.len()
    };
    gateway.ready.notify_one();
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
        users,
        gateway.folder.display()
    ));

    pause.reset();
    loop {
        let offset = gateway.state().offset();
        let response = bot.update_batch(offset).await;
        // A worker may have exited even if this poll returned no new messages.
        lock(chats).recover();
        let updates = match response {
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
        let received = lock(chats).receive(updates);
        if let Err(error) = received {
            // Neither dispatch nor acknowledge a batch we could lose.
            bot.log(&format!("cannot write telegram/state.json: {error}"));
            tokio::time::sleep(FLUSH).await;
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
    let speaker = speaker(&message, allowed);
    let text = route::addressed(&message, scope, me);
    if let Some(file) = message.file() {
        // Only one picture of an album has the words that name the bot.
        let album = message.media_group_id;
        let voice = message.voice.is_some();
        return (text.is_some() || album.is_some()).then(|| {
            let sent = Sent {
                file,
                addressed: text.is_some(),
                text: text.unwrap_or_default(),
                album,
                voice,
                speaker,
            };
            (scope, Inbound::File(sent))
        });
    }
    let text = text?;
    if message.sticker.is_some() {
        return Some((scope, Inbound::Sticker));
    }
    // Somebody else's words are there to be read. They never steer the gateway.
    let command = match foreign(&message) {
        Some(_) => route::Command::Say(text),
        None => route::Command::read(&text),
    };
    let empty = matches!(&command, route::Command::Say(text) if text.is_empty());
    (!empty).then_some((scope, Inbound::Text(command, speaker)))
}

/// Who first wrote a forwarded message, unless its sender did.
fn foreign(message: &api::Message) -> Option<(String, Option<i64>)> {
    let own = message.from.as_ref().map(|from| from.id);
    message
        .forwarded()
        .filter(|(_, id)| id.is_none() || *id != own)
}

/// Who wrote this. Where a single account may use the bot it is the owner's, and
/// a private chat needs no name. Among several nobody here can tell, so each one
/// is named everywhere and nobody's words pass for the owner's.
/// A forwarded message belongs to whoever wrote it first, in every chat.
fn speaker(message: &api::Message, allowed: &BTreeSet<i64>) -> Option<Speaker> {
    if let Some((name, id)) = foreign(message) {
        let name = match name.trim() {
            "" => "Somebody",
            name => name,
        };
        return Some(Speaker {
            name: format!("{name}, forwarded"),
            id: id.map_or_else(|| "hidden account".into(), |id| id.to_string()),
            owner: false,
        });
    }
    if message.chat.kind == "private" && allowed.len() == 1 {
        return None;
    }
    let from = message.from.as_ref()?;
    Some(Speaker {
        name: from.name(),
        id: from.id.to_string(),
        owner: allowed.len() == 1,
    })
}

struct Chats {
    gateway: Arc<Gateway>,
    allowed: BTreeSet<i64>,
    me: Option<User>,
    open: HashMap<Scope, UnboundedSender<(Option<i64>, Inbound)>>,
    workers: JoinSet<()>,
}

impl Chats {
    fn receive(&mut self, updates: Vec<Value>) -> io::Result<()> {
        let batch = self.gateway.state().received(updates)?;
        self.dispatch(batch);
        Ok(())
    }

    fn admitted(&self, raw: Value) -> Option<(Scope, Inbound)> {
        admit(
            serde_json::from_value(raw).ok()?,
            &self.allowed,
            self.me.as_ref()?,
        )
    }

    fn dispatch(&mut self, batch: Vec<(i64, Value)>) {
        for (id, raw) in batch {
            if let Some((scope, message)) = self.admitted(raw) {
                self.deliver(scope, Some(id), message);
            } else {
                self.gateway.complete(id);
            }
        }
    }

    fn recover(&mut self) {
        let closed: Vec<_> = self
            .open
            .iter()
            .filter_map(|(&scope, worker)| worker.is_closed().then_some(scope))
            .collect();
        for scope in closed {
            self.open_worker(scope, None);
        }
        while self.workers.try_join_next().is_some() {}
    }

    fn deliver(&mut self, scope: Scope, id: Option<i64>, message: Inbound) {
        let entry = match self.open.get(&scope) {
            Some(worker) => match worker.send((id, message)) {
                Ok(()) => return,
                Err(lost) => lost.0,
            },
            None => (id, message),
        };
        self.open_worker(scope, Some(entry));
    }

    fn open_worker(&mut self, scope: Scope, next: Option<(Option<i64>, Inbound)>) {
        let (inbox, inbound) = unbounded_channel();
        if self.open.contains_key(&scope) {
            // Restore only earlier messages owned by the failed worker. The
            // remainder of this same batch is still being dispatched in order.
            let before = next.as_ref().and_then(|(id, _)| *id);
            let waiting = self.gateway.state().waiting();
            for (id, raw) in waiting {
                if before.is_some_and(|limit| id >= limit) {
                    break;
                }
                if let Some((target, message)) = self.admitted(raw)
                    && target == scope
                {
                    let _ = inbox.send((Some(id), message));
                }
            }
        }
        if let Some(entry) = next {
            let _ = inbox.send(entry);
        }
        self.open.insert(scope, inbox);
        self.workers
            .spawn(chat::run(self.gateway.clone(), scope, inbound));
    }
}

#[cfg(test)]
fn test_gateway(folder: PathBuf, state: State) -> Arc<Gateway> {
    Arc::new(Gateway {
        bot: Arc::new(Bot::new("http://127.0.0.1:0", "12345:test-only_KEY").unwrap()),
        voice: crate::voice::Voice::open(|_| None, |_| {}),
        state: Mutex::new(state),
        program: PathBuf::new(),
        folder: folder.clone(),
        sessions: folder.join("sessions"),
        incoming: folder.join("incoming"),
        paths: vec![],
        idle: Duration::from_secs(600),
        ready: tokio::sync::Notify::new(),
    })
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

    #[tokio::test(start_paused = true)]
    async fn replacing_a_worker_recovers_only_its_unstarted_messages() {
        let root = tempfile::tempdir().unwrap();
        let mut state = State::open(root.path()).unwrap();
        let update = |id, chat, text| {
            json!({"update_id":id,"message":{
                "chat":{"id":chat,"type":"private"},"from":{"id":5},"text":text
            }})
        };
        state
            .received(vec![
                update(40, 5, "/help"),
                update(41, 5, "/sethome"),
                update(42, 7, "/sethome"),
                update(43, 5, "/help"),
            ])
            .unwrap();
        assert!(state.start(40, &[]).unwrap());
        let gateway = test_gateway(root.path().into(), state);
        let scope = Scope::Private(5);
        let (closed, receiver) = unbounded_channel();
        drop(receiver);
        let mut chats = Chats {
            gateway: gateway.clone(),
            allowed: BTreeSet::from([5]),
            me: Some(User {
                first_name: String::new(),
                last_name: String::new(),
                id: 9,
                username: "plum_bot".into(),
            }),
            open: HashMap::from([(scope, closed)]),
            workers: JoinSet::new(),
        };
        chats.deliver(scope, Some(43), Inbound::Text(route::Command::Help, None));
        chats.open.clear();
        chats.workers.join_next().await.unwrap().unwrap();
        let state = gateway.state();
        assert_eq!(state.home(), Some(scope));
        assert_eq!(
            state
                .waiting()
                .iter()
                .map(|(id, _)| *id)
                .collect::<Vec<_>>(),
            [42]
        );
    }

    #[test]
    fn a_forwarded_message_keeps_who_wrote_it_and_is_never_the_owners() {
        let me = User {
            first_name: String::new(),
            last_name: String::new(),
            id: 9,
            username: "plum_bot".into(),
        };
        let heard = |chat: Value, extra: Value| {
            let mut message = json!({"chat": chat, "from": {"id": 5, "first_name": "Jo"},
                "text": "/stop I am allergic to nuts"});
            let fields = message.as_object_mut().unwrap();
            fields.extend(extra.as_object().unwrap().clone());
            let update = serde_json::from_value(json!({"message": message})).unwrap();
            match admit(update, &BTreeSet::from([5]), &me) {
                Some((_, Inbound::Text(command, speaker))) => (command, speaker),
                _ => panic!("not admitted"),
            }
        };
        let private = || json!({"id": 5, "type": "private"});
        let topic = json!({"id": -7, "type": "supergroup"});
        let in_topic = |mut extra: Value| {
            extra["message_thread_id"] = json!(3);
            extra["is_topic_message"] = json!(true);
            extra
        };
        let mina = json!({"id": 7, "first_name": "Mina"});
        let news = json!({"id": -100, "type": "channel", "title": "Plum News"});
        for (extra, label) in [
            (
                json!({"forward_origin": {"type": "user", "sender_user": mina}}),
                "Mina, forwarded (7)",
            ),
            (
                json!({"forward_origin": {"type": "hidden_user", "sender_user_name": "Ann"}}),
                "Ann, forwarded (hidden account)",
            ),
            (
                json!({"forward_origin": {"type": "channel", "chat": news, "message_id": 1}}),
                "Plum News, forwarded (-100)",
            ),
            (
                json!({"forward_origin": {"type": "chat", "sender_chat": news}}),
                "Plum News, forwarded (-100)",
            ),
            (
                json!({"forward_origin": {"type": "of a later version"}}),
                "Somebody, forwarded (hidden account)",
            ),
            (json!({"forward_from": mina}), "Mina, forwarded (7)"),
            (
                json!({"forward_from_chat": news}),
                "Plum News, forwarded (-100)",
            ),
            (
                json!({"forward_sender_name": "Ann"}),
                "Ann, forwarded (hidden account)",
            ),
        ] {
            for (chat, extra) in [(private(), extra.clone()), (topic.clone(), in_topic(extra))] {
                let (command, speaker) = heard(chat, extra);
                // It is something to read, so it stops nothing.
                let said = route::Command::Say("/stop I am allergic to nuts".into());
                assert_eq!(command, said);
                let speaker = psys_types::Speaker::from(speaker.expect(label));
                assert_eq!((speaker.label().as_str(), speaker.owner), (label, false));
            }
        }
        // What the owner wrote stays the owner's, also when it comes back.
        let own = json!({"forward_origin": {"type": "user", "sender_user": {"id": 5}}});
        for extra in [json!({}), own] {
            let (command, speaker) = heard(private(), extra.clone());
            assert_eq!((command, speaker), (route::Command::Stop, None));
            let (_, speaker) = heard(topic.clone(), in_topic(extra));
            assert!(speaker.is_some_and(|by| by.owner && by.name == "Jo"));
        }
    }

    #[test]
    fn a_private_chat_names_its_person_once_several_may_use_the_bot() {
        let me = User {
            first_name: String::new(),
            last_name: String::new(),
            id: 9,
            username: "plum_bot".into(),
        };
        let heard = |id: i64, allowed: &[i64], file: bool| {
            let mut message = json!({"chat": {"id": id, "type": "private"},
                "from": {"id": id, "first_name": "Ann"}, "text": "I like pears."});
            if file {
                message["document"] = json!({"file_id": "a", "file_unique_id": "b"});
            }
            let update = serde_json::from_value(json!({"message": message})).unwrap();
            match admit(update, &allowed.iter().copied().collect(), &me) {
                Some((_, Inbound::Text(_, by))) if !file => by,
                Some((_, Inbound::File(sent))) if file => sent.speaker,
                _ => panic!("not admitted"),
            }
        };
        for file in [false, true] {
            assert_eq!(heard(5, &[5], file), None);
            for id in [5, 7] {
                let by = psys_types::Speaker::from(heard(id, &[5, 7], file).unwrap());
                assert_eq!((by.label(), by.owner), (format!("Ann ({id})"), false));
            }
        }
    }

    #[test]
    fn strangers_and_other_buttons_are_dropped() {
        let me = User {
            first_name: String::new(),
            last_name: String::new(),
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
