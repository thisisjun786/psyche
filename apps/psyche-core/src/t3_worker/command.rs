// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche t3 review`, `patch` and `recover`: give one task to the T3 Code of this
//! computer.
use super::{Code, Job, Outcome, T3Worker, code::LOG};
use crate::{
    cli::Exit,
    config,
    fleet::asked_to_quit,
    program::Failure,
    words::{USAGE, Words, usage},
};
use psys_fleet::key::fresh_id;
use psys_runtime::Stopped;
use psys_types::{Owner, SessionKey};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, DirBuilder, File},
    io::{Read, Write},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    time::Duration,
};

pub const ACTIONS: [&str; 3] = ["review", "patch", "recover"];

pub const HELP: &str = "\
Work with T3 Code
Usage:
  psyche t3 acp | psyche t3 mcp   Serve T3 Code over JSON-RPC on stdio
  psyche t3 review [OPTIONS] TASK Let the T3 Code of this computer look at the current
                                  folder, and print its report
  psyche t3 patch [OPTIONS] TASK  Let it make a change, and print that as a patch
  psyche t3 recover ID            End a task that was interrupted, and print what it
                                  had delivered before

Options:
  --id ID                         Name the task (default: a fresh name)
  --provider NAME --model MODEL   Choose both (default: what T3 Code uses)
  --option ID=VALUE               An option of the model. Repeat it for more
  --program PATH                  Another T3 Code than t3 on the PATH

T3 Code works with your sign-ins on a copy of the folder, with the changes that you have
not committed yet. Your own T3 Code and your files stay as they are. Apply a patch
yourself at the top of the repository:
  psyche t3 patch 'Fix the failing test' > change.diff && git apply change.diff
The task - reads it from standard input. Ctrl+C ends the work with everything it started.
Only a result that arrived whole before the end counts. To use the T3 Code of another
computer, give this command to psyche fleet assign.
";

/// What a recovery needs to know about the task.
#[derive(Serialize, Deserialize)]
struct Asked {
    patch: bool,
    project: PathBuf,
    code: Code,
}

fn failed(error: impl std::fmt::Display) -> Failure {
    Failure::new(Exit::Failed, error.to_string())
}

/// # Errors
/// Names a wrong argument, or why there is no result.
pub fn execute(args: &[String], out: &mut impl Write) -> Result<Exit, Failure> {
    let [_, action, rest @ ..] = args else {
        return Err(usage(USAGE));
    };
    let mut words = Words::parse(rest, &[])?;
    let home = config::home().map_err(|cause| Failure::new(Exit::Config, cause))?;
    let tasks = std::path::absolute(home)?.join("t3");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    if action == "recover" {
        let id = words.name()?;
        words.done()?;
        let folder = tasks.join(named(&id)?);
        let asked = fs::read(folder.join("task.json"))
            .map_err(|_| failed(format!("no task is called {id}")))?;
        let asked: Asked = serde_json::from_slice(&asked).map_err(failed)?;
        let worker = worker(&asked, &folder)?;
        let outcome = runtime
            .block_on(worker.recover(key(&id)?))
            .map_err(failed)?;
        return told(outcome, &id, &folder, out);
    }
    let id = match words.one("--id")? {
        Some(id) => id,
        None => fresh_id("t3").map_err(failed)?,
    };
    let folder = tasks.join(named(&id)?);
    let code = code(&mut words)?;
    let mut task = words.name()?;
    words.done()?;
    if task == "-" {
        task.clear();
        std::io::stdin().read_to_string(&mut task)?;
    }
    let asked = Asked {
        patch: action == "patch",
        project: std::env::current_dir()?.canonicalize()?,
        code,
    };
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&tasks)?;
    DirBuilder::new()
        .mode(0o700)
        .create(&folder)
        .map_err(|_| failed(format!("a task is called {id} already; see recover")))?;
    let mut file = File::create_new(folder.join("task.json"))?;
    file.write_all(&serde_json::to_vec(&asked).map_err(failed)?)?;
    file.sync_all()?;
    let worker = worker(&asked, &folder)?;
    let outcome = runtime.block_on(work(&worker, key(&id)?, task))?;
    told(outcome, &id, &folder, out)
}

