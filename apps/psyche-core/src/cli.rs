// SPDX-License-Identifier: AGPL-3.0-only
use std::{path::PathBuf, process::ExitCode};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum T3Protocol {
    Acp,
    Mcp,
}

pub const VERSION: &str = concat!("psyche ", env!("CARGO_PKG_VERSION"), "\n");

pub const HELP: &str = "\
Psyche Core
Usage:
  psyche                                Start a new conversation on the current folder in
                                       the full screen
  psyche chat [OPTIONS] [INPUT]         Start a new line-by-line conversation,
                                       optionally with an initial message
  psyche run [OPTIONS] [--jsonl] [--allow NAME[,NAME]] INPUT
                                       Run one instruction and exit
  psyche rpc [OPTIONS]                  Exchange JSON lines over stdin and stdout
  psyche t3 acp | psyche t3 mcp         Serve T3 Code over JSON-RPC on stdio
  psyche t3 review|patch TASK           Let the T3 Code of this Linux computer look at a
                                       copy of this folder or change it. See psyche t3 --help
  psyche telegram [--allow-user ID[,ID]] Work on the current folder from Telegram
  psyche sessions [--sessions DIR] [--jsonl]
                                       List sessions with numbers, IDs and names
  psyche resume [--sessions DIR] [SESSION]
                                       Continue a session (default: latest), in the full
                                       screen unless --sessions is given
  psyche fork [--sessions DIR] SESSION NEW_ID
                                       Copy a session to a fresh ID
  psyche cache [--sessions DIR] [[--session] ID] [--jsonl]
                                       Show cache use for one or all sessions
  psyche login claude|codex|grok|antigravity [ACCOUNT]
                                       Sign in with the official client on this computer
  psyche login chatgpt [ACCOUNT] [--device]
                                       Sign in with a browser here, or a code anywhere
  psyche login grok-direct [ACCOUNT] [--device]
                                       The same for Grok, with your own xAI client ID
  psyche logout PROVIDER [ACCOUNT]      Sign out of one subscription. key:NAME deletes a stored key
  psyche logout [PROVIDER] --all        Sign out of everything that Psyche keeps itself. The
                                       official clients keep their own sign-ins
  psyche accounts                       Show each subscription sign-in and its known limits
  psyche accounts pin PROVIDER ACCOUNT  Start new conversations on this account. unpin PROVIDER
                                       ends that
  psyche accounts order PROVIDER [ACCOUNT...]
                                       Choose which accounts come first, or none
  psyche key set|check|delete NAME      Keep a provider key in the system keychain. set reads
                                       it from the terminal or stdin. Nothing shows it
  psyche hub serve|token|revoke|status  Answer model calls of worker computers with the accounts
                                       of this one. See psyche hub --help
  psyche models fetch                   Download the local models that search memory by meaning
  psyche start | stop | status          Run the database and report when it is ready
  psyche migrate                        Bring the database up to this version
  psyche backup init|run|due|watch|list Manage registered PostgreSQL, Git and file backups
  psyche verify SET                     Check a backup and the withdrawal ledger
  psyche restore SET NEW_FOLDER         Restore to PSYCHE_TARGET_POSTGRES
  psyche restore inspect                Compare current and restored permissions and dates
  psyche restore confirm TOKEN          Close the review of those changes
  psyche update CANDIDATE SHA256        Back up, rehearse recovery, replace this executable or
                                       unpacked archive and migrate the database
  psyche rollback                       Go back to the version and data before the update
  psyche guide [TOPIC]                  Show how this version of Psyche works, or its topics.
                                       --search WORDS shows only the parts about them
  psyche -h, --help                     Show this help, also after a command
  psyche -V, --version                  Show the version

Keep repositories on this computer (psyche git --help tells more):
  psyche git create|clone|push|issue|pull|serve
                                       Issues, checked merges and a server for git,
                                       without any other host

Give work to other computers (psyche fleet --help tells more):
  psyche fleet serve|invite|nodes|assign|jobs|stop
                                       Attach computers and queue programs for them
  psyche worker join URL | psyche worker run
                                       Join a hub and work for it

Psyche keeps everything in the PostgreSQL database that it runs itself. Its programs
are those that PSYCHE_POSTGRES_PROGRAMS names, a folder postgres next to this program,
or a PostgreSQL 18 with pgvector installed by Homebrew or a Linux package. Without any
of them everything stays in files. Set PSYCHE_SEAT_POSTGRES to the address of a local
server to use that one instead, or PSYCHE_SEAT_STORAGE=file to keep a new folder in
files without a database.
Maintenance requires PSYCHE_RECOVERY. See the recovery guide in the Core README.
Live commands use a ChatGPT or Claude sign-in found on this computer. To choose
another model service, set ICARUS_BASE_URL and ICARUS_API_KEY. PSYCHE_GATEWAY=RIYA takes
the key from the keychain entry named by RIYA_ACCOUNT if ICARUS_API_KEY is unset. Or set
PSYCHE_GATEWAY=claude-subscription, chatgpt-subscription, codex-subscription
(ChatGPT through the official client), grok-subscription, grok-direct-subscription
or antigravity-subscription (the official agy client) for a subscription signed in here.
Signing in with a new ACCOUNT label adds it to the accounts Psyche remembers and
switches between. PSYCHE_SUBSCRIPTIONS replaces that list while it is set.
On a worker computer, PSYCHE_GATEWAY=hub sends model calls to the hub at ICARUS_BASE_URL
with the token in ICARUS_API_KEY.

Run and inspect a session:
  psyche run --model M --effort E --sessions DIR [--session NAME] TEXT
  psyche cache --sessions DIR --session NAME --jsonl
  NAME here is the same session ID in both commands.

