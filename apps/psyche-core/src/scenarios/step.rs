// SPDX-License-Identifier: AGPL-3.0-only
//! One step of a scenario, done by this program itself in a conversation of its own. A step that
//! only reads or thinks runs in plan mode, which changes nothing.
use crate::hands::classify;
use psys_method::studio::{Look, Looked, Probe};
use psys_outlets::BoxFuture;
use psys_types::Kind;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    os::unix::process::ExitStatusExt as _,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};
use tokio::{
    io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader},
    process::{Child, Command},
    sync::watch,
};

/// Set for the conversation of a step, which gets no scenarios of its own.
pub(crate) const INSIDE: &str = "PSYCHE_SCENARIO_STEP";

/// What one step is asked.
pub(super) struct Ask<'a> {
    /// In the words of the person.
    pub task: &'a str,
    pub tool: Option<&'a str>,
    /// Whether it may change something.
    pub acts: bool,
    /// It acts outside, where only the end of a call of its tool shows that something happened.
    pub outward: bool,
    /// The person said yes to this tool for this step.
    pub allowed: bool,
    pub inputs: BTreeMap<&'a str, &'a str>,
    /// Steps whose results are missing because a dry run leaves them out.
    pub withheld: &'a [&'a str],
}

pub(super) enum Ended {
    Done {
        text: String,
        /// What shows that an act outside happened.
        receipt: Option<String>,
    },
    Failed(String),
    /// Nobody knows what it did.
    Unknown(String),
}

/// Where steps run.
#[derive(Clone)]
pub(super) struct Steps {
    /// The folder that keeps their conversations.
    pub sessions: PathBuf,
    /// The model and effort of the conversation that runs them, empty where it names none.
    pub model: (String, String),
    pub ending: Ending,
}

#[derive(Default)]
struct Left {
    /// Programs that were asked to stop and have not ended.
    open: usize,
    /// One of them ended without a word about its tools.
    unsure: bool,
}

/// The steps that nobody waits for any more, until their programs are gone.
#[derive(Clone, Default)]
pub(super) struct Ending(watch::Sender<Left>);

impl Ending {
    /// Wait until they are gone, and say whether their tools are too.
    pub fn over(&self) -> BoxFuture<'static, bool> {
        let mut left = self.0.subscribe();
        Box::pin(async move {
            let over = left.wait_for(|left| left.open == 0).await;
            over.is_ok_and(|left| !left.unsure)
        })
    }

    /// Keep `held` until they are gone.
    pub fn hold(&self, held: impl Send + 'static) {
        if self.0.borrow().open == 0 {
            return;
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let over = self.over();
            runtime.spawn(async move {
                over.await;
                drop(held);
            });
        }
    }
}

/// Whether the program said that its tools are gone. It exits with 1 if it could not stop them.
fn clean(status: ExitStatus) -> bool {
    // The signal ends it only before it began.
    status.signal() == Some(Signal::TERM.as_raw()) || status.code().is_some_and(|code| code != 1)
}

/// Asks the program to stop when nobody waits for it any more. It stops its own tools first.
struct Running {
    /// Here until the drop.
    child: Option<Child>,
    ending: Ending,
}

impl Drop for Running {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let id = child.id().and_then(|id| i32::try_from(id).ok());
        let Some(pid) = id.and_then(Pid::from_raw) else {
            return;
        };
        let _ = kill_process(pid, Signal::TERM);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let ending = self.ending.clone();
            ending.0.send_modify(|left| left.open += 1);
            runtime.spawn(async move {
                let gone = child.wait().await.is_ok_and(clean);
                ending.0.send_modify(|left| {
                    left.open -= 1;
                    left.unsure |= !gone;
                });
            });
        }
    }
}

/// Under the result of a step whose tool could act and was only used to look.
const LOOKED: &str = "\n\n(The calls of this step only looked. Nothing was changed.)";

/// What the program said about its calls.
#[derive(Default)]
struct Calls {
    /// They may have changed something, whatever the program says at its end.
    acted: BTreeSet<String>,
    looks: BTreeSet<String>,
    /// Tools of external servers, by the calls that reach them.
    named: BTreeMap<String, String>,
    /// Calls of the tool of this step that did what they were asked.
    done: Vec<String>,
    /// The same for those that only looked.
    seen: Vec<String>,
}

