// SPDX-License-Identifier: AGPL-3.0-only
//! Drive a child session with a program instead of a model. Each batch the
//! program proposes is recorded as an answer with calls, so the reducer judges
//! and runs them like any other. The program sees nothing but their results.
use super::driver::Driver;
use super::stream::{Report, refusals};
use super::*;
use crate::children::script::CODE_TOOL;
use psys_loop::Event as Input;
use psys_outlets::script::{
    Fault, MAX_BATCH, MAX_CALLS, MAX_CHANGES, RunningScript, ScriptCall, ScriptReply, ScriptStep,
    StoreChanges,
};
use psys_outlets::signature;
use psys_types::{Answer, Block, Call, ChildGrant, Entry, How as Outcome, Item, Stop, structured};
use std::collections::{BTreeMap, HashSet};

/// Every batch is a turn of the session, and so is the end.
pub(super) const TURNS: u64 = MAX_CALLS as u64 + 2;
const RESTARTED: &str = "the session restarted while it ran, and a program cannot continue";

/// Bytes of a list of tools, and of a signature, in what a program is told.
const LIST: usize = 300;
const SIGNATURE: usize = 400;

/// Marks the recorded end of a program that could not finish.
const FAILED: &str = "program failed";

/// A program that has started. Dropping it ends the program.
#[derive(Clone)]
pub(super) struct Program {
    running: Arc<tokio::sync::Mutex<Box<dyn RunningScript>>>,
    /// Where each value came from that it could read from the start.
    known: Arc<BTreeMap<String, store::Origin>>,
}

struct Settled<'a> {
    id: &'a str,
    tool: &'a str,
    args: &'a str,
    how: Outcome,
    text: &'a str,
    kind: Kind,
}

/// The calls of this run that have a result, in the order of their proposal.
/// Every id in such a session is new.
fn settled<'a>(items: &'a [Item], run: RunId, parts: &Parts) -> Vec<Vec<Settled<'a>>> {
    let mut results = BTreeMap::new();
    for item in items.iter().filter(|item| item.run == run) {
        if let Entry::ToolResult { id, how, text, .. } | Entry::LateTool { id, how, text, .. } =
            &item.event
        {
            results.insert(id.as_str(), (*how, text.as_str()));
        }
    }
    let batches = items.iter().filter(|item| item.run == run);
    batches
        .filter_map(|item| match &item.event {
            Entry::Answer { answer, .. } if answer.end == Some(Stop::Calls) => Some(answer),
            _ => None,
        })
        .map(|answer| {
            let calls = answer.blocks.iter().filter_map(|block| match block {
                Block::Call { id, tool, args, .. } => {
                    let (how, text) = *results.get(id.as_str())?;
                    let args = &args.0;
                    Some(Settled {
                        id,
                        tool,
                        args,
                        how,
                        text,
                        kind: parts.kind(tool, args),
                    })
                }
                _ => None,
            });
            calls.collect()
        })
        .collect()
}

/// What a program is told beside the result of a call.
struct Told<'a> {
    opening: &'a Opening,
    /// See `Driver::unstarted`.
    unstarted: &'a HashSet<u64>,
}

