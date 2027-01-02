// SPDX-License-Identifier: AGPL-3.0-only
//! Every slash command of the full screen. The menu, the help and the
//! dispatcher read this one table, so none of them can name a command that
//! does nothing.
use crate::{sessions::Recent, transcript::Entry};
use psys::protocol::SkillView;
use psys_model::Provider;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    Always,
    Idle,
    Running,
}

#[derive(Debug)]
pub struct Command {
    pub name: &'static str,
    /// Other names for the same thing. The menu shows one only once it is typed.
    pub also: &'static [&'static str],
    /// In brackets when the command also works alone.
    pub hint: &'static str,
    pub about: &'static str,
    pub when: When,
}

impl Command {
    pub fn needs_text(&self) -> bool {
        !self.hint.is_empty() && !self.hint.starts_with('[')
    }

    pub fn available(&self, running: bool) -> bool {
        match self.when {
            When::Always => true,
            When::Idle => !running,
            When::Running => running,
        }
    }
}

const fn command(
    name: &'static str,
    hint: &'static str,
    about: &'static str,
    when: When,
) -> Command {
    Command {
        name,
        also: &[],
        hint,
        about,
        when,
    }
}

const fn also(command: Command, also: &'static [&'static str]) -> Command {
    Command { also, ..command }
}

use When::{Always, Idle, Running};

/// The menu lists them in this order, so the first group is what `/` shows
/// before anyone scrolls.
pub const GROUPS: &[(&str, &[Command])] = &[
    (
        "Start here",
        &[
            also(
                command("/dw", "[TEXT]", "Find out and explain", Idle),
                &["/dwsw", "/dwvs", "/fw", "/fwsw", "/fwvs"],
            ),
            also(
                command("/du", "[TEXT]", "Firm up a rough request", Idle),
                &["/dusw", "/duvs", "/fu", "/fusw", "/fuvs"],
            ),
            also(
                command("/dg", "[TEXT]", "Finish the agreed work", Idle),
                &["/dgsw", "/dgvs", "/fg", "/fgsw", "/fgvs"],
            ),
            also(
                command("/dc", "[TEXT]", "Fact-check a result", Idle),
                &["/dcsw", "/dcvs", "/fc", "/fcsw", "/fcvs"],
            ),
            also(
                command("/new", "", "Start a new conversation", Idle),
                &["/clear"],
            ),
            also(
                command("/resume", "[ID]", "Open an earlier conversation", Idle),
                &["/open"],
            ),
            command("/model", "[NAME]", "Choose the model and effort", Always),
            command("/effort", "[LEVEL]", "Choose how long it thinks", Always),
            command("/help", "", "Show every command and key", Always),
        ],
    ),
    (
        "Sessions",
        &[
            command("/sessions", "", "List recent conversations", Always),
            command("/fork", "[NEW_ID]", "Continue in a copy of this one", Idle),
            also(
                command("/exit", "", "Close Psyche", Idle),
                &["/quit", "/close"],
            ),
        ],
    ),
    (
        "Conversation",
        &[
            command("/status", "", "Show the session, model and state", Always),
            command("/stop", "", "Stop the work", Running),
            command("/interrupt", "TEXT", "Redirect it now, like Enter", Running),
            command("/follow", "TEXT", "Queue a message for afterwards", Running),
            command(
                "/copy",
                "[code]",
                "Copy the last answer, or its code",
                Always,
            ),
            command("/history", "", "List the messages with numbers", Always),
            command("/forget", "SEQ", "Withdraw a message by number", Always),
            command("/compact", "[NOTE]", "Summarize the earlier messages", Idle),
            command("/shorten", "TEXT", "Replace them with your summary", Idle),
            command("/cache", "", "Show how much input was cached", Always),
            command("/debug", "[off]", "Show the background engines", Always),
        ],
    ),
    (
        "Mode and skills",
        &[
            command("/plan", "[off]", "Only read and plan", Idle),
            command("/skills", "", "List the skills", Always),
            command("/skill", "[NAME [TEXT]]", "Give the model a skill", Idle),
            command("/map", "[ACTION]", "Show the design map", Always),
            command("/goal", "[ACTION]", "Show or move on a goal", Always),
        ],
    ),
    (
        "Accounts",
        &[
            command("/accounts", "[ACTION]", "Show sign-ins and keys", Always),
            command("/login", "PROVIDER [ACCOUNT]", "Sign in to one", Always),
            command("/logout", "PROVIDER [ACCOUNT]", "Sign out of one", Idle),
        ],
    ),
    (
        "Corrections and decisions",
        &[
            command("/rules", "", "List your corrections", Always),
            command("/rule", "RULE CHOICE", "Approve or withdraw one", Always),
            command("/correct", "SEQ KIND TEXT", "Save a correction", Always),
            command("/case", "TASK CASE", "Name the current case", Idle),
            command("/contacts", "[LEVEL]", "Choose who may write first", Always),
            command("/spaces", "", "Show what is watched or tried out", Always),
            command("/undecided", "[SEQ TEXT]", "List open decisions", Always),
            command("/decide", "ID CHOICE", "Settle an open decision", Always),
        ],
    ),
];

