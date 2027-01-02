// SPDX-License-Identifier: AGPL-3.0-only
//! Which conversation a message belongs to, and what it asks for.
use crate::{
    api::{Chat, Message, User},
    channel,
};
use psys_channel::Place;
use serde_json::{Value, json};

/// Telegram's menu of commands, also the text of `/help`.
pub const MENU: &[(&str, &str)] = &[
    ("new", "Start a new session"),
    ("stop", "Stop the current work"),
    ("resume", "Continue a session: /resume ID"),
    ("sessions", "List recent sessions"),
    ("status", "Show the session, folder, state and model"),
    (
        "compact",
        "Summarize the conversation so far: /compact NOTE",
    ),
    ("plan", "Only read and look things up. /plan off ends it"),
    ("skills", "List the skills you can ask for"),
    ("skill", "Give one skill to the model: /skill NAME"),
    ("follow", "Add work for afterwards: /follow TEXT"),
    ("interrupt", "Same as a plain message: /interrupt TEXT"),
    (
        "sethome",
        "Send reports promised outside Telegram to this chat",
    ),
    (
        "voice",
        "Answer with text or aloud: /voice text or /voice audio",
    ),
    ("help", "Show the commands"),
];

/// A private chat, a group or one topic of either.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    Private(i64),
    Group(i64),
    Topic(i64, i64),
}

impl Scope {
    pub fn of(message: &Message) -> Option<Self> {
        let Chat { id, kind, .. } = &message.chat;
        match (kind.as_str(), message.message_thread_id) {
            ("private" | "group" | "supergroup", Some(topic)) if message.is_topic_message => {
                Some(Self::Topic(*id, topic))
            }
            ("private", _) => Some(Self::Private(*id)),
            ("group" | "supergroup", _) => Some(Self::Group(*id)),
            // Posts to a broadcast list name no author.
            _ => None,
        }
    }

    /// The name in the state file.
    pub fn key(self) -> String {
        match self {
            Self::Private(chat) => format!("dm:{chat}"),
            Self::Group(chat) => format!("group:{chat}"),
            Self::Topic(chat, topic) => format!("topic:{chat}:{topic}"),
        }
    }

    /// Read [`Self::key`] back.
    pub fn named(key: &str) -> Option<Self> {
        let (kind, rest) = key.split_once(':')?;
        Some(match kind {
            "dm" => Self::Private(rest.parse().ok()?),
            "group" => Self::Group(rest.parse().ok()?),
            "topic" => {
                let (chat, topic) = rest.split_once(':')?;
                Self::Topic(chat.parse().ok()?, topic.parse().ok()?)
            }
            _ => return None,
        })
    }

    /// The arguments that send something here.
    pub fn place(self) -> Value {
        match self {
            Self::Private(chat) | Self::Group(chat) => json!({"chat_id": chat}),
            Self::Topic(chat, topic) => json!({"chat_id": chat, "message_thread_id": topic}),
        }
    }

    /// The same place in the shared messenger contract.
    pub fn address(self) -> Place {
        let (room, topic) = match self {
            Self::Private(chat) | Self::Group(chat) => (chat, None),
            Self::Topic(chat, topic) => (chat, Some(topic.to_string())),
        };
        Place {
            channel: channel::NAME.into(),
            room: room.to_string(),
            topic,
        }
    }
}

/// Split a leading `/command@bot`. A path such as `/etc/hosts` is not one.
fn leading_command(text: &str) -> Option<(&str, Option<&str>, &str)> {
    let end = text.find(char::is_whitespace).unwrap_or(text.len());
    let (word, rest) = text.split_at(end);
    let word = word.strip_prefix('/')?;
    let (name, bot) = match word.split_once('@') {
        Some((name, bot)) => (name, Some(bot)),
        None => (word, None),
    };
    let valid = (1..=32).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    valid.then_some((name, bot, rest))
}

/// Where the text names the bot as a whole word.
fn mention(text: &str, bot: &str) -> Option<std::ops::Range<usize>> {
    let wanted = format!("@{}", bot.to_ascii_lowercase());
    let lower = text.to_ascii_lowercase();
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    lower
        .match_indices(&wanted)
        .map(|(at, _)| at..at + wanted.len())
        .find(|at| {
            !bot.is_empty()
                && !lower[..at.start].ends_with(word)
                && !lower[at.end..].starts_with(word)
        })
}