Use --sessions DIR to select the session directory for all session operations.
The default is PSYCHE_HOME/sessions, with PSYCHE_HOME defaulting to $HOME/.psyche.
PSYCHE_PRESET selects a bundled agent: coding (default) or companion.
PSYCHE_PRODUCT selects a trusted product folder in place of both.
PSYCHE_APPROVALS=workspace (default) runs all work at once, also outside the folder, and
asks before a command wipes the computer, a home folder or a disk.
PSYCHE_APPROVALS=every asks before every write and command.
PSYCHE_AGENT selects an agent by file stem (default: first ID in sorted order).
PSYCHE_WORLD=off and PSYCHE_FEELINGS=off disable those features of a product.
PSYCHE_CODE_MODE=on lets the agent of a new session call its tools from a short program,
which gets no further permission. off disables that, also where a product turns it on.
PSYCHE_MODEL and PSYCHE_FORMAT select the model and request format at creation.

OPTIONS for chat, run and rpc:
  --model M                    Select the model
  --effort E                   Select reasoning effort
  --max-output N               Limit output tokens per answer, thinking included
                               (default: PSYCHE_MAX_OUTPUT or 32768)
  --session ID                 Open or create this ID (default: new session)
  --name NAME                  Set the session name
  --instructions TEXT          Replace the default instructions
  --append-instructions TEXT   Append instructions in order (repeatable)
  --skill NAME                 Request a Themis skill by name (repeatable)
  --mode default|plan          Set the session mode between turns (plan is read-only)
  --unconfined                 Run approved shell commands without the sandbox and
                               let file tools use any path. Approves nothing itself
  --interactive                Only for rpc, and only for a person at a screen. Send an
                               answer while it is written, and a session title

PIERIA is the kernel: Psyche Core fills its Core Slot, Icarus runs sessions and Daedalus
keeps the steps and evidence of a goal. A Plug adds behavior at a named Outlet.
MOIRAI is the agent engines: Lachesis supplies instructions, Atropos recalls
memories and Clotho runs the spaces beside a conversation: it follows your folder,
reviews questions, talks through what-ifs and tells stories.
GAIA is the foundation engines: Mnemosyne handles storage, Themis selects methods,
Rhea is the built-in model gateway, Theia sees and operates screens, Phoebe joins
several computers and Tethys carries messages in and out.

Optional engines for chat and run:
  --engines NAME[,NAME...]     Select from lachesis, atropos and clotho
                               (pieria, moirai and cradle still work)
                               Overrides PSYCHE_ENGINES (default: lachesis,atropos,
                               and clotho for the coding preset)
  --engines none               Disable all three optional engines

INPUT for chat and run combines these parts in command-line order:
  --file PATH                  Include file contents (repeatable). A PDF, picture
                               or recording goes along as a file if the model
                               can read it
  --stdin                      Include standard input once
  [--] TEXT                    Include one quoted argument. Use -- before a
                               leading dash and put that argument last.

  --world-at UNIX_MS           Start Clotho's clock at this time instead of now.
                               It runs on from there. No other engine sees it

Spaces open by talking. Ask the agent to follow this folder, to have several people
review something, to go through a what-if or to stop one. /spaces shows them in chat.

Move the world without a conversation (needs a village):
  psyche world tick [--sessions DIR] [--at UNIX_MS]
                               Live through the time since the last step, up to
                               now or the given time. Prints one JSON line
  psyche world meet VISITOR RESIDENT [--sessions DIR] [--at UNIX_MS]
                               Speak for VISITOR, a character marked outside, one
                               JSON line per turn over stdin and stdout

Ask the advisory room about real work. It proposes and decides nothing:
  psyche advise FILE [--sessions DIR]
                               Two or more members answer FILE alone, each from
                               their own evidence, and the evidence is compared.
                               PSYCHE_ADVISORY=off switches the room off
  psyche advise forget MATTER [--sessions DIR]
                               Withdraw a question and all advice made from it
  psyche advise pair FILE
                               Compare the room with one model at the same cost.
                               Prints one JSON line per case and then the totals

Read what a space that the product declares noted or advised:
  psyche space ID [--sessions DIR]
                               One JSON line per record. Questions for it stand in
                               spaces/ID.json in the home folder
  psyche space forget ID [MATTER] [--sessions DIR]
                               Withdraw a question and all that was made from it.
                               Without MATTER the whole space is over for good
  psyche space stop ID [MATTER] [--sessions DIR]
                               End one matter, or let the whole space rest. The
                               records stay, and nothing of it is told or used
  psyche space start ID [--sessions DIR]
                               Go on with a space that was stopped
  psyche space run [--once | --opened] [--folder DIR] [--sessions DIR]
                               Run the spaces that are always on without a
                               conversation, until stopped or with --once until
                               nothing is due. --opened runs those opened by
                               talking and ends with the last one

Say which accounts are one person, team, organization or other group:
  psyche directory [list] [--sessions DIR]
                               One JSON line per entry, then what an agent proposed
  psyche directory confirm N | decline N
                               Answer a proposal. Nothing is linked before that
  psyche directory add KIND NAME [ACCOUNT...]
                               Begin an entry, such as
                               add person Nia slack:U1 mail:nia@example.com
  psyche directory split N NAME ACCOUNT...
                               Give these accounts of entry N an entry of their own,
                               and take back what was concluded from the link

Keep messages, mail and screens that connections.json in the home folder names:
  psyche originals [status] [--sessions DIR]
                               One JSON line per account and device
  psyche originals collect     Read everything new once. A conversation does so
                               by itself while it is open
  psyche originals open NAME   Show an original, such as ingest:12/3 or capture:ID,
                               or those behind a memory, such as record:12
  psyche mail check            Sign in to the mail account that sends
  psyche mail send TO SUBJECT [--id NAME] [--again]
                               Send standard input. The same NAME never goes twice

