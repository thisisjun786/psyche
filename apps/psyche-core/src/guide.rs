// SPDX-License-Identifier: AGPL-3.0-only
//! The manual of this version, for `product_guide` and `psyche guide`. Every text
//! is the help of a command or a part of the README this program was built with.
use crate::{cli::Exit, program::Failure};
use psys_kit::guide::{Manual, Topic, section};
use std::{
    io::Write,
    sync::{Arc, LazyLock},
};

const README: &str = include_str!("../README.md");

/// A topic, its line in the contents, the help of a command and README titles.
type Source = (
    &'static str,
    &'static str,
    Option<&'static str>,
    &'static [&'static str],
);

#[rustfmt::skip]
const SOURCES: &[Source] = &[
    ("setup", "install, sign in and start",
        None, &["Psyche Core", "First conversation with the live runtime"]),
    ("sessions", "resume, fork, attach files, allow tools ahead",
        None, &["Sessions, files and grants"]),
    ("approvals", "what runs without a question, and sign-ins",
        None, &["What runs without a question", "Sign-ins from a conversation"]),
    ("approvals/sandbox", "delegated agents and the sandbox",
        None, &["Delegation and the sandbox"]),
    ("models", "choose a model, background work, context and output limits",
        None, &["Model settings", "Output limit"]),
    ("models/calls", "another model or provider for one kind of call",
        None, &["Settings for each kind of call"]),
    ("models/services", "OMP Pass, CoralBricks, external gateways",
        None, &["OMP Pass", "CoralBricks", "Known limit with Opus through an external gateway"]),
    ("memory", "what is remembered, looked up and deleted",
        None, &["Engines and memory", "Looking back", "Deleting messages", "Who is who"]),
    ("memory/corrections", "corrections and lasting rules",
        None, &["Corrections and contacts"]),
    ("memory/contacts", "promises, check-ins and quiet hours",
        None, &["When agents speak first"]),
    ("memory/feelings", "mood, closeness and open decisions",
        None, &["Mood, closeness and the agent's own tastes", "Open decisions"]),
    ("memory/storage", "PostgreSQL or files, and collecting for training",
        None, &["Engine storage", "Collecting for training"]),
    ("memory/withdrawal", "what /forget removes",
        None, &["What withdrawal covers", "When an answer claims a removal"]),
    ("memory/exclusions", "use a detail once without keeping it",
        None, &["Context and privacy", "Use a detail for one answer"]),
    ("skills", "skills, doors, plan mode and design maps",
        None, &["Use a reviewed skill", "Work from a design map"]),
    ("goals", "open a goal and close it with evidence",
        None, &["Open a goal"]),
    ("tools", "tool servers, mail, screens, browser, desktop, programs",
        None, &["External tool servers", "Accounts, screens, a browser and the desktop", "Programs that call tools"]),
    ("scenarios", "work that repeats without you",
        None, &["Work that repeats without you"]),
    ("tools/output", "why long tool output is shortened",
        None, &["Shorter tool output"]),
    ("products", "presets and products of your own",
        None, &["Choose a product", "What a `core` declaration does"]),
    ("products/rooms", "rooms, suppositions and links of a product",
        None, &["What a declared space does"]),
    ("products/spaces", "a space that watches documents",
        None, &["A space that watches your documents"]),
    ("telegram", "work from a phone, voice messages, promised reports",
        Some(crate::telegram::HELP), &["Work from Telegram", "Voice messages", "Promised reports"]),
    ("t3", "connect T3 Code",
        None, &["Connect T3 Code"]),
    ("fleet", "commands for work on several computers",
        Some(crate::fleet::HELP), &[]),
    ("fleet/setup", "attach a computer step by step, lend models and code",
        None, &["Work on several computers", "Let jobs use your model accounts", "Let jobs work on a repository"]),
    ("hub", "answer model calls of other computers",
        Some(crate::hub::HELP), &[]),
    ("git", "commands of the built-in Git server",
        Some(crate::git::HELP), &[]),
    ("git/setup", "the Git server step by step, and GitHub",
        None, &["Repositories on this computer"]),
    ("corpus", "commands for training files of what was collected",
        Some(crate::corpus::command::HELP), &[]),
    ("recovery", "back up and restore",
        None, &["Recover a PostgreSQL installation"]),
    ("recovery/update", "update and go back",
        None, &["Update and go back"]),
    ("recovery/sessions", "go on after a crash, and exit codes",
        None, &["Continuing after a forced end", "Exit codes"]),
    ("spaces", "open, look up, stop and forget spaces by talking",
        None, &["Spaces beside the conversation"]),
    ("world", "go on with a village from an earlier version",
        None, &["A village from an earlier version"]),
    ("world/clock", "move the world without a conversation",
        None, &["Moving the world without a conversation"]),
    ("world/advice", "ask the advisory room",
        None, &["Asking the advisory room"]),
];