/// The text meant for this bot, without its name. In a group someone has to
/// mention the bot, reply to it or name it in a command.
pub fn addressed(message: &Message, scope: Scope, bot: &User) -> Option<String> {
    let text = message.text.as_deref().or(message.caption.as_deref());
    let text = text.unwrap_or_default().trim();
    if let Some((name, Some(other), rest)) = leading_command(text) {
        return other
            .eq_ignore_ascii_case(&bot.username)
            .then(|| format!("/{name}{rest}"));
    }
    let named = mention(text, &bot.username);
    let replied = message.reply_to_message.as_ref().is_some_and(|earlier| {
        earlier.forum_topic_created.is_none()
            && earlier.from.as_ref().is_some_and(|from| from.id == bot.id)
    });
    if named.is_none() && !replied && matches!(scope, Scope::Group(_)) {
        return None;
    }
    Some(match named {
        Some(at) => format!(
            "{} {}",
            text[..at.start].trim_end(),
            text[at.end..].trim_start()
        )
        .trim()
        .to_owned(),
        None => text.to_owned(),
    })
}

/// What `/voice` asks for.
#[derive(Debug, PartialEq, Eq)]
pub enum Voice {
    Show,
    /// Say the answers of this chat aloud from now on, or write them.
    Aloud(bool),
    /// Say only the answer to this message aloud.
    Once(String),
    Unknown,
}