impl Calls {
    /// Take in the start or the end of a call.
    fn hear(&mut self, event: &Value, wanted: Option<&str>) {
        let text = |name: &str| event[name].as_str().unwrap_or_default();
        let (call, tool) = (text("call"), text("tool"));
        if event["looks"] == true {
            self.looks.insert(call.to_owned());
        }
        if let Some(name) = event["called"].as_str() {
            self.named.insert(call.to_owned(), name.to_owned());
        }
        let tool = self.named.get(call).map_or(tool, String::as_str);
        let did = event["outcome"] == "done" && Some(tool) == wanted;
        if self.looks.contains(call) || classify(tool) == Kind::Read {
            if did {
                self.seen.push(call.to_owned());
            }
            return;
        }
        if event["outcome"] == "blocked" {
            self.acted.remove(call);
            return;
        }
        self.acted.insert(call.to_owned());
        if did {
            self.done.push(call.to_owned());
        }
    }

    fn only_looked(&self) -> bool {
        self.acted.is_empty() && !self.seen.is_empty()
    }

    /// The calls that show that the step happened. A look shows it only if nothing else was tried.
    fn proof(&self) -> Option<&[String]> {
        match self.only_looked() {
            true => Some(&self.seen),
            false => Some(self.done.as_slice()).filter(|done| !done.is_empty()),
        }
    }
}

fn words(ask: &Ask<'_>) -> String {
    let mut text = String::from(
        "You do one step of a scenario that runs without the person. Nobody reads along or \
         answers a question. Answer with the result of this step alone, without a greeting or \
         a comment.\n\n",
    );
    text += &format!("The step: {}\n", ask.task);
    match ask.tool {
        Some(tool) => text += &format!("Use the tool {tool} for it.\n"),
        None => text += "It needs no tool.\n",
    }
    if ask.outward {
        text += "Call it yourself. The step only counts as done once such a call has done it.\n";
    }
    if !ask.withheld.is_empty() {
        let names = ask.withheld.join(", ");
        text += &format!("This is a try, so these steps did not run: {names}.\n");
    }
    for (step, result) in &ask.inputs {
        text += &format!("\nThe result of the step {step}:\n{result}\n");
    }
    text
}

impl Steps {
    fn command(&self, folder: &Path, session: &str, ask: &Ask<'_>) -> std::io::Result<Command> {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args(["run", "--jsonl", "--stdin", "--engines", "none"])
            .args(["--session", session, "--sessions"])
            .arg(&self.sessions)
            .current_dir(folder)
            .env(INSIDE, "1")
            // Ctrl-C in a terminal reaches it only from here. A second signal would cut short how
            // it ends its tools.
            .process_group(0)
            .env_remove(crate::pieria::reports::ORIGIN)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if !ask.acts {
            command.args(["--mode", "plan"]);
        }
        if ask.outward {
            // A call from inside a program would leave no receipt here.
            command.env(psys_kit::code_mode::SWITCH, "off");
        }
        let (model, effort) = &self.model;
        for (flag, value) in [("--model", model), ("--effort", effort)] {
            if !value.is_empty() {
                command.args([flag, value]);
            }
        }
        if let Some(tool) = ask.tool.filter(|_| ask.allowed) {
            command.args(["--allow", tool]);
        }
        Ok(command)
    }

    /// Do it, and add the tokens it took to `tokens`.
    pub async fn run(
        &self,
        folder: &Path,
        session: &str,
        ask: &Ask<'_>,
        tokens: &AtomicU64,
    ) -> Ended {
        let ran = self.ran(folder, session, ask, tokens).await;
        if ran.is_err() {
            self.ending.over().await;
        }
        match ran {
            Ok(ended) => ended,
            Err(error) if ask.acts => Ended::Unknown(error.to_string()),
            Err(error) => Ended::Failed(error.to_string()),
        }
    }