fn named(id: &str) -> Result<&str, Failure> {
    let fits = psys_model_relay::label(id) && !id.starts_with('.');
    fits.then_some(id)
        .ok_or_else(|| usage("an ID takes letters, digits, dots, hyphens and underscores"))
}

fn key(id: &str) -> Result<SessionKey, Failure> {
    let owner = Owner::new("psyche", "local", "t3").ok_or_else(|| failed("no owner"))?;
    Ok(SessionKey {
        owner,
        name: id.into(),
    })
}

fn code(words: &mut Words) -> Result<Code, Failure> {
    let program = match words.one("--program")? {
        Some(path) => PathBuf::from(path),
        None => {
            let folders = std::env::var_os("PATH").unwrap_or_default();
            let mut found = std::env::split_paths(&folders).map(|folder| folder.join("t3"));
            found.find(|path| path.is_file()).ok_or_else(|| {
                let why = "T3 Code is not installed here; install it or name its t3 with --program";
                Failure::new(Exit::Config, why)
            })?
        }
    };
    let chosen = (words.one("--provider")?, words.one("--model")?);
    let mut options = match chosen {
        (None, None) => vec![],
        (Some(provider), Some(model)) => {
            vec!["--provider".into(), provider, "--model".into(), model]
        }
        _ => return Err(usage("give --provider and --model together")),
    };
    let more = words.all("--option");
    if options.is_empty() && !more.is_empty() {
        return Err(usage("an --option needs --provider and --model"));
    }
    for option in more {
        options.extend(["--option".into(), option]);
    }
    Ok(Code {
        program: std::path::absolute(program)?,
        options,
    })
}

fn worker(asked: &Asked, folder: &Path) -> Result<T3Worker, Failure> {
    let psyche = std::env::current_exe()?;
    let worker = T3Worker::code(&asked.project, &psyche, asked.code.clone(), folder)?;
    Ok(match asked.patch {
        true => worker.for_patch(),
        false => worker,
    })
}

async fn work(worker: &T3Worker, key: SessionKey, task: String) -> Result<Outcome, Failure> {
    let mut quit = asked_to_quit()?;
    let (own, text) = (key.clone(), task.clone());
    // The person typed this task, and nothing else is asked for.
    let allowed = move |who: &SessionKey, task: &str| *who == own && task == text;
    let (job, mut progress) = worker.dispatch(key, &task, allowed).await.map_err(failed)?;
    let result = job.finish();
    tokio::pin!(result);
    loop {
        tokio::select! {
            outcome = &mut result => return outcome.map_err(failed),
            Some(step) = progress.recv() => match step.percent {
                10 => eprintln!("psyche: the copy is ready"),
                20 => eprintln!("psyche: T3 Code works on it"),
                _ => {}
            },
            _ = quit.wait_for(|quit| *quit) => {
                eprintln!("psyche: stopping");
                stop(&job).await?;
                return result.await.map_err(failed);
            }
        }
    }
}

/// Until the last process is confirmed to be gone. Another Ctrl+C leaves at once.
async fn stop(job: &Job) -> Result<(), Failure> {
    while let Stopped::StillRunning(_) = job.cancel().await.map_err(failed)? {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Ok(())
}

fn told(outcome: Outcome, id: &str, folder: &Path, out: &mut impl Write) -> Result<Exit, Failure> {
    if let Outcome::Verified { text, .. } = outcome {
        out.write_all(text.as_bytes())?;
        if !text.ends_with('\n') {
            writeln!(out)?;
        }
        out.flush()?;
        return Ok(Exit::Success);
    }
    let logs = fs::read_dir(folder)?.flatten();
    let log = logs
        .map(|launch| launch.path().join("work").join(LOG))
        .find(|log| log.is_file());
    let Some(log) = log else {
        return Err(failed(format!("task {id} has no result")));
    };
    let said = String::from_utf8_lossy(&fs::read(&log)?).into_owned();
    let why = said
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("psyche: "));
    let why = why.unwrap_or("it was stopped or cut off");
    Err(failed(format!(
        "task {id} has no result: {why}. See {}",
        log.display()
    )))
}
