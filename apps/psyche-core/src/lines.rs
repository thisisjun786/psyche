// SPDX-License-Identifier: AGPL-3.0-only
//! Interactive line input and terminal output for the public protocol.
use crate::protocol::{
    Arrives, Event, GoalAction, GoalPlan, LeftOut, MapAction, Outcome, QuestionReason, Request,
    Role, SkillView, SpaceView, When, WorkMode, WorkPart, provider_title,
};
use psys_tools::catalog::WAITING;
use psys_types::Door;
use std::fmt;
use std::io::{self, Write};

pub fn command(line: &str, id: u64, run: Option<&str>) -> Result<Request, &'static str> {
    if id == 0 {
        return Err("request id must be positive");
    }
    let line = line.trim_end_matches(['\r', '\n']);
    let input = line.trim();
    if input.is_empty() || line.contains(['\r', '\n']) {
        return Err("expected one nonblank line");
    }
    if !input.starts_with('/') {
        if run.is_some() {
            return Err("use /interrupt TEXT or /follow TEXT while running");
        }
        return Ok(slashless(line, id).unwrap_or_else(|| Request::Prompt {
            id,
            text: line.into(),
            files: Vec::new(),
            speaker: None,
        }));
    }

    if let Some(request) = door(input, id) {
        return Ok(request);
    }
    let (name, args) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
    let args = args.trim_start();
    match name {
        "/interrupt" | "/follow" => {
            if args.is_empty() {
                return Err("expected /interrupt TEXT or /follow TEXT");
            }
            Ok(Request::Words {
                id,
                run: run.ok_or("no active run")?.into(),
                when: if name == "/interrupt" {
                    When::Interrupt
                } else {
                    When::Follow
                },
                text: args.into(),
files: Vec::new(), speaker: None,
            })
        }
        "/yes" | "/no" => {
            const USAGE: &str = "expected /yes or /no followed by RUN ACT REVISION PERMISSION";
            let mut fields = args.split_whitespace();
            let run = fields.next().ok_or(USAGE)?;
            let act = fields.next().ok_or(USAGE)?.parse().map_err(|_| USAGE)?;
            let revision = fields.next().ok_or(USAGE)?.parse().map_err(|_| USAGE)?;
            let permission = fields.next().ok_or(USAGE)?;
            if fields.next().is_some()
                || run.contains(char::is_control)
                || permission.contains(char::is_control)
            {
                return Err(USAGE);
            }
            // Only the controller knows whether this exact question is still open.
            Ok(Request::Decision {
                id,
                run: run.into(),
                act,
                revision,
                permission: permission.into(),
                allow: name == "/yes",
                refusal_reason: None,
            })
        }
        "/stop" | "/status" | "/history" | "/close" if !args.is_empty() => {
            Err("unexpected arguments")
        }
        "/stop" => Ok(Request::Stop {
            id,
            run: run.ok_or("no active run")?.into(),
        }),
        "/status" => Ok(Request::Status { id }),
        "/history" => Ok(Request::History { id }),
        "/forget" => {
            let seq = args
                .parse::<std::num::NonZeroU64>()
                .map_err(|_| "expected /forget SEQ (see /history)")?;
            Ok(Request::Forget { id, seq: seq.get() })
        }
        "/exit" | "/quit" if !args.is_empty() => Err("unexpected arguments"),
        "/shorten" | "/compact" | "/model" | "/effort" | "/close" | "/exit" | "/quit"
            if run.is_some() && !(args.is_empty() && matches!(name, "/model" | "/effort")) => {
            Err("wait for the run to finish or use /stop")
        }
        // Alone it would throw the conversation away, so the model summarizes it.
        "/shorten" if !args.is_empty() => Ok(Request::Shorten {
            id,
            words: args.into(),
        }),
        "/compact" | "/shorten" => Ok(Request::Compact {
            id,
            focus: args.into(),
        }),
        // The answer to `status` names both.
        "/model" | "/effort" if args.is_empty() => Ok(Request::Status { id }),
        "/model" | "/effort" if args.contains(char::is_whitespace) => {
            Err("expected /model NAME or /effort LEVEL")
        }
        "/model" => Ok(Request::ChangeModel {
            id,
            model: Some(args.into()),
            effort: None,
            provider: None,
        }),
        "/effort" => Ok(Request::ChangeModel {
            id,
            model: None,
            effort: Some(args.into()),
            provider: None,
        }),
        "/close" | "/exit" | "/quit" => Ok(Request::Close { id }),
        "/plan" => {
            let mode = match args {
                "" => WorkMode::Plan,
                "off" => WorkMode::Default,
                _ => return Err("expected /plan or /plan off"),
            };
            Ok(Request::SetMode { id, mode })
        }
        "/skills" if args.is_empty() => Ok(Request::Skills { id }),
        // With a name it went through `door` above.
        "/skill" => Err("expected /skill NAME or /skill NAME TEXT (see /skills)"),
        "/map" => Ok(Request::Map {
            id,
            action: map_action(args).ok_or(
                "expected /map, /map check, /map brief ID or /map record [--aligned] followed by a decision as JSON or its file",
            )?,
        }),
        "/goal" => Ok(Request::Goal {
            id,
            action: Box::new(goal_action(args).ok_or(
                "expected /goal, /goal open NAME CARD... (or a plan as JSON), /goal begin NAME STEP, \
                 /goal done NAME STEP [--seen] [--file [OUTPUT=]PATH] [--receipt ID] [--run COMMAND], \
                 /goal skip NAME STEP REASON, /goal again NAME STEP, /goal accept NAME or /goal close NAME [REASON]",
            )?),
        }),
        "/case" => {
            let mut fields = args.split_whitespace().map(str::to_owned);
            let (Some(task), Some(case), recipient, None) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                return Err("expected /case TASK CASE [RECIPIENT]");
            };
            Ok(Request::SetCase {
                id,
                task,
                case,
                recipient,
            })
        }
        "/correct" => {
            const USAGE: &str = "expected /correct SEQ KIND CHANGE (see /history), where KIND is method, tone, greeting, personal, promise or ambiguous";
            let (seq, rest) = args.split_once(char::is_whitespace).ok_or(USAGE)?;
            let (kind, change) = rest
                .trim_start()
                .split_once(char::is_whitespace)
                .ok_or(USAGE)?;
            let seq = seq.parse::<std::num::NonZeroU64>().map_err(|_| USAGE)?;
            Ok(Request::Correct {
                id,
                seq: seq.get(),
                kind: word(kind).ok_or(USAGE)?,
                change: change.trim().into(),
                origin: Default::default(),
            })
        }
        "/rules" if args.is_empty() => Ok(Request::Rules { id }),
        "/rule" => {
            const USAGE: &str =
                "expected /rule RULE approve, suspend, resume or withdraw, then an optional RECIPIENT";
            let mut fields = args.split_whitespace();
            let (Some(rule), Some(decision), recipient, None) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                return Err(USAGE);
            };
            Ok(Request::DecideRule {
                id,
                rule: rule.into(),
                decision: word(decision).ok_or(USAGE)?,
                recipient: recipient.map(str::to_owned),
            })
        }
        "/undecided" if args.is_empty() => Ok(Request::Undecided {
            id,
            seq: None,
            text: None,
        }),
        "/undecided" => {
            const USAGE: &str = "expected /undecided, or /undecided SEQ TEXT (see /history)";
            let (seq, text) = args.split_once(char::is_whitespace).ok_or(USAGE)?;
            let seq = seq.parse::<std::num::NonZeroU64>().map_err(|_| USAGE)?;
            Ok(Request::Undecided {
                id,
                seq: Some(seq.get()),
                text: Some(text.trim().into()),
            })
        }
        "/decide" => {
            const USAGE: &str = "expected /decide DECISION confirm, keep_deferred, discard or pin";
            let mut fields = args.split_whitespace();
            let (Some(decision), Some(choice), None) =
                (fields.next(), fields.next(), fields.next())
            else {
                return Err(USAGE);
            };
            Ok(Request::Decide {
                id,
                decision: decision.into(),
                choice: word(choice).ok_or(USAGE)?,
            })
        }
        "/spaces" if args.is_empty() => Ok(Request::Spaces { id }),
        "/spaces" => Err("expected /spaces alone. Ask the agent to open, stop or forget one"),
        "/contacts" => Ok(Request::Contacts {
            id,
            preference: match args {
                "" => None,
                _ => Some(word(args).ok_or(
                    "expected /contacts, or /contacts with open, notifications_off, quiet or stopped",
                )?),
            },
        }),
        _ => Err("unknown command"),
    }
}