Run what you made in a conversation to repeat without you:
  psyche scenario [list]       One JSON line per scenario
  psyche scenario start ID | start --run RUN
                               Run one now, or go on with a run that waits
  psyche scenario due | watch  Run what is due, once or again and again. A
                               conversation does so by itself while it is open

Look for models that do not answer and decisions that have waited too long:
  psyche doctor [--sessions DIR]
                               Warns if background work or decisions have no model
                               that can answer, and after 183 days about decisions
                               of this folder. It asks a gateway only for its list
                               of models. Changes nothing. A warning still exits 0

Rate the last answer of a conversation, if PostgreSQL keeps its records:
  psyche feedback good|bad [WORDS] [--session ID] [--sessions DIR]
                               The latest conversation unless --session names one.
                               Rating it again replaces the earlier rating

Take out what was collected for training, run it again or delete it:
  psyche corpus --help

Run only:
  --wait-engines               Wait for the selected engines before exiting
  --jsonl                      Stream events instead of printing the answer text
  --allow NAME[,NAME]          Allow listed tools this invocation. An unknown name
                               exits 2 before the model is asked
  --allow all                  Allow all tools this invocation and lift the sandbox.
                               Commands act with your full account access
Grants cover new acts and previously approved acts confirmed never started.
A change to a sign-in is never granted here. Use psyche login or logout.
Reading tools need no permission. Policy and plug restrictions still apply.
Run never prompts. It refuses acts that lack permission.

After a forced end, use psyche run --session ID TEXT with the same ID.
If another live process has the session open, run records nothing and exits 4.
An unfinished run keeps its recorded tools, instructions, model, effort and
output limit. A different --model, --effort or --max-output exits 2 while that
run is unfinished.
Run records TEXT first, then resumes. It uses the launch receipt to stop any
surviving shell and descendants before starting new work. It reads TEXT after
pending work settles, before the next model request. The same invocation waits
until the run ends and all input has been read.
Only a person can authorize repeating an act with an unknown outcome. Run
never retries it, even with --allow all. It tells the model, which continues.

Exit codes:
  0 success     1 failure         2 bad input     3 configuration error
  4 session error                 5 chat input ended with an open question
  6 refused act                   7 unknown act outcome     130 stopped
  143 confirmed stop after SIGTERM or a closed terminal
  A second signal forces exit 1
If several apply, the first of 1, 7, 6 wins. Run reports all problems on
stderr, naming refused tools and tools with unknown outcomes. A complete
answer still goes to stdout with exit code 6 or 7.

Use --jsonl with cache for one JSON object per attempt. A session filter
shows just that conversation. Omit it to include private engine calls.
Say 'Forget message 17' in this session. Without the number, such as in 'Forget what I
told you about my locker', the model finds the messages and deletes them.
Use /history in chat to choose an exact user message, then /forget SEQ.
In chat, /help lists the commands, such as /model [NAME], /effort [LEVEL], /compact [NOTE]
and /exit. In the full screen, type / to choose from every command.
Unless PSYCHE_ADAPTATION=off, chat accepts /case, /correct, /rules and /rule.
Unless PSYCHE_CONTACTS=off, /contacts shows or changes how agents may reach you.
With PSYCHE_DECISIONS=on, /undecided and /decide keep and settle open decisions.
RPC reserves stdin for protocol requests.
SESSION is an existing ID, name or list number.
New and forked IDs use 1 to 111 ASCII letters, digits, hyphens or underscores.
Existing IDs up to 128 bytes can still be opened.
Names may contain spaces but no controls or path separators.
";

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    T3(T3Protocol),
    Chat {
        options: Options,
        input: Vec<Input>,
    },
    Run {
        options: Options,
        input: Vec<Input>,
        jsonl: bool,
        /// No grants by default. "all" covers every tool for eligible acts.
        allow: Vec<String>,
    },
    Rpc {
        options: Options,
    },
    Sessions {
        sessions: Option<PathBuf>,
        jsonl: bool,
    },
    Resume {
        sessions: Option<PathBuf>,
        /// None selects the latest session. Resolve IDs, names and list numbers
        /// against the session index before using a result as a file name.
        selector: Option<String>,
    },
    Fork {
        sessions: Option<PathBuf>,
        session: String,
        new_id: String,
    },
    Cache {
        sessions: Option<PathBuf>,
        /// An omitted ID selects all sessions and is represented by "".
        session: String,
        jsonl: bool,
    },
    Help,
    Version,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Output tokens per answer, thinking included. Always positive.
    pub max_output: Option<u32>,
    pub engines: Option<String>,
    pub wait_engines: bool,
    /// Clotho's clock starts here instead of at the computer's time, in Unix milliseconds.
    pub world_at: Option<u64>,
    pub sessions: Option<PathBuf>,
    /// Open or create this ID, or generate a new ID if absent.
    pub session: Option<String>,
    pub name: Option<String>,
    pub instructions: Option<String>,
    pub append_instructions: Vec<String>,
    /// Number of preceding fixed additions, then the requested revision.
    /// Older journals interleaved these two kinds of instruction.
    pub skills: Vec<(usize, String)>,
    pub mode: Option<WorkMode>,
    /// Lift the sandbox without approving any action.
    pub unconfined: bool,
    /// A person follows a screen that can mark an unfinished answer and replace text.
    /// Nothing that forwards text elsewhere may ask for this.
    pub interactive: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkMode {
    Default,
    Plan,
}