    async fn ran(
        &self,
        folder: &Path,
        session: &str,
        ask: &Ask<'_>,
        tokens: &AtomicU64,
    ) -> std::io::Result<Ended> {
        let mut child = match self.command(folder, session, ask)?.spawn() {
            Ok(child) => child,
            // Nothing ran.
            Err(error) => return Ok(Ended::Failed(format!("the step did not start: {error}"))),
        };
        let pipes = (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let mut running = Running {
            child: Some(child),
            ending: self.ending.clone(),
        };
        let (Some(mut stdin), Some(stdout), Some(mut stderr)) = pipes else {
            unreachable!("all three are pipes")
        };
        let (mut answer, mut cause) = (String::new(), String::new());
        let mut calls = Calls::default();
        let asking = async {
            // One that ended early says why by itself.
            let _ = stdin.write_all(words(ask).as_bytes()).await;
            drop(stdin);
        };
        let reading = async {
            let mut lines = BufReader::new(stdout).lines();
            while let Some(line) = lines.next_line().await? {
                let Ok(event) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                match event["type"].as_str() {
                    Some("tool_started" | "tool_ended") => calls.hear(&event, ask.tool),
                    Some("done") => answer = event["answer"].as_str().unwrap_or_default().into(),
                    Some("usage") => {
                        let parts = ["plain", "read", "written", "output"];
                        let all = parts.iter().filter_map(|part| event[*part].as_u64());
                        tokens.fetch_add(all.sum(), Ordering::Relaxed);
                    }
                    _ => {}
                }
            }
            Ok::<_, std::io::Error>(())
        };
        let mut said = Vec::new();
        let (read, _, ()) = tokio::join!(reading, stderr.read_to_end(&mut said), asking);
        read?;
        let Some(child) = &mut running.child else {
            unreachable!("only the drop takes it")
        };
        let status = child.wait().await?;
        let said = String::from_utf8_lossy(&said);
        for line in said.lines().filter(|line| !line.ends_with(" ready")) {
            cause += line;
            cause.push('\n');
        }
        let cause = cause.trim();
        let proof = calls.proof();
        let receipt = proof.map(|calls| format!("{session}/{}", calls.join(",")));
        let acted = !calls.acted.is_empty();
        if ask.outward && calls.only_looked() {
            // The steps after this one and the person must not take it for an act.
            answer += LOOKED;
        }
        let done = |text| Ended::Done { text, receipt };
        Ok(match status.code() {
            // What the model says about an act is no proof of it.
            Some(0) if ask.outward && proof.is_none() => {
                let tool = ask.tool.unwrap_or_default();
                let why = format!("no call of {tool} shows that it happened. It said: {answer}");
                match acted {
                    false => Ended::Failed(why),
                    true => Ended::Unknown(why),
                }
            }
            Some(0) => done(answer),
            // It was kept from changing something, and a try has to be.
            Some(6) if !ask.acts && !answer.is_empty() => done(answer),
            Some(7) | None => Ended::Unknown(cause.into()),
            // A new try would do it again.
            Some(_) if ask.acts && acted => Ended::Unknown(cause.into()),
            Some(6) => Ended::Failed(format!("the step was not allowed to act. {cause}")),
            Some(_) => Ended::Failed(cause.into()),
        })
    }
}

/// Goes through a scenario without changing anything.
pub(super) struct Trying {
    pub steps: Steps,
    pub folder: PathBuf,
    /// Begins the names of its conversations.
    pub name: String,
}

impl Probe for Trying {
    fn look<'a>(&'a self, look: Look<'a>) -> Looked<'a> {
        Box::pin(async move {
            let ask = Ask {
                task: look.task(),
                tool: look.tool(),
                acts: false,
                outward: false,
                allowed: false,
                inputs: look.inputs().clone(),
                withheld: look.withheld(),
            };
            let session = super::session(&self.name, look.step(), 1);
            let used = AtomicU64::new(0);
            match self.steps.run(&self.folder, &session, &ask, &used).await {
                Ended::Done { text, .. } if text.trim().is_empty() => {
                    Err("it gave no result".into())
                }
                Ended::Done { text, .. } => Ok(text),
                Ended::Failed(cause) | Ended::Unknown(cause) => Err(cause),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Calls of the browser, each with whether it only looks and how it ended.
    fn calls(all: &[(&str, bool, &str)]) -> Calls {
        let mut calls = Calls::default();
        for (call, looks, outcome) in all {
            let begun = json!({"type":"tool_started","call":call,"tool":"browser","looks":looks});
            let over = json!({"type":"tool_ended","call":call,"tool":"browser","outcome":outcome});
            calls.hear(&begun, Some("browser"));
            calls.hear(&over, Some("browser"));
        }
        calls
    }

    #[test]
    fn a_look_completes_a_step_that_only_looked_and_proves_no_act() {
        let looked = calls(&[("look", true, "done")]);
        assert!(looked.only_looked());
        assert_eq!(looked.proof().unwrap(), ["look"]);

        // A press that failed may still have done something, and the look does not show what.
        let pressed = calls(&[("look", true, "done"), ("press", false, "failed")]);
        assert!(!pressed.only_looked() && pressed.proof().is_none());
        assert_eq!(pressed.acted.len(), 1);

        let pressed = calls(&[("look", true, "done"), ("press", false, "done")]);
        assert!(!pressed.only_looked());
        assert_eq!(pressed.proof().unwrap(), ["press"]);

        let nothing = calls(&[("look", true, "failed"), ("press", false, "blocked")]);
        assert!(nothing.proof().is_none() && nothing.acted.is_empty());
    }
}