impl Told<'_> {
    fn tools(&self) -> String {
        let mut list = String::new();
        for name in &self.opening.grant.tools {
            if list.len() + name.len() > LIST {
                list.push_str(", and others");
                break;
            }
            if !list.is_empty() {
                list.push_str(", ");
            }
            list.push_str(name);
        }
        list
    }

    /// How to call the tool, if the arguments do not fit its schema.
    fn expected(&self, call: &Settled<'_>) -> Option<String> {
        let tool = self.opening.tools.iter().find(|t| t.name == call.tool)?;
        let schema = serde_json::from_str(&tool.schema.0).ok()?;
        let fits = jsonschema::validator_for(&schema).ok()?;
        let args: serde_json::Value = serde_json::from_str(call.args).ok()?;
        (!fits.is_valid(&args)).then(|| signature::call(call.tool, &schema, SIGNATURE))
    }

    fn fault(&self, call: &Settled<'_>, details: Option<&str>) -> Fault {
        let fault = |code: &str, next_step: &str| Fault {
            code: code.into(),
            next_step: next_step.into(),
            effect_started: Some(false),
            ..Fault::default()
        };
        match call.how {
            Outcome::Blocked if call.tool == CODE_TOOL => {
                fault("nested_program", "Do the work in this program.")
            }
            Outcome::Blocked if call.text == delegation::UNAVAILABLE => {
                let external = call.tool.contains(structured::BETWEEN);
                if external
                    && self
                        .opening
                        .grant
                        .tools
                        .iter()
                        .any(|t| t == psys_types::CALL_TOOL)
                {
                    let step = r#"Call it as tools.call("call_tool", {name, arguments})."#;
                    return fault("unavailable_tool", step);
                }
                fault("unavailable_tool", "Use one of the tools it names.")
            }
            Outcome::Blocked if call.text == "Permission denied." => fault(
                "needs_approval",
                "End the program and make this call directly.",
            ),
            Outcome::Blocked if call.text == tasks::STRANDED => {
                fault("invalid_arguments", "Call it again without background.")
            }
            Outcome::Blocked => fault("refused", "Do not repeat it. Go on without this call."),
            // Nobody saw it end. A read can simply be repeated.
            Outcome::Unknown | Outcome::Cut if call.kind == Kind::Read => Fault {
                retryable: true,
                ..fault("interrupted", "Call it again.")
            },
            Outcome::Unknown | Outcome::Cut => Fault {
                effect_started: None,
                ..fault(
                    "uncertain",
                    "Check whether it took effect before you repeat it.",
                )
            },
            _ => {
                let started = !matches!(call.kind, Kind::Read)
                    && !act(call.id).is_some_and(|id| self.unstarted.contains(&id));
                if let Some(told) = details.and_then(declared) {
                    return told;
                }
                let effect_started = if started { None } else { Some(false) };
                if let Some(signature) = self.expected(call) {
                    return Fault {
                        effect_started,
                        expected_signature: Some(signature),
                        ..fault(
                            "invalid_arguments",
                            "Fix the arguments to fit expected_signature.",
                        )
                    };
                }
                let step = if started {
                    "Read the error. Check what changed before you repeat the call."
                } else {
                    "Read the error and change the call."
                };
                Fault {
                    effect_started,
                    ..fault("tool_failed", step)
                }
            }
        }
    }
}

/// The act that a program's call stands for.
fn act(id: &str) -> Option<u64> {
    id.strip_prefix("code-")?.parse().ok()
}

/// What the adapter of an external tool says about a failure.
fn declared(details: &str) -> Option<Fault> {
    #[derive(serde::Deserialize)]
    struct Details {
        code: String,
        retryable: bool,
        effect_started: Option<bool>,
        next_step: String,
        expected_signature: Option<String>,
    }
    let told: Details = serde_json::from_str(details).ok()?;
    Some(Fault {
        code: told.code,
        retryable: told.retryable,
        effect_started: told.effect_started,
        next_step: told.next_step,
        expected_signature: told.expected_signature,
    })
}

impl Settled<'_> {
    /// A read that nobody saw finish changed nothing.
    fn uncertain(&self) -> bool {
        matches!(self.how, Outcome::Unknown | Outcome::Cut) && self.kind != Kind::Read
    }

    fn reply(&self, told: &Told<'_>) -> ScriptReply {
        let parts = if structured::declares(self.tool) {
            structured::parts(self.text)
        } else {
            structured::Parts {
                text: self.text,
                ..Default::default()
            }
        };
        let ok = self.how == Outcome::Done;
        let mut text = parts.text.to_owned();
        if self.how == Outcome::Blocked {
            let advice = match self.text {
                _ if self.tool == CODE_TOOL => "A program cannot run another one.".into(),
                delegation::UNAVAILABLE => {
                    format!("A program can use these tools: {}.", told.tools())
                }
                "Permission denied." => {
                    "This call needs the person's approval, which a program cannot ask for. Make it directly.".into()
                }
                _ => String::new(),
            };
            if !advice.is_empty() {
                text = format!("{text} {advice}");
            }
        }
        ScriptReply {
            ok,
            text,
            data: parts.data.map(|data| Json(data.into())),
            warning: parts.warning.map(str::to_owned),
            uncertain: self.uncertain(),
            fault: (!ok).then(|| told.fault(self, parts.details)),
        }
    }
}