impl Voice {
    fn read(rest: &str) -> Self {
        match rest.to_lowercase().as_str() {
            "" => Self::Show,
            "text" | "off" | "글" => Self::Aloud(false),
            "audio" | "voice" | "on" | "음성" => Self::Aloud(true),
            // More likely a slip than a message.
            word if !word.contains(char::is_whitespace) => Self::Unknown,
            _ => Self::Once(rest.into()),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    New,
    Stop,
    Sessions,
    Resume(String),
    Status,
    SetHome,
    Voice(Voice),
    Help,
    /// A message. It redirects work that is going on.
    Say(String),
    /// A message for after the current work.
    Follow(String),
    /// A line that the terminal also understands.
    Line(String),
    Unknown,
}

impl Command {
    pub fn read(text: &str) -> Self {
        let Some((name, _, rest)) = leading_command(text) else {
            return Self::Say(text.into());
        };
        let name = name.to_ascii_lowercase();
        let rest = rest.trim();
        match name.as_str() {
            "new" | "clear" => Self::New,
            "stop" => Self::Stop,
            "sessions" => Self::Sessions,
            "resume" => Self::Resume(rest.into()),
            "status" => Self::Status,
            "sethome" => Self::SetHome,
            "voice" => Self::Voice(Voice::read(rest)),
            // Telegram sends /start when someone opens the bot.
            "help" | "start" => Self::Help,
            "interrupt" if !rest.is_empty() => Self::Say(rest.into()),
            "follow" if !rest.is_empty() => Self::Follow(rest.into()),
            // Buttons answer questions, and the gateway closes sessions itself.
            "yes" | "no" | "close" | "exit" | "quit" => Self::Unknown,
            _ => Self::Line(format!("/{name} {rest}").trim_end().into()),
        }
    }
}

pub fn help() -> String {
    let mut text = String::from(
        "Send a message to start work. While work runs, a message redirects it at once.\n",
    );
    for (name, about) in MENU {
        text += &format!("\n/{name} - {about}");
    }
    text + "\n\nThe doors /dw, /du, /dg and /dc work too, with or without text. Add sw for a swarm or vs for an arena, as in /dwsw."
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(value: Value) -> Message {
        serde_json::from_value(value).unwrap()
    }

    fn heard(value: Value) -> Option<String> {
        let bot = User {
            first_name: String::new(),
            last_name: String::new(),
            id: 9,
            username: "Plum_bot".into(),
        };
        let message = message(value);
        addressed(&message, Scope::of(&message)?, &bot)
    }

    #[test]
    fn chats_groups_and_topics_have_their_own_names() {
        let scope = |value| Scope::of(&message(value));
        let private = json!({"chat": {"id": 5, "type": "private"}});
        assert_eq!(scope(private).unwrap().key(), "dm:5");
        for scope in [Scope::Private(5), Scope::Group(-7), Scope::Topic(-7, 3)] {
            assert_eq!(Scope::named(&scope.key()), Some(scope));
        }
        for wrong in ["", "dm:", "dm:x", "topic:-7", "room:5"] {
            assert_eq!(Scope::named(wrong), None);
        }
        let topic = json!({"chat": {"id": -7, "type": "supergroup"},
            "message_thread_id": 3, "is_topic_message": true});
        let topic = scope(topic).unwrap();
        assert_eq!(topic.key(), "topic:-7:3");
        assert_eq!(
            topic.place(),
            json!({"chat_id": -7, "message_thread_id": 3})
        );
        // A thread of replies is no topic.
        let thread = json!({"chat": {"id": -7, "type": "supergroup"}, "message_thread_id": 3});
        assert_eq!(scope(thread).unwrap().key(), "group:-7");
        assert_eq!(scope(json!({"chat": {"id": 1, "type": "channel"}})), None);
    }

    #[test]
    fn a_group_message_must_address_the_bot() {
        let group = json!({"id": -7, "type": "group"});
        let say = |text: &str| heard(json!({"chat": group, "text": text}));
        assert_eq!(say("lunch?"), None);
        assert_eq!(say("/new"), None);
        assert_eq!(say("/new@other_bot"), None);
        assert_eq!(say("mail@plum_bot2 or a@plum_bot"), None);
        assert_eq!(say("/new@plum_bot").as_deref(), Some("/new"));
        assert_eq!(say("/skill@Plum_bot tdd").as_deref(), Some("/skill tdd"));
        assert_eq!(say("@plum_bot count jars").as_deref(), Some("count jars"));
        assert_eq!(say("자두 @Plum_bot 세 병").as_deref(), Some("자두 세 병"));
        let reply = json!({"chat": group, "text": "yes",
            "reply_to_message": {"chat": group, "from": {"id": 9}}});
        assert_eq!(heard(reply).as_deref(), Some("yes"));
    }

    #[test]
    fn private_chats_and_topics_need_no_mention() {
        let private = json!({"chat": {"id": 5, "type": "private"}, "text": "hello"});
        assert_eq!(heard(private).as_deref(), Some("hello"));
        let topic = |text: &str| {
            heard(
                json!({"chat": {"id": -7, "type": "supergroup"}, "text": text,
                "message_thread_id": 3, "is_topic_message": true}),
            )
        };
        assert_eq!(topic("hello").as_deref(), Some("hello"));
        assert_eq!(topic("/stop@other_bot"), None);
    }

    #[test]
    fn commands_are_read_and_paths_are_words() {
        for (text, command) in [
            ("/new", Command::New),
            ("/clear", Command::New),
            ("/STOP", Command::Stop),
            ("/resume  a-1 ", Command::Resume("a-1".into())),
            ("/start", Command::Help),
            ("/sethome", Command::SetHome),
            ("/voice", Command::Voice(Voice::Show)),
            ("/voice Audio", Command::Voice(Voice::Aloud(true))),
            ("/voice 글", Command::Voice(Voice::Aloud(false))),
            ("/voice audoi", Command::Voice(Voice::Unknown)),
            (
                "/voice how many?",
                Command::Voice(Voice::Once("how many?".into())),
            ),
            ("/interrupt a\nb", Command::Say("a\nb".into())),
            ("/follow then b", Command::Follow("then b".into())),
            ("/compact names", Command::Line("/compact names".into())),
            ("/dw why?\nslow", Command::Line("/dw why?\nslow".into())),
            ("/fw why?\nslow", Command::Line("/fw why?\nslow".into())),
            ("/fcvs both", Command::Line("/fcvs both".into())),
            ("/yes 1 2 3 4", Command::Unknown),
            (
                "/etc/hosts is odd",
                Command::Say("/etc/hosts is odd".into()),
            ),
            ("/ is full", Command::Say("/ is full".into())),
            ("run /new later", Command::Say("run /new later".into())),
        ] {
            assert_eq!(Command::read(text), command, "{text}");
        }
        for (name, _) in MENU {
            assert!(!matches!(
                Command::read(&format!("/{name} x")),
                Command::Unknown
            ));
        }
    }
}