/// The help of all commands is too long for one answer. Each part has its topic, its
/// line in the contents and the words it begins with.
#[rustfmt::skip]
const COMMANDS: &[(&str, &str, &str)] = &[
    ("commands", "every command of psyche", "Psyche Core\n"),
    ("commands/settings", "where things are kept, and PSYCHE_ settings",
        "Psyche keeps everything in"),
    ("commands/options", "options and input of chat, run and rpc", "OPTIONS for chat, run"),
    ("commands/more", "spaces, world, advise, directory, mail, scenario, doctor", "Spaces open by talking"),
    ("commands/run", "run without questions, forced ends, exit codes", "Run only:\n"),
];

fn commands() -> impl Iterator<Item = Topic> {
    let at = |words: &str| {
        let found = crate::cli::HELP.find(words);
        found.unwrap_or_else(|| panic!("the help of psyche has no {words:?}"))
    };
    COMMANDS
        .iter()
        .enumerate()
        .map(move |(n, &(name, about, words))| {
            let end = COMMANDS
                .get(n + 1)
                .map_or(crate::cli::HELP.len(), |next| at(next.2));
            Topic {
                name,
                about,
                text: crate::cli::HELP[at(words)..end].trim_end().to_owned(),
            }
        })
}

/// The manual of the running version.
///
/// # Panics
/// Never in a build that passed `tests/guide.rs`, which reads every title.
pub fn manual() -> Arc<Manual> {
    static MANUAL: LazyLock<Arc<Manual>> = LazyLock::new(|| {
        let topics = SOURCES.iter().map(|&(name, about, help, titles)| {
            let parts = titles
                .iter()
                .map(|title| section(README, title).unwrap_or_else(|why| panic!("{name}: {why}")));
            let parts: Vec<_> = help
                .map(|help| help.trim_end().to_owned())
                .into_iter()
                .chain(parts)
                .collect();
            Topic {
                name,
                about,
                text: parts.join("\n\n"),
            }
        });
        Arc::new(Manual {
            product: "Psyche",
            version: env!("CARGO_PKG_VERSION"),
            beyond: "This manual does not know the current state. In a conversation, \
                engine_status reads it.",
            topics: commands().chain(topics).collect(),
        })
    });
    MANUAL.clone()
}

/// Run `psyche guide [TOPIC]` or `psyche guide --search WORDS`.
///
/// # Errors
/// Fails for an unknown topic or if the text cannot be written.
pub fn execute(args: &[String], out: &mut impl Write) -> Result<Exit, Failure> {
    let usage = |why: String| Failure::new(Exit::Usage, why);
    let topic = match args {
        [_, search, words @ ..] if search == "--search" && !words.is_empty() => {
            write!(out, "{}", manual().search(&words.join(" ")))?;
            return Ok(Exit::Success);
        }
        [_] => None,
        [_, topic] => Some(topic.as_str()),
        _ => {
            return Err(usage(
                "use psyche guide [TOPIC] or psyche guide --search WORDS".into(),
            ));
        }
    };
    write!(out, "{}", manual().page(topic).map_err(usage)?)?;
    Ok(Exit::Success)
}