/// What a person reads about the spaces: what each is, how it stands and what it came to last.
pub fn space_lines(spaces: &[SpaceView]) -> Vec<String> {
    if spaces.is_empty() {
        return vec![
            "No spaces. Ask for one in your own words, such as a review of a decision.".into(),
        ];
    }
    let lines = spaces.iter().flat_map(|one| {
        let reality = match one.reality.as_str() {
            "hypothetical" => "Hypothetical",
            "fiction" => "Fiction",
            _ => "Real",
        };
        let mut head = format!("{reality}  {}: {}", one.state, one.title);
        if one.always_on {
            head.push_str(" (always on)");
        }
        if one.opened_by == "judge" {
            head.push_str(" (opened by itself)");
        }
        let about = format!("  {} {}", one.kind.replace('_', "-"), one.id);
        let latest = one.latest.as_ref().map(|text| format!("  {text}"));
        [Some(head), Some(about), latest]
    });
    lines.flatten().collect()
}

/// The answer to `/help` in the line-by-line chat.
pub const HELP: &str = "\
Type a message and press Enter to send it. Commands:
  /help                         Show this list
  /stop                         Stop the current answer or work
  /interrupt TEXT               Stop it and send new instructions
  /follow TEXT                  Send this after the current work
  /yes, /no                     Answer the open question
  /status                       Show what runs, the model and the effort
  /history                      Show the messages with their numbers
  /forget SEQ                   Remove the message with this number
  /model NAME, /effort LEVEL    Change the next answers
  /compact [FOCUS]              Summarize the conversation before the next answer
  /plan, /plan off              Only read and plan, or work again
  /skills, /skill NAME          List the skills, or use one
  /dw, /du, /dg, /dc [TEXT]     Look into it, clarify it, do it, or check it
  /map                          Show the design map of this folder
  /case, /correct, /rules, /rule
                                Teach the agent how you like the work done
  /undecided, /decide           Keep and settle open decisions
  /spaces                       Show what is watched, reviewed or tried out
  /contacts                     Show or change how agents may reach you
  /exit                         Leave. The conversation is kept
";

/// What a door can end with, and the skill that it adds.
const MODIFIERS: [(&str, &str); 2] = [("sw", "swarm"), ("vs", "arena")];

/// The door that a name such as `dw` or `dwsw` opens, and the skill its ending
/// adds. The old names `fw`, `fu`, `fg` and `fc` open the same doors.
pub(crate) fn door_skills(name: &str) -> Option<(Door, Option<&'static str>)> {
    if let Some(door) = Door::parse(name) {
        return Some((door, None));
    }
    MODIFIERS.into_iter().find_map(|(ending, skill)| {
        let door = Door::parse(name.strip_suffix(ending)?)?;
        Some((door, Some(skill)))
    })
}

/// `/dw TEXT` loads the door and sends the text, which can span lines.
/// `/dw` alone only loads it. `/skill NAME TEXT` does the same with any skill.
pub fn door(input: &str, id: u64) -> Option<Request> {
    let input = input.trim();
    let (name, text) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
    let name = name.strip_prefix('/')?;
    if name == "skill" {
        let text = text.trim();
        let (name, text) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        return (!name.is_empty()).then(|| use_skill(name, text, id));
    }
    open_door(name, text, id)
}

/// A message whose whole first word is a door, in any case: `dwsw TEXT` or `fw`.
/// Only for an idle session. Words for active work go to that work unchanged.
///
/// A bare `dw`, `du`, `dg` or `dc` needs the slash. Ordinary messages start with
/// those words (`du -sh .`, `DC motor`, `dw about it`), and a door would turn
/// on plan mode for them.
pub fn slashless(input: &str, id: u64) -> Option<Request> {
    let input = input.trim();
    let (name, text) = input.split_once([' ', '\t', '\n']).unwrap_or((input, ""));
    let name = name.to_ascii_lowercase();
    if Door::ALL.iter().any(|door| door.name() == name) {
        return None;
    }
    open_door(&name, text, id)
}

fn open_door(name: &str, text: &str, id: u64) -> Option<Request> {
    door_skills(name)?;
    Some(use_skill(name, text, id))
}

fn use_skill(name: &str, text: &str, id: u64) -> Request {
    Request::UseSkill {
        id,
        skill: name.into(),
        text: Some(text.trim())
            .filter(|text| !text.is_empty())
            .map(Into::into),
        speaker: None,
    }
}