/// Parts of the first user message, in command-line order.
#[derive(Debug, PartialEq, Eq)]
pub enum Input {
    Text(String),
    File(PathBuf),
    Stdin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Exit {
    Success = 0,
    Failed = 1,
    Usage = 2,
    Config = 3,
    Session = 4,
    /// Interactive input ended with an unanswered question.
    NeedsAnswer = 5,
    /// At least one tool action was refused during a run.
    Refused = 6,
    /// At least one tool action had an unknown outcome.
    Unknown = 7,
    Stopped = 130,
    Terminated = 143,
}

impl From<Exit> for ExitCode {
    fn from(exit: Exit) -> Self {
        Self::from(exit as u8)
    }
}

pub fn valid_session(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn session_id(value: String) -> Result<String, &'static str> {
    valid_session(&value)
        .then_some(value)
        .ok_or("expected a valid session ID")
}

fn session_name(s: String) -> Result<String, &'static str> {
    if s.trim().is_empty() || s.contains(char::is_control) || s.contains(['/', '\\']) {
        return Err("expected a nonblank session name without controls or path separators");
    }
    Ok(s)
}

const COMMANDS: [&str; 38] = [
    "guide",
    "chat",
    "run",
    "rpc",
    "t3",
    "telegram",
    "sessions",
    "resume",
    "fork",
    "cache",
    "login",
    "logout",
    "accounts",
    "key",
    "hub",
    "models",
    "start",
    "stop",
    "status",
    "migrate",
    "backup",
    "verify",
    "restore",
    "update",
    "rollback",
    "world",
    "advise",
    "doctor",
    "fleet",
    "worker",
    "space",
    "git",
    "directory",
    "originals",
    "mail",
    "feedback",
    "corpus",
    "scenario",
];

/// The help for a command line that asks for it. A person asks before anything
/// is set up, so answer this before reading settings.
pub fn help(args: &[String]) -> Option<&'static str> {
    let asks = |arg: &String| matches!(arg.as_str(), "-h" | "--help");
    let (command, rest) = args.split_first()?;
    if command == "telegram" {
        return rest.iter().any(asks).then_some(crate::telegram::HELP);
    }
    if command == "fleet" || command == "worker" {
        // What follows -- belongs to the program of a job.
        let mut own = rest.iter().take_while(|arg| *arg != "--");
        return (rest.is_empty() || own.any(asks)).then_some(crate::fleet::HELP);
    }
    #[cfg(target_os = "linux")]
    if command == "t3" && !matches!(rest, [action, ..] if action == "acp" || action == "mcp") {
        return rest
            .iter()
            .any(asks)
            .then_some(crate::t3_worker::command::HELP);
    }
    if command == "git" {
        let mut own = rest.iter().take_while(|arg| *arg != "--");
        return (rest.is_empty() || own.any(asks)).then_some(crate::git::HELP);
    }
    if command == "hub" {
        return rest.iter().any(asks).then_some(crate::hub::HELP);
    }
    if command == "corpus" {
        return (rest.is_empty() || rest.iter().any(asks)).then_some(crate::corpus::command::HELP);
    }
    let grouped = [
        "guide",
        "t3",
        "login",
        "logout",
        "accounts",
        "key",
        "models",
        "backup",
        "restore",
        "world",
        "advise",
        "space",
        "directory",
        "originals",
        "mail",
    ];
    let asked = match rest {
        [flag] => asks(flag),
        [action, flag] => {
            grouped.contains(&command.as_str()) && !action.starts_with('-') && asks(flag)
        }
        _ => false,
    };
    (asked && COMMANDS.contains(&command.as_str())).then_some(HELP)
}

/// Parse arguments after the executable name. Diagnostics never include input.
pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Command, &'static str> {
    let mut args = args.into_iter();
    let first = args.next();
    let command = match first.as_deref() {
        None | Some("chat") => return conversation(Mode::Chat, args),
        Some("run") => return conversation(Mode::Run, args),
        Some("t3") => Command::T3(match args.next().as_deref() {
            Some("acp") => T3Protocol::Acp,
            Some("mcp") => T3Protocol::Mcp,
            Some("review" | "patch" | "recover") => {
                return Err("T3 Code takes tasks only on Linux");
            }
            _ => return Err("expected t3 acp, mcp, review, patch or recover"),
        }),
        Some("rpc") => return conversation(Mode::Rpc, args),
        Some(action @ ("sessions" | "resume" | "fork" | "cache")) => {
            return session_command(action, args);
        }
        Some("-h" | "--help") => Command::Help,
        Some("-V" | "--version") => Command::Version,
        Some(flag) if flag.starts_with('-') => {
            return conversation(Mode::Chat, first.into_iter().chain(args));
        }
        _ => return Err("unknown command or option"),
    };
    if args.next().is_some() {
        return Err("unexpected extra argument");
    }
    Ok(command)
}

fn session_command(
    action: &str,
    mut args: impl Iterator<Item = String>,
) -> Result<Command, &'static str> {
    let mut sessions = None;
    let mut session = None;
    let mut new_id = None;
    let mut jsonl = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--sessions" if sessions.is_none() => {
                sessions = Some(option_value(args.next())?.into());
            }
            "--session" if action == "cache" && session.is_none() => {
                session = Some(option_value(args.next())?);
            }
            "--jsonl" if matches!(action, "cache" | "sessions") && !jsonl => jsonl = true,
            flag if flag.starts_with("--") => return Err("unexpected or repeated option"),
            _ if action != "sessions" && session.is_none() => session = Some(arg),
            _ if action == "fork" && new_id.is_none() => new_id = Some(arg),
            _ => return Err("unexpected extra argument"),
        }
    }
    match action {
        "sessions" => Ok(Command::Sessions { sessions, jsonl }),
        "resume" => Ok(Command::Resume {
            sessions,
            selector: session.map(session_name).transpose()?,
        }),
        "fork" => Ok(Command::Fork {
            sessions,
            session: session_name(session.ok_or("fork requires a source session")?)?,
            new_id: session_id(new_id.ok_or("fork requires a new ID")?)?,
        }),
        "cache" => Ok(Command::Cache {
            sessions,
            session: session.map(session_id).transpose()?.unwrap_or_default(),
            jsonl,
        }),
        _ => Err("unknown session command"),
    }
}