/// What the program may still ask for. A call beyond it never reaches the
/// journal, and the program can go on with what it has.
#[derive(Clone, Default)]
struct Budget {
    calls: usize,
    changes: BTreeMap<String, usize>,
    refused: usize,
}

impl Budget {
    /// An external tool counts under its own name, however it is called.
    fn change(&mut self, tool: &str, args: &str) -> (usize, String) {
        let name = risk::target(tool, args).0;
        let made = self.changes.entry(name.clone()).or_default();
        *made += 1;
        (*made, name)
    }

    fn take(&mut self, calls: &[ScriptCall], parts: &Parts) -> Result<(), String> {
        let mut next = self.clone();
        next.calls += calls.len();
        if next.calls > MAX_CALLS {
            return Err(format!("The limit of {MAX_CALLS} calls is reached."));
        }
        for call in calls {
            if parts.kind(&call.tool, &call.args.0) != Kind::Read {
                let (made, name) = next.change(&call.tool, &call.args.0);
                if made > MAX_CHANGES {
                    return Err(format!(
                        "The limit of {MAX_CHANGES} calls to {} is reached.",
                        crate::compact::clip(&name, 100)
                    ));
                }
            }
        }
        *self = next;
        Ok(())
    }
}

/// The next step that the journal has to hold.
async fn advance(
    running: &mut dyn RunningScript,
    mut replies: Vec<ScriptReply>,
    mut budget: Budget,
    parts: &Parts,
) -> ScriptStep {
    loop {
        let step = running.next(std::mem::take(&mut replies)).await;
        let ScriptStep::Calls(calls) = &step else {
            return step;
        };
        if calls.is_empty() || calls.len() > MAX_BATCH || budget.refused > MAX_CALLS {
            return ScriptStep::Failed {
                reason: "it kept making calls over its limit".into(),
                output: String::new(),
            };
        }
        let Err(limit) = budget.take(calls, parts) else {
            return step;
        };
        budget.refused += 1;
        replies = calls
            .iter()
            .map(|_| ScriptReply {
                ok: false,
                text: format!("{limit} This call did not run."),
                fault: Some(Fault {
                    code: "limit_reached".into(),
                    effect_started: Some(false),
                    next_step: "Return what you have and go on in another program.".into(),
                    ..Fault::default()
                }),
                ..ScriptReply::default()
            })
            .collect();
    }
}

fn shown(call: &Settled<'_>) -> String {
    const ARGS: usize = 200;
    format!(
        "{} {}",
        call.tool,
        crate::compact::clip(call.args, ARGS).replace('\n', " ")
    )
}