fn map_action(args: &str) -> Option<MapAction> {
    let (word, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
    let rest = rest.trim();
    match (word, rest) {
        ("", _) => Some(MapAction::Status),
        ("check", "") => Some(MapAction::Check),
        ("brief", card) if !card.is_empty() && !card.contains(char::is_whitespace) => {
            Some(MapAction::Brief { card: card.into() })
        }
        ("record", rest) => {
            let (aligned, entry) = match rest.strip_prefix("--aligned") {
                Some(entry) if entry.starts_with(char::is_whitespace) => (true, entry.trim()),
                _ => (false, rest),
            };
            (!entry.is_empty() && !entry.starts_with("--")).then(|| MapAction::Record {
                entry: entry.into(),
                aligned,
            })
        }
        _ => None,
    }
}

fn goal_action(args: &str) -> Option<GoalAction> {
    let cut = |text: &str| {
        let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        (word.to_owned(), rest.trim().to_owned())
    };
    let (word, rest) = cut(args);
    if word.is_empty() {
        return Some(GoalAction::Status);
    }
    if word == "open" && rest.starts_with('{') {
        return serde_json::from_str(&rest).ok().map(GoalAction::Open);
    }
    let (goal, rest) = cut(&rest);
    if goal.is_empty() {
        return None;
    }
    match word.as_str() {
        "open" => {
            let cards: Vec<_> = rest.split_whitespace().map(str::to_owned).collect();
            return (!cards.is_empty()).then(|| {
                GoalAction::Open(GoalPlan {
                    name: goal,
                    cards,
                    ..GoalPlan::default()
                })
            });
        }
        "close" => {
            let reason = (!rest.is_empty()).then_some(rest);
            return Some(GoalAction::Close { goal, reason });
        }
        "accept" => return rest.is_empty().then_some(GoalAction::Accept { goal }),
        _ => {}
    }
    let (step, mut rest) = cut(&rest);
    if step.is_empty() {
        return None;
    }
    match word.as_str() {
        "begin" if rest.is_empty() => Some(GoalAction::Begin { goal, step }),
        "again" if rest.is_empty() => Some(GoalAction::Again { goal, step }),
        "skip" if !rest.is_empty() => Some(GoalAction::Skip {
            goal,
            step,
            reason: rest,
        }),
        "done" => {
            let (mut run, mut files, mut seen, mut receipt) = (None, Vec::new(), false, None);
            while !rest.is_empty() {
                let (flag, after) = cut(&rest);
                if flag == "--seen" {
                    (seen, rest) = (true, after);
                    continue;
                }
                if after.is_empty() {
                    return None;
                }
                if flag == "--run" {
                    // A command has words of its own, so it comes last.
                    run = Some(after);
                    break;
                }
                let (value, after) = cut(&after);
                match flag.as_str() {
                    "--file" => files.push(value),
                    "--receipt" => receipt = Some(value),
                    _ => return None,
                }
                rest = after;
            }
            Some(GoalAction::Done {
                goal,
                step,
                run,
                files,
                seen,
                receipt,
            })
        }
        _ => None,
    }
}

/// Use the pipe's spelling for a fixed choice.
fn word<T: serde::de::DeserializeOwned>(text: &str) -> Option<T> {
    serde_json::from_value(text.into()).ok()
}

/// The pipe's spelling of a fixed choice, for display.
fn spelled(value: &impl serde::Serialize) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(|s| s.replace('_', " ")))
        .unwrap_or_default()
}

/// Shown once a requested summary is planned.
pub const COMPACT_LINE: &str =
    "The earlier conversation will be summarized when you send the next message.";

/// What a person reads when a command in the background has ended.
#[must_use]
pub fn task_line(task: &str, outcome: Outcome) -> String {
    let how = match outcome {
        Outcome::Done => "finished",
        Outcome::Failed => "failed",
        Outcome::Cut | Outcome::Blocked => "was stopped",
        Outcome::Unknown => "ended, and its outcome is unknown",
    };
    format!("Background {task} {how}.")
}

pub fn model_line(model: &str, effort: Option<&str>) -> String {
    format!("Model: {model}. Effort: {}.", effort.unwrap_or("default"))
}

pub fn mode_line(mode: WorkMode) -> &'static str {
    match mode {
        WorkMode::Plan => "Plan mode. Only reads and lookups run. Use /plan off to start work.",
        WorkMode::Default => "Plan mode is off. The usual permissions apply again.",
    }
}

/// Enough of a description to choose by.
fn brief(text: &str) -> String {
    const MAX: usize = 120;
    match text.char_indices().nth(MAX) {
        None => text.into(),
        Some((end, _)) => {
            let kept = &text[..end];
            let kept = kept.rsplit_once(' ').map_or(kept, |(kept, _)| kept);
            format!("{}...", kept.trim_end_matches([',', ';', ':', '.', ' ']))
        }
    }
}

pub fn skill_added(skill: &str, project: bool) -> String {
    let from = if project { " (project)" } else { "" };
    format!("Skill added: {skill}{from}")
}

/// One line for each skill and each folder that holds none. The caller escapes
/// the project's own text.
pub fn skill_lines(skills: &[SkillView], skipped: u64, left_out: &[LeftOut]) -> Vec<String> {
    let mut lines: Vec<_> = skills
        .iter()
        .map(|skill| {
            let from = if skill.project { " (project)" } else { "" };
            let door = Door::parse(&skill.name).is_some();
            let command = if door { "/" } else { "/skill " };
            format!("{command}{}{from}  {}", skill.name, brief(&skill.about))
        })
        .collect();
    let named = left_out
        .iter()
        .map(|LeftOut { folder, why }| format!("Skipped {folder}: {why}."));
    lines.extend(named);
    // An older Core only counts them.
    let skipped = skipped.saturating_sub(left_out.len() as u64);
    if skipped > 0 {
        lines.push(format!(
            "Skipped {skipped} project folders without a valid SKILL.md."
        ));
    }
    lines
}

// Keep quotes and backslashes intact so the user can inspect the original JSON.
struct Safe<'a>(&'a str);

impl fmt::Display for Safe<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut start = 0;
        for (i, ch) in self.0.char_indices() {
            if ch.is_control() || matches!(ch, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
                f.write_str(&self.0[start..i])?;
                write!(f, "{}", ch.escape_debug())?;
                start = i + ch.len_utf8();
            }
        }
        f.write_str(&self.0[start..])
    }
}

/// The model's list of the work, one item to a line.
fn write_list(out: &mut impl Write, list: &[WorkPart]) -> io::Result<()> {
    for part in list {
        let mark = if part.done { 'x' } else { ' ' };
        write!(out, "  [{mark}] {}", Safe(&part.text))?;
        if !part.evidence.trim().is_empty() {
            write!(out, ": {}", Safe(&part.evidence))?;
        }
        writeln!(out)?;
    }
    Ok(())
}

/// Preserve answer layout and leave the final newline to the caller.
pub fn write_answer(out: &mut impl Write, text: &str) -> io::Result<()> {
    let mut start = 0;
    for (i, separator) in text.match_indices(['\n', '\t']) {
        write!(out, "{}{separator}", Safe(&text[start..i]))?;
        start = i + separator.len();
    }
    write!(out, "{}", Safe(&text[start..]))
}