#[derive(PartialEq, Eq)]
enum Mode {
    Chat,
    Run,
    Rpc,
}

fn nonblank(value: Option<String>) -> Result<String, &'static str> {
    value
        .filter(|s| !s.trim().is_empty())
        .ok_or("expected a nonblank argument")
}

fn option_value(value: Option<String>) -> Result<String, &'static str> {
    nonblank(value.filter(|s| !s.starts_with("--") && !s.contains(char::is_control)))
}

/// Unix milliseconds. Later than the year 9999 is a mistake in the unit.
pub(crate) fn world_time(value: &str) -> Result<u64, &'static str> {
    value
        .parse()
        .ok()
        .filter(|at| *at < 253_402_300_800_000)
        .ok_or("expected a world time in Unix milliseconds")
}

fn skill_instructions(name: &str) -> Result<String, &'static str> {
    let product = crate::pieria::Product::load().map_err(
        |_| "cannot read the product whose packs hold the skill. Leave out --skill to see why",
    )?;
    let folder = std::env::current_dir().map_err(|_| "cannot read the working folder")?;
    crate::workflow::instructions(&product.methods(), &folder, name)
        .map_err(|_| "unknown or unavailable skill. Use /skills in a conversation to list them")
}

fn allowed_tools(value: &str) -> Result<Vec<String>, &'static str> {
    let mut seen = std::collections::HashSet::new();
    value
        .split(',')
        .map(|name| {
            if name.is_empty() || name.starts_with('-') || name.contains(char::is_whitespace) {
                return Err("expected a tool name in --allow");
            }
            if name == "all" && value != "all" {
                return Err("use --allow all without other names");
            }
            if !seen.insert(name) {
                return Err("duplicate tool in --allow");
            }
            Ok(name.to_owned())
        })
        .collect()
}