const KEYS: &[(&str, &str)] = &[
    ("Enter", "Send, or redirect the work that is going on"),
    ("Shift+Enter, Option+Enter, Ctrl+J", "New line"),
    (
        "Ctrl+C",
        "Copy what is selected. Otherwise stop the work, close a menu or clear the input. On an empty input, twice closes Psyche",
    ),
    ("Ctrl+D", "Close Psyche when nothing is running"),
    ("Ctrl+O", "Show or hide the steps of the work"),
    ("Alt+, / Alt+.", "Think less or more, for the next answers"),
    (
        "Up / Down",
        "Move between lines, then through earlier input",
    ),
    (
        "Ctrl+A / Ctrl+E",
        "Start or end of the line, like Cmd+Left and Cmd+Right",
    ),
    (
        "Option+Left / Option+Right",
        "One word back or on, like Alt+B and Alt+F",
    ),
    ("Ctrl+U / Ctrl+K", "Delete to the start or end of the line"),
    (
        "Ctrl+W / Alt+D",
        "Delete the word before or after, like Option+Backspace and Option+Delete",
    ),
    (
        "Shift with an arrow",
        "Select text in the input. Cmd+A selects all of it",
    ),
    ("Ctrl+Z, Ctrl+_", "Undo in the input, like Cmd+Z"),
    ("Page Up / Page Down", "Scroll"),
    ("End", "On an empty input, jump to the latest message"),
    ("Mouse wheel", "Scroll what is under the pointer"),
    ("Click the effort", "Choose another one"),
    ("Drag the divider", "Change the width of the board"),
    (
        "Drag over the conversation",
        "Select text. Letting go copies it, and Cmd+C copies it again",
    ),
    (
        "Shift+drag in Ghostty and Warp",
        "Let the terminal select instead. In iTerm2 hold Option, in Terminal.app Fn",
    ),
    ("F1 F2 F3", "Open a recent conversation on the start screen"),
    (
        "Tab",
        "Focus the changed files in a Git folder, from 140 columns",
    ),
];

fn all() -> impl Iterator<Item = &'static Command> {
    GROUPS.iter().flat_map(|(_, commands)| *commands)
}

pub fn find(name: &str) -> Option<&'static Command> {
    all().find(|c| c.name == name || c.also.contains(&name))
}

/// Whether the bare command opens a sheet to choose from.
pub fn opens_sheet(name: &str) -> bool {
    const SHEETS: [&str; 4] = ["/model", "/effort", "/resume", "/skill"];
    SHEETS.contains(&name)
}

pub fn help() -> Vec<Entry> {
    let mut rows = vec![Entry::Text(
        "Type / to choose a command. Page Down shows the rest of this list.".into(),
    )];
    for (title, commands) in GROUPS {
        rows.push(Entry::Title((*title).into()));
        for c in *commands {
            let names = [c.name].into_iter().chain(c.also.iter().copied());
            let names = names.collect::<Vec<_>>().join(", ");
            let key = format!("{names} {}", c.hint).trim_end().to_owned();
            rows.push(Entry::Pair(key, c.about.into()));
        }
    }
    rows.push(Entry::Title("Keys".into()));
    let keys = KEYS.iter();
    rows.extend(keys.map(|(key, about)| Entry::Pair((*key).into(), (*about).into())));
    rows
}

/// A command one slip away from `word`: a letter missing, added, wrong or
/// swapped with its neighbor.
pub fn near(word: &str) -> Option<&'static str> {
    all()
        .flat_map(|c| [c.name].into_iter().chain(c.also.iter().copied()))
        .filter(|name| name.len() > 4)
        .find(|name| one_slip(name.as_bytes(), word.as_bytes()))
}

fn one_slip(a: &[u8], b: &[u8]) -> bool {
    let start = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[start..], &b[start..]);
    match (a, b) {
        ([], []) => false,
        ([x, y, rest @ ..], [p, q, more @ ..]) if x == q && y == p && rest == more => true,
        _ => {
            let skip = |s: &[u8]| s.get(1..).unwrap_or_default().to_vec();
            skip(a) == b || a == skip(b) || (a.len() == b.len() && skip(a) == skip(b))
        }
    }
}