pub fn display(event: &Event, out: &mut impl Write) -> io::Result<()> {
    match event {
        Event::Ready {
            session, resumed, ..
        } => {
            let state = if *resumed { "resumed" } else { "ready" };
            writeln!(out, "Session {} {state}", Safe(session))?;
        }
        Event::Accepted { run, message, .. } => {
            writeln!(out, "Accepted {} for {}", Safe(message), Safe(run))?;
        }
        Event::TakenBack { .. } => writeln!(out, "Message withdrawn")?,
        Event::PrivacyNotice { scope, .. } => writeln!(out, "{}", Safe(scope))?,
        Event::ForgetQuestion {
            matches, proposed, ..
        } => {
            if let Some(seq) = proposed {
                writeln!(
                    out,
                    "Matching messages {matches:?}. Forget only the entire message {seq}, including any attachments? Reply yes or no, or use /forget SEQ."
                )?;
            } else {
                writeln!(
                    out,
                    "Nothing was removed. Which message? Check /history and use /forget SEQ."
                )?;
            }
        }
        Event::ForgetCancelled { .. } => writeln!(out, "Cancelled. Nothing was removed.")?,
        Event::Forgotten { seq, scope, .. } => {
            writeln!(out, "Forgot message {seq}. {}", Safe(scope))?
        }
        Event::Replayed { .. } => writeln!(out, "Replay complete")?,
        Event::ModelChanged {
            model,
            effort,
            provider,
            ..
        } => {
            let mut line = model_line(model, effort.as_deref());
            if let Some(provider) = provider {
                line = format!("{line} Provider: {}.", provider_title(provider));
            }
            writeln!(out, "{}", Safe(&line))?;
        }
        Event::CompactPlanned { .. } => writeln!(out, "{COMPACT_LINE}")?,
        Event::PersonInput { .. } => {}
        Event::ToolProgress {
            call, lines, quiet, ..
        } if quiet.is_none() && lines.last().is_some_and(|line| line == WAITING) => {
            writeln!(out, "[{}] {WAITING}", Safe(call))?;
        }
        // A line-by-line view already shows the message and the `delegate` call.
        Event::Placed { .. }
        | Event::ToolProgress { .. }
        | Event::TaskStarted { .. }
        | Event::ChildStarted { .. }
        | Event::ChildActivity { .. }
        | Event::ChildEnded { .. }
        | Event::Models { .. }
        | Event::SessionTitle { .. }
        | Event::Debug { .. } => {}
        Event::Text { text, .. } => write_answer(out, text)?,
        Event::Progress { text, .. } => {
            write_answer(out, text)?;
            writeln!(out)?;
        }
        Event::ToolStarted {
            call, tool, list, ..
        } => {
            writeln!(out, "[{}] Started {}", Safe(call), Safe(tool))?;
            write_list(out, list.as_deref().unwrap_or_default())?;
        }
        Event::ToolEnded { call, outcome, .. } => {
            let result = match outcome {
                Outcome::Done => "done",
                Outcome::Failed => "failed",
                Outcome::Blocked => "blocked",
                Outcome::Cut => "cut",
                Outcome::Unknown => "unknown",
            };
            writeln!(out, "[{}] Tool {result}", Safe(call))?;
        }
        Event::TaskEnded { task, outcome } => {
            writeln!(out, "{}", Safe(&task_line(task, *outcome)))?;
        }
        Event::Permission {
            reason,
            run,
            act,
            revision,
            permission,
            call,
            tool,
            arguments,
            ..
        } => {
            writeln!(
                out,
                "\nPermission requested for [{}] {}",
                Safe(call),
                Safe(tool)
            )?;
            if let Some(preview) = crate::protocol::file_edit_preview(tool, arguments) {
                for line in preview.lines() {
                    writeln!(out, "{}", Safe(line))?;
                }
            }
            writeln!(out, "Arguments: {}", Safe(arguments))?;
            if *reason != QuestionReason::Permission {
                writeln!(
                    out,
                    "The earlier outcome is unknown. This action may have succeeded."
                )?;
                if *reason == QuestionReason::Unknown {
                    writeln!(
                        out,
                        "Use /yes to review a retry. You will still need to approve it."
                    )?;
                } else {
                    writeln!(
                        out,
                        "Choosing /yes could repeat its effects. Use /no to skip the retry."
                    )?;
                }
            }
            for answer in ["/yes", "/no"] {
                writeln!(
                    out,
                    "{answer} {} {act} {revision} {}",
                    Safe(run),
                    Safe(permission)
                )?;
            }
        }
        Event::PermissionClosed {
            run,
            act,
            revision,
            permission,
            ..
        } => {
            writeln!(
                out,
                "Permission closed: {} {act} {revision} {}",
                Safe(run),
                Safe(permission)
            )?;
        }
        Event::Decision { taken, .. } => {
            writeln!(
                out,
                "{}",
                if *taken {
                    "Answer accepted"
                } else {
                    "Answer too late"
                }
            )?;
        }
        Event::Retrying {
            after_ms, reason, ..
        } => {
            writeln!(out, "Retrying in {after_ms} ms: {}", Safe(reason))?;
        }
        Event::Status {
            run, model, effort, ..
        } => {
            match run {
                Some(run) => writeln!(out, "Running {}", Safe(run))?,
                None => writeln!(out, "Idle")?,
            }
            if let Some(model) = model {
                writeln!(out, "{}", Safe(&model_line(model, effort.as_deref())))?;
            }
        }
        Event::History { messages, list, .. } => {
            writeln!(out, "History ({} messages)", messages.len())?;
            for message in messages {
                let role = match message.role {
                    Role::User => "User",
                    Role::Assistant => "Assistant",
                };
                if let Some(seq) = message.seq {
                    write!(out, "[{seq}] ")?;
                }
                write!(out, "{role}: ")?;
                write_answer(out, &message.text)?;
                writeln!(out)?;
            }
            if !list.is_empty() {
                writeln!(out, "Work list")?;
                write_list(out, list)?;
            }
        }
        Event::Shortened { reason, .. } => writeln!(out, "Shortened: {}", Safe(reason))?,
        Event::Advice { text, .. } => writeln!(out, "Note: {}", Safe(text))?,
        Event::StillRunning { run, calls, .. } => {
            write!(out, "Still running: {}", Safe(run))?;
            for call in calls {
                write!(out, " [{}]", Safe(call))?;
            }
            writeln!(out)?;
        }
        Event::Closed { .. } => writeln!(out, "Session closed")?,
        Event::Usage {
            request,
            attempt,
            rejected,
            plain,
            read,
            written,
            output,
            ..
        } => {
            let count = |n: &Option<u64>| n.map_or_else(|| "?".into(), |n| n.to_string());
            let status = if *rejected { " (rejected)" } else { "" };
            writeln!(
                out,
                "Request {request} attempt {attempt}{status} tokens: plain {}, cache read {}, written {}, output {}",
                count(plain),
                count(read),
                count(written),
                count(output)
            )?;
        }
        Event::Answered { text, .. } => {
            writeln!(out, "\nBefore your later message:")?;
            write_answer(out, text)?;
        }
        Event::Done { .. } => writeln!(out)?,
        Event::Stopped { run, .. } => writeln!(out, "Stopped {}", Safe(run))?,
        Event::Error { code, cause, .. } => {
            writeln!(out, "Error ({}): {}", Safe(code), Safe(cause))?
        }
        Event::Mode { mode, .. } => writeln!(out, "{}", mode_line(*mode))?,
        Event::Skills {
            skills,
            skipped,
            left_out,
            ..
        } => {
            for line in skill_lines(skills, *skipped, left_out) {
                writeln!(out, "{}", Safe(&line))?;
            }
        }
        Event::SkillAdded { skill, project, .. } => {
            writeln!(out, "{}", Safe(&skill_added(skill, *project)))?;
        }
        Event::Map { text, .. } | Event::Goal { text, .. } => {
            write_answer(out, text)?;
            writeln!(out)?;
        }
        Event::Rules {
            task,
            case,
            recipient,
            rules,
            ..
        } => {
            writeln!(
                out,
                "Case {} for {} (task: {})",
                Safe(case),
                Safe(recipient),
                Safe(task)
            )?;
            for r in rules {
                let applies = if r.applies { ", applies here" } else { "" };
                writeln!(
                    out,
                    "[{}] {} ({}, for {}, task: {}, cases: {}, {}{applies})",
                    Safe(&r.rule),
                    Safe(&r.change),
                    spelled(&r.kind),
                    Safe(&r.recipient),
                    Safe(&r.task),
                    r.cases,
                    spelled(&r.state)
                )?;
                if r.state == crate::protocol::RuleState::Proposed {
                    writeln!(
                        out,
                        "Use it for every {} for {}? /rule {} approve",
                        Safe(&r.task),
                        Safe(&r.recipient),
                        Safe(&r.rule)
                    )?;
                    use crate::protocol::RuleAdvice;
                    match r.advice {
                        Some(RuleAdvice::Conflict) => writeln!(
                            out,
                            "It seems to contradict another correction. Withdraw or suspend one first."
                        )?,
                        Some(RuleAdvice::Hold) => {
                            writeln!(out, "It may fit only the cases it came from.")?;
                        }
                        Some(RuleAdvice::Supported) | None => {}
                    }
                }
            }
        }
        Event::Contacts {
            preference,
            waiting,
            promised,
            reports,
            ..
        } => {
            writeln!(
                out,
                "Contacts: {}. Check-ins waiting: {waiting}. Reports promised: {promised}.",
                spelled(preference)
            )?;
            for report in reports {
                writeln!(
                    out,
                    "Report from {}: {}",
                    Safe(&report.agent),
                    Safe(&report.text)
                )?;
            }
        }
        Event::Spaces { spaces, .. } => {
            for line in space_lines(spaces) {
                writeln!(out, "{}", Safe(&line))?;
            }
        }
        Event::Undecided { decisions, .. } => {
            if decisions.is_empty() {
                writeln!(out, "No open decisions.")?;
            }
            for d in decisions {
                writeln!(out, "[{}] {}", Safe(&d.decision), Safe(&d.text))?;
            }
        }
        Event::DecisionQuestion {
            decision,
            text,
            options,
        } => writeln!(
            out,
            "Still undecided: {}\n/decide {} {}",
            Safe(text),
            Safe(decision),
            Safe(&options.join(" | "))
        )?,
        Event::CheckInDropped {
            agent,
            reason,
            text,
        } => {
            let text = text.as_deref().unwrap_or("(text excluded)");
            writeln!(
                out,
                "Not sent by {} ({}): {}",
                Safe(agent),
                Safe(reason),
                Safe(text)
            )?;
        }
        Event::CheckIn { agent, text } => writeln!(out, "{}: {}", Safe(agent), Safe(text))?,
        Event::PromiseBooked {
            due_ms,
            text,
            arrives,
            ..
        } => {
            for line in booked_lines(*due_ms, text, *arrives) {
                writeln!(out, "{}", Safe(&line))?;
            }
        }
        Event::PromiseStarted { text, .. } => {
            writeln!(out, "{}", Safe(&started_line(text)))?;
        }
        Event::Report { agent, text, .. } => {
            writeln!(out, "Report from {}: {}", Safe(agent), Safe(text))?;
        }
        Event::Offer {
            agent,
            path,
            original,
            draft,
            ..
        } => {
            writeln!(
                out,
                "Draft from {} for {}. Nothing is changed or kept.",
                Safe(agent),
                Safe(path)
            )?;
            for (name, text) in [("Now", original), ("Draft", draft)] {
                writeln!(out, "{name}:")?;
                write_answer(out, text)?;
                writeln!(out)?;
            }
        }
        Event::Held { reason, .. } => writeln!(out, "Not presented ({})", Safe(reason))?,
    }
    out.flush()
}