fn conversation(
    mode: Mode,
    mut args: impl Iterator<Item = String>,
) -> Result<Command, &'static str> {
    let mut options = Options::default();
    let mut input = Vec::new();
    let mut allow = Vec::new();
    let mut jsonl = false;
    let mut has_text = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--model" if options.model.is_none() => {
                options.model = Some(option_value(args.next())?);
            }
            "--effort" if options.effort.is_none() => {
                options.effort = Some(option_value(args.next())?);
            }
            "--max-output" if options.max_output.is_none() => {
                let limit = crate::calls::output_limit(&option_value(args.next())?)
                    .ok_or("expected a positive token count after --max-output")?;
                options.max_output = Some(limit);
            }
            "--engines" if mode != Mode::Rpc && options.engines.is_none() => {
                let list = option_value(args.next())?;
                crate::config::engine_names(&list)?;
                options.engines = Some(list);
            }
            "--wait-engines" if mode == Mode::Run && !options.wait_engines => {
                options.wait_engines = true;
            }
            "--world-at" if mode != Mode::Rpc && options.world_at.is_none() => {
                options.world_at = Some(world_time(&option_value(args.next())?)?);
            }
            "--sessions" if options.sessions.is_none() => {
                options.sessions = Some(option_value(args.next())?.into());
            }
            "--session" if options.session.is_none() => {
                options.session = Some(session_id(option_value(args.next())?)?);
            }
            "--name" if options.name.is_none() => {
                options.name = Some(session_name(nonblank(args.next())?)?);
            }
            "--instructions" if options.instructions.is_none() => {
                options.instructions = Some(nonblank(args.next())?);
            }
            "--append-instructions" => options.append_instructions.push(nonblank(args.next())?),
            "--skill" => {
                let name = option_value(args.next())?;
                options.skills.push((
                    options.append_instructions.len(),
                    skill_instructions(&name)?,
                ));
            }
            "--mode" if options.mode.is_none() => {
                options.mode = Some(match option_value(args.next())?.as_str() {
                    "plan" => WorkMode::Plan,
                    "default" => WorkMode::Default,
                    _ => return Err("expected default or plan"),
                });
            }
            "--interactive" if mode == Mode::Rpc && !options.interactive => {
                options.interactive = true;
            }
            "--unconfined" if !options.unconfined => options.unconfined = true,
            "--file" if mode != Mode::Rpc => {
                input.push(Input::File(nonblank(args.next())?.into()));
            }
            "--stdin" if mode != Mode::Rpc && !input.contains(&Input::Stdin) => {
                input.push(Input::Stdin);
            }
            "--jsonl" if mode == Mode::Run && !jsonl => jsonl = true,
            "--allow" if mode == Mode::Run && allow.is_empty() => {
                allow = allowed_tools(&option_value(args.next())?)?;
            }
            "--" if mode != Mode::Rpc && !has_text => {
                input.push(Input::Text(nonblank(args.next())?));
                if args.next().is_some() {
                    return Err("expected one argument after --");
                }
                break;
            }
            text if mode != Mode::Rpc && !has_text && !text.starts_with('-') => {
                input.push(Input::Text(nonblank(Some(arg))?));
                has_text = true;
            }
            _ => return Err("unexpected or repeated argument"),
        }
    }
    match mode {
        Mode::Chat => Ok(Command::Chat { options, input }),
        Mode::Run if input.is_empty() => Err("run requires TEXT, --file or --stdin"),
        Mode::Run => Ok(Command::Run {
            options,
            input,
            jsonl,
            allow,
        }),
        Mode::Rpc => Ok(Command::Rpc { options }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_words(words: &[&str]) -> Result<Command, &'static str> {
        parse(words.iter().copied().map(String::from))
    }

    #[test]
    fn unconfined_is_a_separate_choice_for_conversations() {
        for words in [&["chat"][..], &["run", "go"], &["rpc"]] {
            for flagged in [false, true] {
                let mut words = words.to_vec();
                if flagged {
                    words.insert(1, "--unconfined");
                }
                let options = match parse_words(&words).unwrap() {
                    Command::Chat { options, .. }
                    | Command::Run { options, .. }
                    | Command::Rpc { options, .. } => options,
                    other => panic!("{other:?}"),
                };
                assert_eq!(options.unconfined, flagged);
            }
        }
        assert!(parse_words(&["run", "--unconfined", "--unconfined", "go"]).is_err());
        assert!(parse_words(&["sessions", "--unconfined"]).is_err());
    }

    #[test]
    fn chat_sessions_resume_and_cache() {
        assert_eq!(
            parse_words(&[]),
            Ok(Command::Chat {
                options: Options::default(),
                input: vec![],
            })
        );
        assert_eq!(parse_words(&["chat"]), parse_words(&[]));
        assert_eq!(
            parse_words(&["sessions"]),
            Ok(Command::Sessions {
                sessions: None,
                jsonl: false
            })
        );
        assert_eq!(
            parse_words(&["resume"]),
            Ok(Command::Resume {
                sessions: None,
                selector: None,
            })
        );
        for selector in ["A-2_b", "Project notes", "1", "035"] {
            assert_eq!(
                parse_words(&["resume", selector]),
                Ok(Command::Resume {
                    sessions: None,
                    selector: Some(selector.into()),
                })
            );
        }
        assert_eq!(
            parse_words(&["fork", "Project notes", "next-1"]),
            Ok(Command::Fork {
                sessions: None,
                session: "Project notes".into(),
                new_id: "next-1".into(),
            })
        );
        assert_eq!(
            parse_words(&["cache"]),
            Ok(Command::Cache {
                sessions: None,
                session: String::new(),
                jsonl: false,
            })
        );
        assert_eq!(
            parse_words(&["cache", "A-2_b"]),
            Ok(Command::Cache {
                sessions: None,
                session: "A-2_b".into(),
                jsonl: false,
            })
        );
    }

    #[test]
    fn run_and_cache_share_an_explicit_directory_and_id() {
        for session in [None, Some("job-1")] {
            let mut words = vec!["run", "--model", "M", "--effort", "E", "--sessions", "DIR"];
            if let Some(id) = session {
                words.extend(["--session", id]);
            }
            words.push("TEXT");
            assert_eq!(
                parse_words(&words),
                Ok(Command::Run {
                    options: Options {
                        model: Some("M".into()),
                        effort: Some("E".into()),
                        sessions: Some("DIR".into()),
                        session: session.map(String::from),
                        ..Options::default()
                    },
                    input: vec![Input::Text("TEXT".into())],
                    jsonl: false,
                    allow: vec![],
                })
            );
        }
        assert_eq!(
            parse_words(&[
                "cache",
                "--sessions",
                "DIR",
                "--session",
                "job-1",
                "--jsonl"
            ]),
            Ok(Command::Cache {
                sessions: Some("DIR".into()),
                session: "job-1".into(),
                jsonl: true,
            })
        );
    }

    #[test]
    fn chat_and_rpc_accept_conversation_overrides() {
        let options = || Options {
            model: Some("M".into()),
            effort: Some("high".into()),
            max_output: Some(64_000),
            sessions: Some("my sessions".into()),
            ..Options::default()
        };
        let mut words = [
            "chat",
            "--model",
            "M",
            "--sessions",
            "my sessions",
            "--effort",
            "high",
            "--max-output",
            "64000",
        ];
        assert_eq!(
            parse_words(&words),
            Ok(Command::Chat {
                options: options(),
                input: vec![],
            })
        );
        words[0] = "rpc";
        assert_eq!(parse_words(&words), Ok(Command::Rpc { options: options() }));
    }

    #[test]
    fn session_commands_accept_a_directory_before_or_after_operands() {
        let sessions = Some(PathBuf::from("DIR"));
        assert_eq!(
            parse_words(&["sessions", "--sessions", "DIR"]),
            Ok(Command::Sessions {
                sessions: sessions.clone(),
                jsonl: false,
            })
        );
        assert_eq!(
            parse_words(&["resume", "--sessions", "DIR"]),
            Ok(Command::Resume {
                sessions: sessions.clone(),
                selector: None,
            })
        );
        assert_eq!(
            parse_words(&["resume", "2", "--sessions", "DIR"]),
            Ok(Command::Resume {
                sessions: sessions.clone(),
                selector: Some("2".into()),
            })
        );
        assert_eq!(
            parse_words(&["fork", "--sessions", "DIR", "old", "new"]),
            Ok(Command::Fork {
                sessions: sessions.clone(),
                session: "old".into(),
                new_id: "new".into(),
            })
        );
        assert_eq!(
            parse_words(&["cache", "old", "--jsonl", "--sessions", "DIR"]),
            Ok(Command::Cache {
                sessions,
                session: "old".into(),
                jsonl: true,
            })
        );
    }

    #[test]
    fn run_preserves_text_and_obeys_option_boundary() {
        let text = "  two words\n☃  ";
        assert_eq!(
            parse_words(&["run", text]),
            Ok(Command::Run {
                options: Options::default(),
                input: vec![Input::Text(text.into())],
                jsonl: false,
                allow: vec![],
            })
        );
        assert_eq!(
            parse_words(&["run", "--session", "s", "--", "--session"]),
            Ok(Command::Run {
                options: Options {
                    session: Some("s".into()),
                    ..Options::default()
                },
                input: vec![Input::Text("--session".into())],
                jsonl: false,
                allow: vec![],
            })
        );
    }

    #[test]
    fn chat_selects_engines_and_run_can_wait_for_them() {
        assert_eq!(
            parse_words(&["--engines", "none"]),
            Ok(Command::Chat {
                options: Options {
                    engines: Some("none".into()),
                    ..Options::default()
                },
                input: vec![],
            })
        );
        assert_eq!(
            parse_words(&["run", "--engines", "pieria,moirai", "--wait-engines", "go"]),
            Ok(Command::Run {
                options: Options {
                    engines: Some("pieria,moirai".into()),
                    wait_engines: true,
                    ..Options::default()
                },
                input: vec![Input::Text("go".into())],
                jsonl: false,
                allow: vec![],
            })
        );
    }

    #[test]
    fn run_accepts_one_explicit_tool_list_or_all() {
        for (value, names) in [
            ("write", vec!["write"]),
            ("write,edit", vec!["write", "edit"]),
            ("all", vec!["all"]),
        ] {
            assert_eq!(
                parse_words(&["run", "--allow", value, "--jsonl", "--stdin"]),
                Ok(Command::Run {
                    options: Options::default(),
                    input: vec![Input::Stdin],
                    jsonl: true,
                    allow: names.into_iter().map(String::from).collect(),
                })
            );
        }
    }

    #[test]
    fn malformed_tool_lists_are_rejected() {
        for value in [
            "",
            ",write",
            "write,",
            "write,,edit",
            "write, edit",
            "write, ",
            "write\n",
            "write,--jsonl",
            "write,edit,write",
            "all,edit",
            "write,all",
            "all,all",
        ] {
            assert!(parse_words(&["run", "--allow", value, "go"]).is_err());
        }
    }

    #[test]
    fn session_options_are_independent_of_prompt_input() {
        assert_eq!(
            parse_words(&["rpc"]),
            Ok(Command::Rpc {
                options: Options::default(),
            })
        );
        assert_eq!(
            parse_words(&["rpc", "--interactive"]),
            Ok(Command::Rpc {
                options: Options {
                    interactive: true,
                    ..Options::default()
                },
            })
        );
        for words in [["chat", "--interactive"], ["run", "--interactive"]] {
            assert!(parse_words(&words).is_err());
        }
        assert_eq!(
            parse_words(&[
                "rpc",
                "--session",
                "s",
                "--name",
                "Project notes",
                "--append-instructions",
                "first",
                "--instructions",
                "base",
                "--append-instructions",
                " second\n",
            ]),
            Ok(Command::Rpc {
                options: Options {
                    session: Some("s".into()),
                    name: Some("Project notes".into()),
                    instructions: Some("base".into()),
                    append_instructions: vec!["first".into(), " second\n".into()],
                    ..Options::default()
                },
            })
        );
        assert_eq!(
            parse_words(&["--session", "s"]),
            parse_words(&["chat", "--session", "s"])
        );
    }

    #[test]
    fn skills_append_pinned_instructions_in_order_without_granting_tools() {
        let expected = |name: &str| {
            let packs = crate::packs::choose(&["coding".into()]).unwrap();
            let skill = psys_method::Library::new(&packs)
                .unwrap()
                .select("conversation", name)
                .unwrap();
            format!(
                "Themis skill {name} (Official, {})\n{}",
                base16ct::lower::encode_string(&skill.hash()),
                skill.body()
            )
        };
        assert_eq!(
            parse_words(&[
                "run",
                "--skill",
                "ａｉｍ",
                "--append-instructions",
                "between",
                "--skill",
                "tdd",
                "go",
            ]),
            Ok(Command::Run {
                options: Options {
                    append_instructions: vec!["between".into()],
                    skills: vec![(0, expected("aim")), (1, expected("tdd"))],
                    ..Options::default()
                },
                input: vec![Input::Text("go".into())],
                jsonl: false,
                allow: vec![],
            })
        );
    }

    #[test]
    fn prompt_sources_keep_argument_order() {
        assert_eq!(
            parse_words(&[
                "run", "--jsonl", "--file", "a", "compare", "--stdin", "--file", "b",
            ]),
            Ok(Command::Run {
                options: Options::default(),
                input: vec![
                    Input::File("a".into()),
                    Input::Text("compare".into()),
                    Input::Stdin,
                    Input::File("b".into()),
                ],
                jsonl: true,
                allow: vec![],
            })
        );
        assert_eq!(
            parse_words(&["chat", "--stdin", "--file", "notes"]),
            Ok(Command::Chat {
                options: Options::default(),
                input: vec![Input::Stdin, Input::File("notes".into())],
            })
        );
        assert!(parse_words(&["run", "--stdin"]).is_ok());
        assert!(parse_words(&["run", "--file", "notes"]).is_ok());
    }

    #[test]
    fn global_flags() {
        for flag in ["-h", "--help"] {
            assert_eq!(parse_words(&[flag]), Ok(Command::Help));
        }
        for flag in ["-V", "--version"] {
            assert_eq!(parse_words(&[flag]), Ok(Command::Version));
        }
    }

    #[test]
    fn every_command_explains_itself() {
        let ask = |words: &[&str]| help(&words.iter().map(|w| w.to_string()).collect::<Vec<_>>());
        for flag in ["-h", "--help"] {
            for command in COMMANDS {
                assert!(HELP.contains(command), "{command}");
                assert!(ask(&[command, flag]).unwrap().contains(command));
            }
            assert_eq!(ask(&["t3", "acp", flag]), Some(HELP));
            assert_eq!(ask(&["key", "set", flag]), Some(HELP));
            let telegram = ask(&["telegram", "--allow-user", "5", flag]);
            assert_eq!(telegram, Some(crate::telegram::HELP));
            let hub = ask(&["hub", "token", "--worker", "build", flag]);
            assert_eq!(hub, Some(crate::hub::HELP));
        }
        for words in [
            &["run", "go"][..],
            &["run", "--", "--help"],
            &["run", "--name", "-h"],
            &["fork", "source", "-h"],
            &["private-input", "--help"],
            &["--help", "private-input"],
            &["telegram"],
            &[],
        ] {
            assert_eq!(ask(words), None, "{words:?}");
        }
    }

    #[test]
    fn session_ids_are_bounded_ascii() {
        assert!(valid_session("-"));
        assert!(valid_session(&"_".repeat(128)));
        assert!(!valid_session(&"a".repeat(129)));
        for id in ["", ".", "../s", "a\\b", "s s", "s\n", "é", "s\0"] {
            assert!(!valid_session(id));
            assert!(parse_words(&["fork", "source", id]).is_err());
            assert!(parse_words(&["cache", id]).is_err());
            assert!(parse_words(&["run", "--session", id, "go"]).is_err());
            assert!(parse_words(&["rpc", "--session", id]).is_err());
        }
    }

    #[test]
    fn malformed_commands_return_static_diagnostics() {
        let cases: &[&[&str]] = &[
            &["private-input"],
            &["run", "--api-key", "private-input"],
            &["run", "go", "--allow"],
            &["run", "--allow", "--jsonl", "go"],
            &["run", "--allow", "write", "--allow", "edit", "go"],
            &["run", "--allow", "private-input,private-input", "go"],
            &["--allow", "all"],
            &["chat", "--allow", "all"],
            &["rpc", "--allow", "all"],
            &["sessions", "--allow", "all"],
            &["resume", "--allow", "all"],
            &["fork", "s", "t", "--allow", "all"],
            &["cache", "s", "--allow", "all"],
            &["rpc", "--model"],
            &["rpc", "--model", "M", "--model", "N"],
            &["chat", "--effort", " "],
            &["chat", "--effort", "E", "--effort", "F"],
            &["chat", "--max-output"],
            &["chat", "--max-output", "0"],
            &["rpc", "--max-output", "private-input"],
            &["run", "--max-output", "4294967296", "go"],
            &["run", "--max-output", "1", "--max-output", "2", "go"],
            &["resume", "--max-output", "1"],
            &["run", "--sessions", "--session", "s", "go"],
            &["run", "--sessions", "a", "--sessions", "b", "go"],
            &["sessions", "--sessions"],
            &["resume", "--sessions", "a", "--sessions", "b"],
            &["fork", "--sessions", "", "s", "t"],
            &["cache", "--session", "--jsonl"],
            &["cache", "--session", "s", "--session", "t"],
            &["cache", "s", "--session", "t"],
            &["cache", "--session", "s", "t"],
            &["cache", "--jsonl", "s", "--jsonl"],
            &["cache", "--model", "M"],
            &["chat", "private-input", "extra"],
            &["chat", "--jsonl"],
            &["chat", "--name", " "],
            &["chat", "--name", "private-input\n"],
            &["chat", "--name", "a", "--name", "b"],
            &["chat", "--instructions", "a", "--instructions", "b"],
            &["chat", "--append-instructions"],
            &["chat", "--mode", "unknown"],
            &["run", "--mode", "plan", "--mode", "default", "go"],
            &["chat", "--skill"],
            &["rpc", "--skill", " "],
            &["run", "--skill", "--allow", "all", "go"],
            &["chat", "--skill", "private-input"],
            &["sessions", "extra"],
            &["resume", " "],
            &["resume", "a", "b"],
            &["fork"],
            &["fork", "s"],
            &["fork", "s", "new", "extra"],
            &["cache", "--session"],
            &["--engines", "private-input"],
            &["chat", "--engines", "pieria", "--engines", "moirai"],
            &["run", "--engines", "none,moirai", "go"],
            &["run", "--engines"],
            &["rpc", "--engines", "none"],
            &["chat", "--wait-engines"],
            &["rpc", "--wait-engines"],
            &["run", "--wait-engines", "--wait-engines", "go"],
            &["cache", "s", "private-input"],
            &["resume", "private-input/"],
            &["rpc", "--session"],
            &["rpc", "--session", "s", "--session", "t"],
            &["rpc", "--"],
            &["rpc", "private-input"],
            &["rpc", "--stdin"],
            &["rpc", "--file", "private-input"],
            &["rpc", "--jsonl"],
            &["run"],
            &["run", "--jsonl"],
            &["run", "--jsonl", "--jsonl", "go"],
            &["run", "--file"],
            &["run", "--stdin", "--stdin"],
            &["run", "--"],
            &["run", "--", "a", "b"],
            &["run", "--session"],
            &["run", "--session", "s"],
            &["run", "--session", "s", "--session", "t", "go"],
            &["run", "--private-input"],
            &["run", " \t\n"],
            &["run", "go", "private-input"],
            &["--help", "private-input"],
            &["--version", "private-input"],
        ];
        for words in cases {
            let error = parse_words(words).unwrap_err();
            assert!(!error.contains("private-input"));
        }
    }

    #[test]
    fn exit_codes_are_stable() {
        for (exit, code) in [
            (Exit::Success, 0u8),
            (Exit::Failed, 1),
            (Exit::Usage, 2),
            (Exit::Config, 3),
            (Exit::Session, 4),
            (Exit::NeedsAnswer, 5),
            (Exit::Refused, 6),
            (Exit::Unknown, 7),
            (Exit::Stopped, 130),
            (Exit::Terminated, 143),
        ] {
            assert_eq!(ExitCode::from(exit), ExitCode::from(code));
        }
    }
}
