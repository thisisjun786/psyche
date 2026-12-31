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
    MAX_BATCH, MAX_CALLS, MAX_CHANGES, RunningScript, ScriptCall, ScriptReply, ScriptStep,
};
use psys_types::{Answer, Block, Call, ChildGrant, Entry, How as Outcome, Item, Stop};
use std::collections::BTreeMap;

/// Every batch is a turn of the session, and so is the end.
pub(super) const TURNS: u64 = MAX_CALLS as u64 + 2;
const RESTARTED: &str = "the session restarted while it ran, and a program cannot continue";

/// Marks the recorded end of a program that could not finish.
const FAILED: &str = "program failed";

/// A program that has started. Dropping it ends the program.
pub(super) type Program = Arc<tokio::sync::Mutex<Box<dyn RunningScript>>>;

struct Settled<'a> {
    tool: &'a str,
    args: &'a str,
    how: Outcome,
    text: &'a str,
}

/// The calls of this run that have a result, in the order of their proposal.
/// Every id in such a session is new.
fn settled(items: &[Item], run: RunId) -> Vec<Vec<Settled<'_>>> {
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
                        tool,
                        args,
                        how,
                        text,
                    })
                }
                _ => None,
            });
            calls.collect()
        })
        .collect()
}

impl Settled<'_> {
    /// A read that nobody saw finish changed nothing.
    fn uncertain(&self, classify: fn(&str) -> Kind) -> bool {
        matches!(self.how, Outcome::Unknown | Outcome::Cut) && classify(self.tool) != Kind::Read
    }

    fn reply(&self, tools: &[String], classify: fn(&str) -> Kind) -> ScriptReply {
        let mut text = self.text.to_owned();
        if self.how == Outcome::Blocked {
            let advice = match self.text {
                _ if self.tool == CODE_TOOL => "A program cannot run another one.".into(),
                "Not available now." => {
                    format!("A program can use these tools: {}.", tools.join(", "))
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
            ok: self.how == Outcome::Done,
            text,
            uncertain: self.uncertain(classify),
        }
    }
}

/// What the program may still ask for. A call beyond it never reaches the
/// journal, and the program can go on with what it has.
#[derive(Default)]
struct Budget {
    calls: usize,
    changes: BTreeMap<String, usize>,
    refused: usize,
}

impl Budget {
    fn take(&mut self, calls: &[ScriptCall], classify: fn(&str) -> Kind) -> Result<(), String> {
        let mut changes = self.changes.clone();
        for call in calls.iter().filter(|c| classify(&c.tool) != Kind::Read) {
            *changes.entry(call.tool.clone()).or_default() += 1;
        }
        let over = changes.iter().find(|(_, n)| **n > MAX_CHANGES);
        if self.calls + calls.len() > MAX_CALLS {
            Err(format!("The limit of {MAX_CALLS} calls is reached."))
        } else if let Some((tool, _)) = over {
            Err(format!(
                "The limit of {MAX_CHANGES} calls to {tool} is reached."
            ))
        } else {
            self.calls += calls.len();
            self.changes = changes;
            Ok(())
        }
    }
}

/// The next step that the journal has to hold.
async fn advance(
    running: &mut dyn RunningScript,
    mut replies: Vec<ScriptReply>,
    mut budget: Budget,
    classify: fn(&str) -> Kind,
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
        let Err(limit) = budget.take(calls, classify) else {
            return step;
        };
        budget.refused += 1;
        replies = calls
            .iter()
            .map(|_| ScriptReply {
                ok: false,
                text: format!("{limit} This call did not run."),
                uncertain: false,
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
fn ending(
    failed: Option<&str>,
    output: String,
    batches: &[Vec<Settled<'_>>],
    classify: fn(&str) -> Kind,
) -> String {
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
                .filter(|call| call.how == how && classify(call.tool) != Kind::Read)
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
        .filter(|call| call.uncertain(classify))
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

impl Driver {
    /// A program gets the tools of the session that wrote it. Each of its calls
    /// is judged on its own, so the program itself adds no authority.
    pub(super) fn script_grant(&self, call: &Call, opening: &Opening) -> Option<ChildGrant> {
        let parts = &self.app.parts;
        if opening.parent.is_some()
            || call.act.kind != Kind::Child
            || call.args.contains(psys_record::WITHDRAWN)
            || parts.external_tool.is_some()
            || parts.scripts.is_none()
        {
            return None;
        }
        let mut grant = opening.grant.clone();
        grant.tools.retain(|name| {
            !delegation::opens_session(name)
                && opening.tools.iter().any(|tool| tool.name == *name)
                && parts.child_hands.is_some()
                && (parts.child_tools)(name)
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
        let classify = self.app.parts.classify;
        let items = self.session.items()?;
        let batches = settled(items, self.session.run());
        let tools = &delegation::settings(items)?.grant.tools;
        let replies: Vec<_> = batches
            .last()
            .into_iter()
            .flatten()
            .map(|call| call.reply(tools, classify))
            .collect();
        let mut budget = Budget::default();
        for call in batches.iter().flatten() {
            budget.calls += 1;
            if classify(call.tool) != Kind::Read {
                *budget.changes.entry(call.tool.into()).or_default() += 1;
            }
        }
        let program = match (&self.program, &self.app.parts.scripts) {
            (Some(program), _) => Ok(program.clone()),
            (None, _) if !batches.is_empty() => Err(RESTARTED.to_owned()),
            (None, Some(scripts)) => scripts
                .start(code)
                .map(|program| Arc::new(tokio::sync::Mutex::new(program))),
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
                        let mut program = program.lock().await;
                        advance(&mut **program, replies, budget, classify).await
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
                if let Some((masked, blocked)) = psys_record::mask_answer(&answer) {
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
            ScriptStep::Done { output } => (None, output),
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

    async fn record_answer(&mut self, answer: Answer, event: Input) -> Result<(), Error> {
        let entry = Entry::Answer {
            request: self.run.attempt,
            attempt: 1,
            answer,
        };
        self.transition(event, vec![entry]).await
    }

    fn script_text(&self, failed: Option<&str>, output: String) -> Result<String, Error> {
        let batches = settled(self.session.items()?, self.session.run());
        Ok(ending(failed, output, &batches, self.app.parts.classify))
    }

    /// How the parent learns that its program ended, unless a stop hides it.
    pub(super) fn script_end(
        &self,
        why: &str,
        answer: Option<String>,
    ) -> Result<(String, Option<String>), Error> {
        let items = self.session.items()?;
        let run = self.session.run();
        let batches = settled(items, run);
        let classify = self.app.parts.classify;
        let failed = items.iter().any(|item| {
            item.run == run
                && matches!(&item.event, Entry::Answer { answer, .. }
                    if answer.native_stop.as_deref() == Some(FAILED))
        });
        let why = if why == "cut" {
            why
        } else if batches.iter().flatten().any(|c| c.uncertain(classify)) {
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