/// What the person reads when promised work starts.
pub fn started_line(text: &str) -> String {
    let said = text.lines().next().unwrap_or_default();
    format!("Now due, and started: {said}")
}

/// What the person reads when a promise is booked: what and when, and where.
pub fn booked_lines(due_ms: u64, text: &str, arrives: Arrives) -> [String; 2] {
    let offset = psys_session_journal::utc_offset_min(psys_types::At(due_ms));
    let zone = jiff::tz::Offset::from_seconds(offset.unwrap_or(0) * 60);
    let time = jiff::Timestamp::from_millisecond(i64::try_from(due_ms).unwrap_or(i64::MAX));
    let when = match (time, zone) {
        (Ok(time), Ok(zone)) => zone
            .to_datetime(time)
            .strftime("%Y-%m-%d %H:%M")
            .to_string(),
        _ => "later".into(),
    };
    let zone = if offset.is_some() { "" } else { " UTC" };
    let said = text.lines().next().unwrap_or_default();
    let place = match arrives {
        Arrives::Origin => "It comes to this chat.",
        Arrives::Home => "It comes to your Telegram home chat.",
        Arrives::HereOrHome => {
            "It comes to this conversation, or to your Telegram home chat if this one is closed then."
        }
        Arrives::Conversation => {
            "It comes to an open conversation, or to the next one you open. To get it on Telegram, run psyche telegram and send /sethome in the chat you want."
        }
    };
    [format!("Booked for {when}{zone}: {said}"), place.into()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_and_skill_commands_accept_only_their_own_words() {
        let set = |mode| Request::SetMode { id: 2, mode };
        assert_eq!(command("/plan", 2, None).unwrap(), set(WorkMode::Plan));
        assert_eq!(
            command("/plan off", 2, None).unwrap(),
            set(WorkMode::Default)
        );
        let list = Request::Skills { id: 2 };
        assert_eq!(command("/skills", 2, None).unwrap(), list);
        let skill = "tdd".into();
        assert_eq!(
            command("/skill tdd", 2, None).unwrap(),
            Request::UseSkill {
                id: 2,
                skill,
                text: None,
                speaker: None,
            }
        );
        for (line, text) in [
            ("/skill tdd  Fix the  pump. ", "Fix the  pump."),
            ("/skill\ttdd\n\nFix it\ntoday.", "Fix it\ntoday."),
        ] {
            let request = Request::UseSkill {
                id: 2,
                skill: "tdd".into(),
                text: Some(text.into()),
                speaker: None,
            };
            assert_eq!(door(line, 2), Some(request), "{line}");
        }
        for line in ["/plan on", "/skills all", "/skill", "/skill "] {
            assert!(command(line, 2, None).is_err(), "{line}");
        }
        let skills = [SkillView {
            name: "deploy".into(),
            about: "Ship\u{1b}[2J".into(),
            project: true,
        }];
        let mut out = Vec::new();
        let event = Event::Skills {
            id: 2,
            skills: skills.into(),
            skipped: 2,
            left_out: vec![LeftOut {
                folder: ".agents/skills/\u{1b}x".into(),
                why: "SKILL.md is over 64 KiB".into(),
            }],
        };
        display(&event, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("/skill deploy (project)  Ship"), "{text}");
        assert!(!text.contains('\u{1b}') && text.contains("Skipped 1 "));
        assert!(text.contains("x: SKILL.md is over 64 KiB."), "{text}");
    }

    #[test]
    fn doors_carry_a_message_and_map_commands_name_one_action() {
        let ask = |line: &str| command(line, 2, None);
        let door = |skill: &str, text: Option<&str>| {
            Ok(Request::UseSkill {
                id: 2,
                skill: skill.into(),
                text: text.map(Into::into),
                speaker: None,
            })
        };
        for name in Door::ALL.into_iter().flat_map(|d| [d.name(), d.old_name()]) {
            assert_eq!(ask(&format!("/{name}")), door(name, None));
            assert_eq!(
                ask(&format!("/{name}  Do it. ")),
                door(name, Some("Do it."))
            );
        }
        assert_eq!(
            super::door("/dw one\ntwo", 2),
            door("dw", Some("one\ntwo")).ok()
        );
        assert!(ask("/fgx").is_err());
        for name in [
            "dwsw", "dusw", "dgsw", "dcsw", "dwvs", "duvs", "dgvs", "dcvs", //
            "fwsw", "fusw", "fgsw", "fcsw", "fwvs", "fuvs", "fgvs", "fcvs",
        ] {
            assert_eq!(ask(&format!("/{name} Do it.")), door(name, Some("Do it.")));
            assert_eq!(ask(&format!("{name} Do it.")), door(name, Some("Do it.")));
            assert_eq!(ask(&name.to_uppercase()), door(name, None));
        }
        for name in [
            "/dwswvs", "/fwswvs", "/dwswarm", "/dgx", "/sw", "/vs", "/swfw",
        ] {
            assert!(ask(name).is_err(), "{name}");
        }
        let goal = |action| {
            let action = Box::new(action);
            Ok(Request::Goal { id: 2, action })
        };
        let (name, step) = (|| "quay".to_owned(), || "a/b".to_owned());
        assert_eq!(ask("/goal"), goal(GoalAction::Status));
        let plan = GoalPlan {
            name: name(),
            cards: vec![step()],
            ..GoalPlan::default()
        };
        assert_eq!(
            ask("/goal open quay a/b"),
            goal(GoalAction::Open(plan.clone()))
        );
        let line = r#"/goal open {"name": "quay", "cards": ["a/b"]}"#;
        assert_eq!(ask(line), goal(GoalAction::Open(plan)));
        let begin = GoalAction::Begin {
            goal: name(),
            step: step(),
        };
        assert_eq!(ask("/goal begin quay a/b"), goal(begin));
        let done = GoalAction::Done {
            goal: name(),
            step: step(),
            run: Some("cargo test --seen -p berths".into()),
            files: vec!["table=a.csv".into(), "b.md".into()],
            seen: true,
            receipt: None,
        };
        let line = "/goal done quay a/b --file table=a.csv --seen --file b.md --run cargo test --seen -p berths";
        assert_eq!(ask(line), goal(done));
        assert_eq!(
            ask("/goal accept quay"),
            goal(GoalAction::Accept { goal: name() })
        );
        let close = |reason: Option<&str>| GoalAction::Close {
            goal: name(),
            reason: reason.map(Into::into),
        };
        assert_eq!(ask("/goal close quay"), goal(close(None)));
        let line = "/goal close quay no boats come";
        assert_eq!(ask(line), goal(close(Some("no boats come"))));
        for line in [
            "/goal x",
            "/goal close",
            "/goal open",
            "/goal open quay",
            "/goal open {",
            "/goal begin quay",
            "/goal begin quay a b",
            "/goal done quay a/b --file",
            "/goal done quay a/b --sure",
            "/goal skip quay a/b",
            "/goal accept quay now",
        ] {
            assert!(ask(line).is_err(), "{line}");
        }
        let map = |action| Ok(Request::Map { id: 2, action });
        let entry = r#"{"id": "a"}"#;
        let record = |aligned| MapAction::Record {
            entry: entry.into(),
            aligned,
        };
        assert_eq!(ask("/map"), map(MapAction::Status));
        assert_eq!(ask("/map check"), map(MapAction::Check));
        let card = "a/b".into();
        assert_eq!(ask("/map brief a/b"), map(MapAction::Brief { card }));
        assert_eq!(ask(&format!("/map record {entry}")), map(record(false)));
        let line = format!("/map record --aligned {entry}");
        assert_eq!(ask(&line), map(record(true)));
        for line in ["/map x", "/map check x", "/map brief", "/map brief a b"] {
            assert!(ask(line).is_err(), "{line}");
        }
        for line in [
            "/map record",
            "/map record --aligned",
            "/map record --all x",
        ] {
            assert!(ask(line).is_err(), "{line}");
        }
        let lines = skill_lines(
            &[SkillView {
                name: "dw".into(),
                about: "word ".repeat(100),
                project: false,
            }],
            0,
            &[],
        );
        assert!(lines[0].starts_with("/dw  word") && lines[0].ends_with("word..."));
        assert!(lines[0].len() < 140);
    }

    #[test]
    fn a_door_needs_no_slash_when_it_is_the_whole_first_word() {
        for (line, name, text) in [
            ("fw why?", "fw", Some("why?")),
            ("fgsw build it", "fgsw", Some("build it")),
            ("dgsw build it", "dgsw", Some("build it")),
            ("DCVS", "dcvs", None),
            ("FC check this", "fc", Some("check this")),
            (" fu\tone\n two ", "fu", Some("one\n two")),
            ("fcvs\nboth", "fcvs", Some("both")),
            ("Fg", "fg", None),
        ] {
            let expected = Request::UseSkill {
                id: 2,
                skill: name.into(),
                text: text.map(Into::into),
                speaker: None,
            };
            assert_eq!(slashless(line, 2), Some(expected), "{line}");
        }
        for line in [
            "further check",
            "full send",
            "/tmp/fw",
            "fw/notes.md is odd",
            "fw.example.com is down",
            "https://fw.example.com",
            "fwiw it works",
            "fgs stop",
            "fw: why?",
            "fw, why?",
            "fw\u{a0}why?",
            "fwswarm it",
            "why fw?",
            "du -sh target",
            "Du hast recht",
            "DC motor wiring",
            "dw about it",
            "dg",
            "",
        ] {
            assert_eq!(slashless(line, 2), None, "{line}");
        }
        let text = "fwiw it works".to_owned();
        assert_eq!(
            command(&text, 2, None),
            Ok(Request::Prompt {
                id: 2,
                text,
                files: Vec::new(),
                speaker: None,
            })
        );
        // Work that is going on is never sent through a door.
        assert!(command("fw why?", 2, Some("r")).is_err());
        assert!(matches!(
            command("/interrupt fw why?", 2, Some("r")),
            Ok(Request::Words { text, .. }) if text == "fw why?"
        ));
    }

    #[test]
    fn conversation_settings_and_summaries_have_familiar_names() {
        let ask = |line: &str| command(line, 2, None);
        for line in ["/exit", "/quit", "/close"] {
            assert_eq!(ask(line), Ok(Request::Close { id: 2 }));
        }
        let change = |model: Option<&str>, effort: Option<&str>| {
            Ok(Request::ChangeModel {
                id: 2,
                model: model.map(Into::into),
                effort: effort.map(Into::into),
                provider: None,
            })
        };
        assert_eq!(ask("/model plum-2"), change(Some("plum-2"), None));
        assert_eq!(ask("/effort high"), change(None, Some("high")));
        for line in ["/model", "/effort"] {
            assert_eq!(command(line, 2, Some("r")), Ok(Request::Status { id: 2 }));
            assert!(command(&format!("{line} x"), 2, Some("r")).is_err());
        }
        let compact = |focus: &str| {
            Ok(Request::Compact {
                id: 2,
                focus: focus.into(),
            })
        };
        assert_eq!(ask("/compact"), compact(""));
        assert_eq!(ask("/compact keep names"), compact("keep names"));
        // Without words this used to replace the conversation with nothing.
        assert_eq!(ask("/shorten"), compact(""));
        assert!(command("/compact", 2, Some("r")).is_err());
        let mut out = Vec::new();
        let status = Event::Status {
            id: 2,
            run: None,
            model: Some("plum-2".into()),
            effort: None,
            provider: None,
            window: None,
            tally: None,
        };
        display(&status, &mut out).unwrap();
        assert_eq!(out, b"Idle\nModel: plum-2. Effort: default.\n");
    }

    #[test]
    fn forget_accepts_only_a_positive_sequence_in_chat_and_rpc() {
        let request = Request::Forget { id: 2, seq: 17 };
        assert_eq!(command("/forget 17", 2, Some("r")).unwrap(), request);
        for line in ["/forget", "/forget 0", "/forget -1", "/forget 17 18"] {
            assert!(command(line, 2, None).is_err());
        }
        let mut input = &b"{\"type\":\"forget\",\"id\":2,\"seq\":17}\n\
                           {\"type\":\"forget\",\"id\":3,\"seq\":0}\n\
                           {\"type\":\"forget\",\"id\":4,\"seq\":17,\"source\":\"x\"}\n"[..];
        let mut next = || crate::protocol::receive(&mut input).unwrap().unwrap();
        assert_eq!(next().unwrap(), request);
        assert!(next().is_err());
        assert!(next().is_err());
    }

    #[test]
    fn rejected_usage_is_marked_and_legacy_usage_defaults_to_accepted() {
        let mut usage = serde_json::json!({
            "type":"usage", "seq":8, "run":"1", "request":2, "attempt":3,
            "model":"example", "format":"openai-responses", "sent_ms":1,
            "ended_ms":2, "front_length":12, "front":"abcd"
        });
        for rejected in [false, true] {
            if rejected {
                usage["rejected"] = true.into();
            }
            let event: Event = serde_json::from_value(usage.clone()).unwrap();
            let mut out = Vec::new();
            display(&event, &mut out).unwrap();
            assert_eq!(
                String::from_utf8(out).unwrap().contains("rejected"),
                rejected
            );
        }
    }

    #[test]
    fn a_delegated_usage_names_its_child_and_other_fields_stay_refused() {
        let own = serde_json::json!({
            "type":"usage", "seq":8, "run":"1", "request":2, "attempt":3,
            "rejected":false, "model":"example", "used":null,
            "format":"openai-responses", "account":null, "sent_ms":1,
            "first_ms":null, "ended_ms":2, "front_length":12, "front":"abcd",
            "reset":null, "plain":4, "read":0, "written":0, "output":5, "miss":null
        });
        let mut delegated = own.clone();
        delegated["session"] = "child".into();
        delegated["parent"] = "main".into();
        for (value, child) in [(own.clone(), None), (delegated, Some("child"))] {
            let event: Event = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(serde_json::to_value(&event).unwrap(), value);
            let Event::Usage { delegated, .. } = event else {
                panic!("not a usage event")
            };
            assert_eq!(delegated.as_ref().map(|d| d.session.as_str()), child);
        }
        let mut unknown = own;
        unknown["extra"] = 1.into();
        assert!(serde_json::from_value::<Event>(unknown).is_err());
    }

    #[test]
    fn midway_delivery_is_explicit() {
        assert_eq!(
            command("  hello  \r\n", 1, None),
            Ok(Request::Prompt {
                id: 1,
                text: "  hello  ".into(),
                files: Vec::new(),
                speaker: None,
            })
        );
        let active = Some("r1");
        for invalid in [
            "hello",
            "/follow",
            "/interrupt  ",
            "/close",
            "/shorten",
            "/stop r2",
        ] {
            assert!(command(invalid, 2, active).is_err());
        }
        for (line, when) in [
            ("/interrupt do it", When::Interrupt),
            ("/follow do it", When::Follow),
        ] {
            assert!(command(line, 2, None).is_err());
            assert_eq!(
                command(line, 2, active),
                Ok(Request::Words {
                    id: 2,
                    run: "r1".into(),
                    when,
                    text: "do it".into(),
                    files: Vec::new(),
                    speaker: None,
                })
            );
        }
        assert_eq!(
            command("/stop", 3, active),
            Ok(Request::Stop {
                id: 3,
                run: "r1".into()
            })
        );
        assert!(command("/stop", 3, None).is_err());
        assert_eq!(command("/status", 4, active), Ok(Request::Status { id: 4 }));
        assert_eq!(
            command("/history", 5, active),
            Ok(Request::History { id: 5 })
        );
        assert_eq!(
            command("/shorten keep this", 6, None),
            Ok(Request::Shorten {
                id: 6,
                words: "keep this".into()
            })
        );
        assert_eq!(command("/close", 7, None), Ok(Request::Close { id: 7 }));
    }

    #[test]
    fn corrections_and_contacts_use_the_words_of_the_pipe() {
        use crate::protocol::*;
        for (line, request) in [
            (
                "/case invoices march sam",
                Request::SetCase {
                    id: 1,
                    task: "invoices".into(),
                    case: "march".into(),
                    recipient: Some("sam".into()),
                },
            ),
            (
                "/correct 17 method Put commas in every total.",
                Request::Correct {
                    id: 1,
                    seq: 17,
                    kind: CorrectionKind::Method,
                    change: "Put commas in every total.".into(),
                    origin: CorrectionOrigin::Direct,
                },
            ),
            (
                "/rule 1f0c approve mina",
                Request::DecideRule {
                    id: 1,
                    rule: "1f0c".into(),
                    decision: RuleDecision::Approve,
                    recipient: Some("mina".into()),
                },
            ),
            ("/rules", Request::Rules { id: 1 }),
            (
                "/undecided 17 Which bank to use",
                Request::Undecided {
                    id: 1,
                    seq: Some(17),
                    text: Some("Which bank to use".into()),
                },
            ),
            (
                "/decide 1f0c keep_deferred",
                Request::Decide {
                    id: 1,
                    decision: "1f0c".into(),
                    choice: DecisionChoice::KeepDeferred,
                },
            ),
            (
                "/contacts notifications_off",
                Request::Contacts {
                    id: 1,
                    preference: Some(ContactPreference::NotificationsOff),
                },
            ),
        ] {
            assert_eq!(command(line, 1, None), Ok(request));
        }
        for invalid in [
            "/case invoices",
            "/correct 0 method Shorter.",
            "/correct 17 style Shorter.",
            "/correct 17 method",
            "/rule 1f0c",
            "/rule 1f0c allow",
            "/contacts never",
            "/undecided bank",
            "/undecided 17",
            "/decide 1f0c maybe",
        ] {
            assert!(command(invalid, 1, None).is_err(), "{invalid}");
        }
    }

    #[test]
    fn answers_echo_only_the_explicit_question() {
        for invalid in [
            "/yes",
            "/no r1",
            "/yes r1 2 1",
            "/yes r1 X 1 p1",
            "/no r1 2 1 p1 x",
        ] {
            assert!(command(invalid, 1, Some("r1")).is_err());
        }
        let arguments = r#"{"file":"notes.txt","text":"a\nb"}"#;
        let question = |reason| Event::Permission {
            seq: 3,
            reason,
            proposed: 1,
            run: "r1".into(),
            act: 2,
            revision: 1,
            permission: "p1".into(),
            call: "c1".into(),
            tool: "write".into(),
            arguments: arguments.into(),
            reversible: false,
        };
        let mut bytes = Vec::new();
        display(&question(QuestionReason::Permission), &mut bytes).unwrap();
        let rendered = String::from_utf8(bytes).unwrap();
        assert!(!rendered.contains("unknown"));
        assert!(rendered.contains("[c1] write"));
        assert!(rendered.contains(arguments));
        let mut bytes = Vec::new();
        display(&question(QuestionReason::Unknown), &mut bytes).unwrap();
        let warning = String::from_utf8(bytes).unwrap();
        assert!(warning.contains("earlier outcome is unknown"));
        assert!(warning.contains("still need to approve it"));
        let mut bytes = Vec::new();
        display(&question(QuestionReason::RetryPermission), &mut bytes).unwrap();
        let retry = String::from_utf8(bytes).unwrap();
        assert!(retry.contains("earlier outcome is unknown"));
        assert!(retry.contains("/yes could repeat its effects"));
        assert!(retry.contains(arguments));
        assert!(warning.contains(arguments));
        for (line, allow) in [("/yes r1 2 1 p1", true), ("/no r1 2 1 p1", false)] {
            assert!(rendered.lines().any(|s| s == line));
            assert!(warning.lines().any(|s| s == line));
            assert_eq!(
                command(line, 4, Some("r2")),
                Ok(Request::Decision {
                    id: 4,
                    run: "r1".into(),
                    act: 2,
                    revision: 1,
                    permission: "p1".into(),
                    allow,
                    refusal_reason: None,
                })
            );
        }
    }

    #[test]
    fn permission_fields_cannot_insert_lines_or_tabs() {
        let mut out = Vec::new();
        display(
            &Event::Permission {
                seq: 3,
                reason: QuestionReason::Permission,
                proposed: 1,
                run: "r\n".into(),
                act: 2,
                revision: 1,
                permission: "p\t".into(),
                call: "c\n".into(),
                tool: "write\t".into(),
                arguments: "a\n\tb".into(),
                reversible: false,
            },
            &mut out,
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "\nPermission requested for [c\\n] write\\t\n\
             Arguments: a\\n\\tb\n\
             /yes r\\n 2 1 p\\t\n\
             /no r\\n 2 1 p\\t\n"
        );
    }

    fn shown(text: &str) -> String {
        let mut out = Vec::new();
        display(
            &Event::Text {
                run: "1".into(),
                text: text.into(),
            },
            &mut out,
        )
        .unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn spaces_say_what_is_real_and_what_is_only_supposed() {
        let one = |reality: &str, by: &str| SpaceView {
            id: "what-if-1".into(),
            title: "The notice".into(),
            kind: "what_if".into(),
            reality: reality.into(),
            state: "finished".into(),
            opened_by: by.into(),
            latest: Some("Give notice.".into()),
            ..SpaceView::default()
        };
        let lines = space_lines(&[one("hypothetical", "judge"), one("fiction", "person")]);
        assert_eq!(
            lines,
            [
                "Hypothetical  finished: The notice (opened by itself)",
                "  what-if what-if-1",
                "  Give notice.",
                "Fiction  finished: The notice",
                "  what-if what-if-1",
                "  Give notice.",
            ]
        );
        assert!(space_lines(&[])[0].starts_with("No spaces."));
        assert!(matches!(
            command("/spaces", 7, None),
            Ok(Request::Spaces { id: 7 })
        ));
        assert!(command("/spaces open", 1, None).is_err());
    }

    #[test]
    fn an_answer_with_two_lines_has_two_lines() {
        assert_eq!(shown("First.\n\tSecond.\n"), "First.\n\tSecond.\n");
    }

    #[test]
    fn an_escape_sequence_is_still_shown_and_not_obeyed() {
        assert_eq!(shown("\u{1b}[2J"), "\\u{1b}[2J");
        assert_eq!(shown("a\rb"), "a\\rb");
    }

    #[test]
    fn history_preserves_layout_and_escapes_controls() {
        let mut out = Vec::new();
        display(
            &Event::History {
                id: 1,
                messages: vec![crate::protocol::VisibleMessage {
                    seq: None,
                    role: Role::Assistant,
                    text: "First.\n\tSecond.\r\x1b".into(),
                }],
                list: vec![WorkPart {
                    text: "Port\x1b".into(),
                    done: false,
                    evidence: "Its test fails.".into(),
                }],
            },
            &mut out,
        )
        .unwrap();
        assert_eq!(
            out,
            b"History (1 messages)\nAssistant: First.\n\tSecond.\\r\\u{1b}\nWork list\n  [ ] Port\\u{1b}: Its test fails.\n"
        );
    }

    #[test]
    fn streams_once_and_escapes_terminal_controls() {
        let mut out = io::BufWriter::new(Vec::new());
        for text in ["It'", "s ☃\x1b[2J\r\n"] {
            display(
                &Event::Text {
                    run: "r1".into(),
                    text: text.into(),
                },
                &mut out,
            )
            .unwrap();
            assert!(out.buffer().is_empty());
        }
        display(
            &Event::Done {
                seq: 1,
                run: "r1".into(),
                answer: "duplicate".into(),
            },
            &mut out,
        )
        .unwrap();
        assert_eq!(
            out.get_ref().as_slice(),
            "It's ☃\\u{1b}[2J\\r\n\n".as_bytes()
        );
    }
}