/// One row of the menu.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    /// What the composer holds after choosing it.
    pub fill: String,
    pub label: String,
    pub hint: String,
    pub about: String,
    /// It takes an argument, so choosing it leaves room to type one.
    pub more: bool,
    /// It means nothing without that argument.
    pub needs: bool,
}

/// What the menu shows for the text in the composer.
#[derive(Debug, Default, PartialEq)]
pub struct Choices {
    pub rows: Vec<Choice>,
    /// Enter takes the first row before anyone moves the selection.
    pub picks: bool,
    /// It stands inside a message. Enter sends the message unless someone chose a
    /// row, and a command takes nothing but its own name out of the text.
    pub inline: bool,
    /// Only a reminder of how to write the command. Nothing to choose.
    pub usage: bool,
}

pub struct Known<'a> {
    pub running: bool,
    pub sessions: &'a [Recent],
    /// The open session, which nobody can switch to.
    pub current: &'a str,
    pub skills: &'a [SkillView],
}

pub fn choices(text: &str, known: &Known) -> Choices {
    if !text.starts_with('/') || text.contains('\n') {
        return Choices::default();
    }
    match text.split_once(' ') {
        None => names(text, known.running),
        Some((name, typed)) => arguments(name, typed, known),
    }
}

/// The commands that make sense while a message is being written. None of them
/// leaves the conversation or takes anything out of it.
const INLINE: [&str; 5] = ["/effort", "/model", "/compact", "/skill", "/copy"];

/// What the menu shows for a command name inside a message.
pub fn inline(typed: &str, running: bool) -> Choices {
    let commands = INLINE.iter().filter_map(|name| find(name));
    let commands = commands.filter(|c| c.available(running) && c.name.starts_with(typed));
    let rows = commands.map(|c| Choice {
        hint: String::new(),
        ..row(c, c.name)
    });
    Choices {
        rows: rows.collect(),
        inline: true,
        ..Choices::default()
    }
}

fn row(command: &Command, name: &str) -> Choice {
    Choice {
        fill: name.into(),
        label: name.into(),
        hint: command.hint.into(),
        about: command.about.into(),
        more: !command.hint.is_empty(),
        needs: command.needs_text(),
    }
}

fn names(typed: &str, running: bool) -> Choices {
    let mut rows: Vec<_> = all()
        .filter(|command| command.available(running))
        .filter_map(|command| {
            let mut names = [command.name]
                .into_iter()
                .chain(command.also.iter().copied());
            let exact = names.clone().find(|name| *name == typed);
            let name = exact.or_else(|| names.find(|name| name.starts_with(typed)))?;
            Some(row(command, name))
        })
        .collect();
    // `/skill` must not lead to `/skills`.
    rows.sort_by_key(|row| row.fill != typed);
    Choices {
        rows,
        picks: true,
        ..Choices::default()
    }
}

fn about(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "Claude through its own client",
        Provider::ChatGpt => "ChatGPT directly",
        Provider::Codex => "ChatGPT through the Codex client",
        Provider::Grok => "Grok through its own client",
        Provider::Antigravity => "Antigravity, from a terminal",
        Provider::GrokDirect => "Grok directly, with your own client ID",
    }
}