/// The text that the parent's model reads. It names every uncertain change,
/// whether or not the program looked at its result.
fn ending(failed: Option<&str>, output: String, batches: &[Vec<Settled<'_>>]) -> String {
    let calls = || batches.iter().flatten();
    let mut parts = Vec::new();
    if let Some(reason) = failed {
        parts.push(format!("The program failed: {reason}."));
        for (how, title) in [
            (Outcome::Done, "These changes were already made:"),
            // Such as a command that wrote a file before it failed.
            (
                Outcome::Failed,
                "These calls failed, but may have changed something first:",
            ),
        ] {
            let made: Vec<_> = calls()
                .filter(|call| call.how == how && call.kind != Kind::Read)
                .map(|call| format!("- {}", shown(call)))
                .collect();
            if !made.is_empty() {
                parts.push(format!("{title}\n{}", made.join("\n")));
            }
        }
    }
    if !output.is_empty() {
        parts.push(output);
    }
    let missed = calls().filter(|call| call.how != Outcome::Done).count();
    if missed > 0 {
        parts.push(format!(
            "[{missed} of {} tool calls did not succeed.]",
            calls().count()
        ));
    }
    let uncertain: Vec<_> = calls()
        .filter(|call| call.uncertain())
        .map(|call| format!("- {}", shown(call)))
        .collect();
    if !uncertain.is_empty() {
        parts.push(format!(
            "Nobody saw these calls finish. They may have taken effect, so check before you repeat them:\n{}",
            uncertain.join("\n")
        ));
    }
    if parts.is_empty() {
        parts.push("The program finished and returned nothing.".into());
    }
    parts.join("\n\n")
}

impl Parts {
    /// Whether a program may have this tool at all. It holds every result whole,
    /// so it has nothing to look back at.
    fn program_may(&self, tool: &str) -> bool {
        tool != psys_types::output::LOOK_BACK
            && ((self.child_tools)(tool) || (self.program_tools)(tool))
    }
}

impl Icarus {
    /// Whether this child session may use the tool, as a program or as a worker.
    pub(super) fn usable(&self, tool: &str) -> bool {
        match self.script {
            Some(_) => self.parts.program_may(tool),
            None => (self.parts.child_tools)(tool),
        }
    }
}

impl Driver {
    /// A program gets the tools of the session that wrote it. Each of its calls
    /// is judged on its own, so the program itself adds no authority.
    pub(super) fn script_grant(&self, call: &Call, opening: &Opening) -> Option<ChildGrant> {
        let parts = &self.app.parts;
        if opening.parent.is_some()
            || call.act.kind != Kind::Child
            || call.args.contains(psys_session_journal::WITHDRAWN)
            || parts.external_tool.is_some()
            || parts.scripts.is_none()
        {
            return None;
        }
        let mut grant = opening.grant.clone();
        grant.tools.retain(|name| {
            !delegation::opens_session(name)
                && opening.tools.iter().any(|tool| tool.name == *name)
                && (parts.child_hands.is_some() || parts.program_hands.is_some())
                && parts.program_may(name)
        });
        Some(grant)
    }

    /// Start the program or give it the results it waits for.
    pub(super) async fn step_script(&mut self, code: &str) -> Result<(), Error> {
        self.check_storage().await?;
        self.sync_withdrawals(None).await?;
        if self.stop.token.is_cancelled() {
            return Ok(());
        }
        let parts = self.app.parts.clone();
        let items = self.session.items()?;
        let batches = settled(items, self.session.run(), &parts);
        let told = Told {
            opening: delegation::settings(items)?,
            unstarted: &self.unstarted,
        };
        let replies: Vec<_> = batches
            .last()
            .into_iter()
            .flatten()
            .map(|call| call.reply(&told))
            .collect();
        let mut budget = Budget::default();
        for call in batches.iter().flatten() {
            budget.calls += 1;
            if call.kind != Kind::Read {
                budget.change(call.tool, call.args);
            }
        }
        let program = match (&self.program, &parts.scripts) {
            (Some(program), _) => Ok(program.clone()),
            (None, _) if !batches.is_empty() => Err(RESTARTED.to_owned()),
            (None, Some(scripts)) => {
                let (stored, known) = self.app.shelf.lock().expect("shelf").open();
                scripts.start(code, stored).map(|running| Program {
                    running: Arc::new(tokio::sync::Mutex::new(running)),
                    known: Arc::new(known),
                })
            }
            (None, None) => Err("programs are turned off".into()),
        };
        self.program = program.as_ref().ok().cloned();
        let (cancel, stop) = (self.cancel.clone(), self.stop.token.clone());
        self.flight = Some(tokio::spawn(async move {
            let failed = |reason| ScriptStep::Failed {
                reason,
                output: String::new(),
            };
            let step = async {
                match program {
                    Ok(program) => {
                        let mut program = program.running.lock().await;
                        advance(&mut **program, replies, budget, &parts).await
                    }
                    Err(reason) => failed(reason),
                }
            };
            Report::of_script(tokio::select! {
                biased;
                _ = cancel.cancelled() => failed("it was stopped".into()),
                _ = stop.cancelled() => failed("it was stopped".into()),
                step = step => step,
            })
        }));
        Ok(())
    }

    /// Record what the program asked for, or how it ended.
    pub(super) async fn script_returned(&mut self, step: ScriptStep) -> Result<(), Error> {
        if self.stop.token.is_cancelled() {
            return Ok(());
        }
        self.check_storage().await?;
        let attempt = self.run.attempt;
        let (failed, output) = match step {
            ScriptStep::Calls(calls) => {
                let first = self.run.acts.len();
                let kinds = calls
                    .iter()
                    .map(|call| self.kind(&call.tool, &call.args.0))
                    .collect();
                let blocks = calls.into_iter().enumerate().map(|(at, call)| Block::Call {
                    id: format!("code-{}", first + at),
                    item_id: None,
                    tool: call.tool,
                    args: call.args,
                });
                let answer = Answer {
                    blocks: blocks.collect(),
                    end: Some(Stop::Calls),
                    native_stop: None,
                };
                // The journal decides which calls it can hold as proposed.
                if let Some((masked, blocked)) = psys_session_journal::mask_answer(&answer) {
                    self.record_answer(masked, Input::Called { attempt, kinds })
                        .await?;
                    for (offset, cause) in refusals(&answer.blocks, &blocked) {
                        self.refused.insert((first + offset) as u64, cause);
                    }
                    return Ok(());
                }
                let reason = "it made a call that the journal cannot hold";
                (Some(reason.to_owned()), String::new())
            }
            ScriptStep::Done { mut output, store } => {
                if let Err(why) = self.keep(store) {
                    let space = if output.is_empty() { "" } else { "\n\n" };
                    output.push_str(&format!("{space}[The store did not change: {why}.]"));
                }
                (None, output)
            }
            ScriptStep::Failed { reason, output } => (Some(reason), output),
        };
        let text = self.script_text(failed.as_deref(), output)?;
        self.answer = Some(text.clone());
        let answer = Answer {
            blocks: vec![Block::Text(text)],
            end: Some(Stop::Done),
            native_stop: failed.map(|_| FAILED.into()),
        };
        self.record_answer(answer, Input::Answered { attempt })
            .await
    }

    /// Take over what a program that succeeded wants to keep.
    fn keep(&self, changes: StoreChanges) -> Result<(), &'static str> {
        let nothing = BTreeMap::new();
        let known = self.program.as_ref().map_or(&nothing, |p| &p.known);
        let origin = self.app.origin.clone();
        let mut shelf = self.app.shelf.lock().expect("shelf");
        shelf.commit(changes, origin, known)
    }

    /// What a program that this conversation starts at `seq` may hold: anything
    /// said or noted here so far.
    pub(super) fn origin(&self, seq: u64) -> Result<store::Origin, Error> {
        use crate::host::history::{known, sources, word_sources};
        let items = self.session.items()?;
        let known = known(items);
        let mut from: std::collections::BTreeSet<_> = sources(items, &known).into_iter().collect();
        from.extend(word_sources(&self.session, items, &known));
        Ok(store::Origin {
            calls: [seq].into(),
            from,
        })
    }

    async fn record_answer(&mut self, answer: Answer, event: Input) -> Result<(), Error> {
        let entry = Entry::Answer {
            request: self.run.attempt,
            attempt: 1,
            answer,
        };
        self.transition(event, vec![entry]).await
    }

    fn script_text(&self, failed: Option<&str>, output: String) -> Result<String, Error> {
        let batches = settled(self.session.items()?, self.session.run(), &self.app.parts);
        Ok(ending(failed, output, &batches))
    }

    /// How the parent learns that its program ended, unless a stop hides it.
    pub(super) fn script_end(
        &self,
        why: &str,
        answer: Option<String>,
    ) -> Result<(String, Option<String>), Error> {
        let items = self.session.items()?;
        let run = self.session.run();
        let batches = settled(items, run, &self.app.parts);
        let failed = items.iter().any(|item| {
            item.run == run
                && matches!(&item.event, Entry::Answer { answer, .. }
                    if answer.native_stop.as_deref() == Some(FAILED))
        });
        let why = if why == "cut" {
            why
        } else if batches.iter().flatten().any(|c| c.uncertain()) {
            "unknown"
        } else if failed {
            "failed"
        } else {
            why
        };
        let answer = match answer {
            None if why != "cut" => {
                Some(self.script_text(Some("the session could not go on"), String::new())?)
            }
            answer => answer,
        };
        Ok((why.into(), answer))
    }
}
