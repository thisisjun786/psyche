// SPDX-License-Identifier: AGPL-3.0-only
//! One step of a scenario, done by this program itself in a conversation of its own. A step that
//! only reads or thinks runs in plan mode, which changes nothing.
use psys_method::studio::{Look, Looked, Probe};
use rustix::process::{Pid, Signal, kill_process};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicU64, Ordering},
};
use tokio::{
    io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader},
    process::{Child, Command},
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
    /// The person said yes to this tool for this step.
    pub allowed: bool,
    pub inputs: BTreeMap<&'a str, &'a str>,
    /// Steps whose results are missing because a dry run leaves them out.
    pub withheld: &'a [&'a str],
}

pub(super) enum Ended {
    Done(String),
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
}

/// Asks the program to stop when nobody waits for it any more. It stops its own tools first.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let id = self.0.id().and_then(|id| i32::try_from(id).ok());
        if let Some(pid) = id.and_then(Pid::from_raw) {
            let _ = kill_process(pid, Signal::TERM);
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
            .env_remove(crate::pieria::reports::ORIGIN)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if !ask.acts {
            command.args(["--mode", "plan"]);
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
        match self.ran(folder, session, ask, tokens).await {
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
        let child = match self.command(folder, session, ask)?.spawn() {
            Ok(child) => child,
            // Nothing ran.
            Err(error) => return Ok(Ended::Failed(format!("the step did not start: {error}"))),
        };
        let mut child = Running(child);
        let pipes = (
            child.0.stdin.take(),
            child.0.stdout.take(),
            child.0.stderr.take(),
        );
        let (Some(mut stdin), Some(stdout), Some(mut stderr)) = pipes else {
            unreachable!("all three are pipes")
        };
        let (mut answer, mut cause) = (String::new(), String::new());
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
        let status = child.0.wait().await?;
        let said = String::from_utf8_lossy(&said);
        for line in said.lines().filter(|line| !line.ends_with(" ready")) {
            cause += line;
            cause.push('\n');
        }
        let cause = cause.trim();
        Ok(match status.code() {
            Some(0) => Ended::Done(answer),
            // It was kept from changing something, and a try has to be.
            Some(6) if !ask.acts && !answer.is_empty() => Ended::Done(answer),
            Some(6) => Ended::Failed(format!("the step was not allowed to act. {cause}")),
            Some(7) | None => Ended::Unknown(cause.into()),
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
                allowed: false,
                inputs: look.inputs().clone(),
                withheld: look.withheld(),
            };
            let session = super::session(&self.name, look.step(), 1);
            let used = AtomicU64::new(0);
            match self.steps.run(&self.folder, &session, &ask, &used).await {
                Ended::Done(text) if text.trim().is_empty() => Err("it gave no result".into()),
                Ended::Done(text) => Ok(text),
                Ended::Failed(cause) | Ended::Unknown(cause) => Err(cause),
            }
        })
    }
}