fn arguments(name: &str, typed: &str, known: &Known) -> Choices {
    let Some(command) = find(name).filter(|command| command.available(known.running)) else {
        return Choices::default();
    };
    if typed.contains(char::is_whitespace) || command.hint.is_empty() {
        return Choices::default();
    }
    let word = |value: &str, about: &str| Choice {
        fill: format!("{name} {value}"),
        label: value.into(),
        hint: String::new(),
        about: about.into(),
        more: false,
        needs: false,
    };
    let more = |value: &str, hint: &str, about: &str| Choice {
        hint: hint.into(),
        more: true,
        needs: true,
        ..word(value, about)
    };
    let starts = |choice: &Choice| choice.label.starts_with(typed);
    let exact = |id: &str| known.sessions.iter().any(|s| s.id == id && s.is(typed));
    let mut rows: Vec<Choice> = match command.name {
        "/resume" => {
            let sought = typed.to_lowercase();
            let sessions = known.sessions.iter();
            sessions
                .filter(|s| s.id != known.current)
                .filter(|s| {
                    s.is(typed)
                        || s.id.starts_with(typed)
                        || s.title().to_lowercase().contains(&sought)
                })
                .map(|s| Choice {
                    label: s.title().into(),
                    ..word(&s.id, &s.when_and_where())
                })
                .collect()
        }
        "/skill" => {
            let skills = known.skills.iter();
            let skills = skills.map(|s| word(&s.name, &s.about));
            skills.filter(starts).collect()
        }
        "/plan" => vec![word("off", "Return to ordinary permissions")],
        "/copy" => vec![word("code", "Only the last block of code")],
        "/debug" => vec![
            word("on", "Show the background engines"),
            word("off", "Hide the background engines"),
        ],
        "/effort" => [
            ("low", "Quick answers"),
            ("medium", "Balanced"),
            ("high", "Think longer"),
            ("xhigh", "Longer still, where the model allows it"),
            ("default", "Leave it to the model"),
        ]
        .map(|(value, about)| word(value, about))
        .into(),
        "/map" => vec![
            word("check", "Run every check"),
            more("brief", "ID", "Give one card to the model"),
            more("record", "DECISION", "Record a decision"),
        ],
        "/goal" => vec![
            more("open", "NAME CARD...", "Start a goal"),
            more("begin", "NAME STEP", "Start a step"),
            more("done", "NAME STEP [EVIDENCE]", "Prove a step"),
            more("skip", "NAME STEP REASON", "Leave a step out"),
            more("again", "NAME STEP", "Run a step once more"),
            more("accept", "NAME", "Close a goal that is proved"),
            more("close", "NAME [REASON]", "Give a goal up"),
        ],
        "/contacts" => [
            ("open", "Agents may write first"),
            ("notifications_off", "Keep them for later"),
            ("quiet", "No check-ins for now"),
            ("stopped", "No check-ins at all"),
        ]
        .map(|(value, about)| word(value, about))
        .into(),
        "/accounts" => vec![
            more("pin", "PROVIDER ACCOUNT", "Start new conversations on it"),
            more("unpin", "PROVIDER", "Pin none"),
            more("order", "PROVIDER [ACCOUNT...]", "Which come first"),
        ],
        "/login" | "/logout" => {
            let provider = |provider: Provider| Choice {
                hint: "[ACCOUNT]".into(),
                more: true,
                ..word(provider.name(), about(provider))
            };
            let mut rows: Vec<_> = Provider::ALL.map(provider).into();
            if command.name == "/logout" {
                rows.push(word("--all", "Every sign-in that Psyche keeps itself"));
            }
            rows
        }
        _ => vec![],
    };
    if command.name != "/resume" {
        rows.retain(starts);
    }
    if rows.is_empty() {
        return Choices {
            rows: vec![row(command, name)],
            usage: true,
            ..Choices::default()
        };
    }
    rows.sort_by_key(|row| {
        let value = &row.fill[name.len() + 1..];
        value != typed && !(command.name == "/resume" && exact(value))
    });
    Choices {
        rows,
        // `/plan ` alone turns planning on, and `/open ID` can name a new session.
        picks: match command.name {
            // A name, a number or an ID already says which one. Only the
            // command itself may look it up.
            "/resume" => {
                let number = !typed.is_empty() && typed.bytes().all(|b| b.is_ascii_digit());
                name == "/resume" && !number && !known.sessions.iter().any(|s| s.is(typed))
            }
            "/skill" => true,
            _ => !typed.is_empty(),
        },
        ..Choices::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_types::Door;

    fn labels(text: &str, running: bool) -> Vec<String> {
        let known = Known {
            running,
            sessions: &[],
            current: "",
            skills: &[],
        };
        let rows = choices(text, &known).rows.into_iter();
        rows.map(|row| row.label).collect()
    }

    #[test]
    fn typing_narrows_the_commands_and_the_state_decides_which_are_offered() {
        assert_eq!(labels("/e", false), ["/effort", "/exit"]);
        assert_eq!(labels("/re", false), ["/resume"]);
        assert_eq!(labels("/st", false), ["/status"]);
        assert_eq!(labels("/st", true), ["/status", "/stop"]);
        // Another name appears once somebody types it.
        assert_eq!(
            labels("/cl", false),
            ["/new", "/exit"].map(|n| match n {
                "/new" => "/clear",
                _ => "/close",
            })
        );
        assert_eq!(labels("/skill", false), ["/skill", "/skills"]);
        let idle = labels("/", false);
        let busy = labels("/", true);
        assert!(idle.contains(&"/new".into()) && !idle.contains(&"/stop".into()));
        assert!(busy.contains(&"/interrupt".into()) && !busy.contains(&"/new".into()));
        for text in ["", "hello", "/usr/bin", "/zzz", "/e\nx", " /e"] {
            assert!(labels(text, false).is_empty(), "{text}");
        }
    }

    #[test]
    fn a_slash_alone_shows_the_doors_and_common_commands_first() {
        let first = [
            "/dw", "/du", "/dg", "/dc", "/new", "/resume", "/model", "/effort", "/help",
        ];
        assert_eq!(labels("/", false)[..first.len()], first);
        // Work that is going on leaves out the ones that must wait.
        assert_eq!(labels("/", true)[..3], ["/model", "/effort", "/help"]);
        assert_eq!(labels("/dw", false), ["/dw"]);
        assert_eq!(labels("/dgs", false), ["/dgsw"]);
        // The old names work and appear once somebody types them.
        assert_eq!(labels("/fw", false), ["/fw"]);
        assert_eq!(labels("/fgs", false), ["/fgsw"]);
        assert_eq!(labels("/fcvs", false), ["/fcvs"]);
        assert_eq!(labels("/fcvs", true), [""; 0]);
    }

    #[test]
    fn arguments_complete_from_sessions_skills_and_fixed_words() {
        let session = |id: &str, about: &str| Recent {
            id: id.into(),
            about: Some(about.into()),
            ..Recent::default()
        };
        let skill = |name: &str| SkillView {
            name: name.into(),
            about: String::new(),
            project: false,
        };
        let known = Known {
            running: false,
            sessions: &[
                session("s10", "Fix the login"),
                session("s1", "Plum jam"),
                session("here", "Now"),
            ],
            current: "here",
            skills: &[skill("aim"), skill("tdd")],
        };
        let fills = |text: &str| -> Vec<String> {
            let rows = choices(text, &known).rows.into_iter();
            rows.map(|row| row.fill).collect()
        };
        assert_eq!(fills("/resume "), ["/resume s10", "/resume s1"]);
        assert_eq!(fills("/resume s1"), ["/resume s1", "/resume s10"]);
        assert_eq!(fills("/open plum"), ["/open s1"]);
        assert_eq!(fills("/skill t"), ["/skill tdd"]);
        assert_eq!(fills("/effort h"), ["/effort high"]);
        assert_eq!(
            fills("/login "),
            Provider::ALL.map(|p| format!("/login {}", p.name()))
        );
        assert_eq!(
            fills("/login c"),
            ["claude", "chatgpt", "codex"].map(|p| format!("/login {p}"))
        );
        assert_eq!(fills("/logout grok-d"), ["/logout grok-direct"]);
        assert_eq!(fills("/logout -"), ["/logout --all"]);
        assert_eq!(fills("/accounts p"), ["/accounts pin"]);
        assert!(choices("/resume ", &known).picks);
        // A bare Enter must not pick what nobody chose.
        for text in ["/plan ", "/effort ", "/open s1"] {
            assert!(!choices(text, &known).picks, "{text}");
        }
        let usage = choices("/model g", &known);
        assert!(usage.usage && usage.rows[0].hint == "[NAME]");
    }

    #[test]
    fn a_message_offers_only_commands_that_leave_it_alone() {
        let names = |typed: &str, running: bool| {
            let choices = inline(typed, running);
            assert!(choices.inline && !choices.picks && !choices.usage);
            let rows = choices.rows.into_iter();
            rows.map(|row| row.fill).collect::<Vec<_>>()
        };
        assert_eq!(names("/", false), INLINE);
        assert_eq!(names("/", true), ["/effort", "/model", "/copy"]);
        assert_eq!(names("/sk", false), ["/skill"]);
        for typed in ["/new", "/exit", "/forget", "/logout", "/f", "/stop"] {
            assert!(names(typed, false).is_empty(), "{typed}");
        }
    }

    #[test]
    fn a_slip_is_told_apart_from_another_word() {
        for word in ["/modle", "/modl", "/modell", "/mudel"] {
            assert_eq!(near(word), Some("/model"), "{word}");
        }
        for word in ["/planning", "/tmp", "/model", "/usr", "/home"] {
            assert_eq!(near(word), None, "{word}");
        }
    }

    #[test]
    fn every_command_reaches_the_dispatcher_by_one_name() {
        let mut names: Vec<_> = all()
            .flat_map(|c| [c.name].into_iter().chain(c.also.iter().copied()))
            .collect();
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count);
        for door in Door::ALL.into_iter().flat_map(|d| [d.name(), d.old_name()]) {
            for ending in ["", "sw", "vs"] {
                let name = format!("/{door}{ending}");
                assert!(find(&name).is_some(), "{name}");
                assert!(psys::lines::door(&name, 1).is_some(), "{name}");
            }
        }
    }
}
