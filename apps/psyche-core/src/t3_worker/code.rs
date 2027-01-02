// SPDX-License-Identifier: AGPL-3.0-only
//! The worker process that turns one request into one run of T3 Code.
//!
//! It starts a T3 Code of its own, on a copy of the project, and ends it again. The
//! T3 Code that the person has open is never touched.
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read, Write},
    net::TcpListener,
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    process::{Child, Command, ExitCode, Stdio},
    thread,
    time::Duration,
};

pub(super) const ENTRY: &str = "--psyche-t3-code";
/// What T3 Code and Git said, for the person who wants to know why it failed.
pub(super) const LOG: &str = "log";
/// The copy of the project and the data of its T3 Code. They go with the run.
pub(super) const PASSING: [&str; 2] = ["tree", "t3"];
const LOOK: Duration = Duration::from_millis(100);

fn wrong(why: impl Into<String>) -> io::Error {
    io::Error::other(why.into())
}

/// Call this before anything else in the program. It answers only as the worker.
#[must_use]
pub fn entry() -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != ENTRY {
        return None;
    }
    let args: Option<Vec<_>> = args.map(|arg| arg.into_string().ok()).collect();
    let Err(error) = run(&args.unwrap_or_default()) else {
        return Some(ExitCode::SUCCESS);
    };
    if let Ok(mut log) = File::options().create(true).append(true).open(LOG) {
        let _ = writeln!(log, "psyche: {error}");
    }
    Some(ExitCode::FAILURE)
}

fn run(args: &[String]) -> io::Result<()> {
    let [program, project, options @ ..] = args else {
        return Err(wrong("no T3 Code is named"));
    };
    let mut line = String::new();
    io::stdin().read_to_string(&mut line)?;
    let request: Value = serde_json::from_str(&line)?;
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let params = &request["params"];
    let asked = (
        text(&request["id"]),
        text(&params["task"]),
        text(&params["outputs"][0]),
    );
    let (Some(id), Some(task), Some(output)) = asked else {
        return Err(wrong("the request cannot be read"));
    };
    let say = |message: Value| -> io::Result<()> {
        let mut out = io::stdout().lock();
        writeln!(out, "{message}")?;
        out.flush()
    };
    let at = |percent: u8| {
        say(json!({"jsonrpc":"2.0","method":"session/update",
            "params":{"id":id,"percent":percent}}))
    };
    at(1)?;
    let here = std::env::current_dir()?;
    let copy = Copy::of(Path::new(project), &here)?;
    at(10)?;
    let patch = output == "change.diff";
    let mut code = Code::start(program, &here, &copy.project)?;
    at(20)?;
    let reply = code.ask(&copy.project, &task, patch, options);
    code.end()?;
    let reply = reply?;
    at(90)?;
    let text = if patch { copy.change()? } else { reply };
    if text.trim().is_empty() {
        return Err(wrong(if patch {
            "T3 Code changed no file"
        } else {
            "T3 Code gave an empty report"
        }));
    }
    fs::write(&output, &text)?;
    say(json!({"jsonrpc":"2.0","id":id,
        "result":{"artifacts":[{"path":output,"text":text}]}}))
}

fn logged(command: &mut Command) -> io::Result<&mut Command> {
    let log = File::options().create(true).append(true).open(LOG)?;
    Ok(command.stderr(log))
}

fn output(command: &mut Command) -> io::Result<Vec<u8>> {
    let name = command.get_program().to_string_lossy().into_owned();
    let done = logged(command)?.stdin(Stdio::null()).output()?;
    match done.status.success() {
        true => Ok(done.stdout),
        false => Err(wrong(format!("{name} ended with {}", done.status))),
    }
}

fn git(folder: &Path) -> Command {
    let mut git = Command::new("git");
    git.arg("-C").arg(folder);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        git.env_remove(name);
    }
    git
}

fn trimmed(text: Vec<u8>) -> io::Result<String> {
    let text = String::from_utf8(text).map_err(io::Error::other)?;
    Ok(text.trim_end_matches('\n').to_owned())
}

/// The project as it is now, with the changes that are not committed yet.
struct Copy {
    tree: PathBuf,
    /// The folder of the project in it, which can be one of a repository.
    project: PathBuf,
    index: PathBuf,
    /// All files as Git knows them, before T3 Code starts.
    before: String,
}

impl Copy {
    fn of(project: &Path, here: &Path) -> io::Result<Self> {
        let tree = here.join(PASSING[0]);
        let top = git(project)
            .args(["rev-parse", "--show-toplevel"])
            .stderr(Stdio::null())
            .output()?;
        let mut known = Vec::new();
        let inside = if top.status.success() {
            let top = PathBuf::from(trimmed(top.stdout)?);
            known = clone(&top, &tree)?;
            project.strip_prefix(&top).map_err(io::Error::other)?
        } else {
            let mut copy = Command::new("cp");
            output(copy.arg("-a").arg("--").arg(project).arg(&tree))?;
            output(git(&tree).args(["init", "-q"]))?;
            Path::new("")
        };
        let mut copy = Self {
            project: tree.join(inside),
            index: here.join("index"),
            before: String::new(),
            tree,
        };
        copy.track(&known)?;
        copy.before = copy.files()?;
        Ok(copy)
    }

    fn git(&self) -> Command {
        let mut git = git(&self.tree);
        git.env("GIT_INDEX_FILE", &self.index);
        git
    }

    /// Follow these files, also where a rule says to ignore them.
    fn track(&self, files: &[u8]) -> io::Result<()> {
        let mut add = self.git();
        add.args(["update-index", "--add", "--remove", "-z", "--stdin"]);
        let mut add = logged(&mut add)?.stdin(Stdio::piped()).spawn()?;
        let told = add.stdin.take().ok_or_else(|| wrong("no input"))?;
        let told = { told }.write_all(files);
        let done = add.wait()?;
        if !done.success() {
            return Err(wrong(format!("git ended with {done}")));
        }
        told
    }

    /// The files that the copy itself tracks. The agent can have added one that a rule ignores.
    fn followed(&self) -> io::Result<Vec<u8>> {
        let list = ["ls-files", "-z", "--cached", "--deduplicate"];
        let files = output(git(&self.tree).args(list))?;
        let mut there = Vec::new();
        for file in files.split_inclusive(|byte| *byte == 0) {
            let name = Path::new(OsStr::from_bytes(&file[..file.len() - 1]));
            // A repository inside stays out, and `git add` sees what was deleted.
            if fs::symlink_metadata(self.tree.join(name)).is_ok_and(|kind| !kind.is_dir()) {
                there.extend_from_slice(file);
            }
        }
        Ok(there)
    }

    /// Everything that is tracked or not ignored, by a name that stays. The index
    /// of the copy itself is left as the agent sees it.
    fn files(&self) -> io::Result<String> {
        output(self.git().args(["add", "-A"]))?;
        trimmed(output(self.git().arg("write-tree"))?)
    }

    /// What is different now, whether the agent committed it or not.
    fn change(&self) -> io::Result<String> {
        self.track(&self.followed()?)?;
        let after = self.files()?;
        let mut diff = self.git();
        diff.args(["diff", "--binary", "--no-color", "--no-ext-diff"])
            .args(["--no-textconv", "--src-prefix=a/", "--dst-prefix=b/"])
            .args([&self.before, &after]);
        String::from_utf8(output(&mut diff)?)
            .map_err(|_| wrong("the change holds text that is not UTF-8"))
    }
}

/// The history comes by reference, so that a large one costs nothing. The copy
/// knows no remote, and a push of the agent cannot reach the project. Returns the
/// names of the files in it, each with a zero byte after it.
fn clone(top: &Path, tree: &Path) -> io::Result<Vec<u8>> {
    let mut clone = Command::new("git");
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        clone.env_remove(name);
    }
    clone.args(["clone", "-q", "--shared", "--no-checkout", "--"]);
    output(clone.arg(top).arg(tree))?;
    output(git(tree).args(["remote", "remove", "origin"]))?;
    exclusions(top, tree)?;
    let list = ["ls-files", "-z", "--cached", "--others", "--deduplicate"];
    let files = output(git(top).args(list).arg("--exclude-standard"))?;
    let mut copied = Vec::new();
    for file in files
        .split(|byte| *byte == 0)
        .filter(|file| !file.is_empty())
    {
        let name = file;
        let file = Path::new(OsStr::from_bytes(file));
        let (from, to) = (top.join(file), tree.join(file));
        // A deleted file stays deleted, and a repository inside stays out.
        let Ok(kind) = fs::symlink_metadata(&from) else {
            continue;
        };
        if kind.is_dir() {
            continue;
        }
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)?;
        }
        if kind.is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(&from)?, &to)?;
        } else {
            fs::copy(&from, &to)?;
        }
        copied.extend_from_slice(name);
        copied.push(0);
    }
    let mut head = git(tree);
    head.args(["rev-parse", "-q", "--verify", "HEAD"]);
    // A repository without a commit has nothing to compare with.
    if head.stdout(Stdio::null()).status()?.success() {
        output(git(tree).args(["reset", "-q"]))?;
    }
    Ok(copied)
}

/// What only this repository ignores, without a file of its own in the tree. A clone leaves it out.
fn exclusions(top: &Path, tree: &Path) -> io::Result<()> {
    let listed = ["rev-parse", "--path-format=absolute", "--git-path"];
    let listed = trimmed(output(git(top).args(listed).arg("info/exclude"))?)?;
    if Path::new(&listed).is_file() {
        let info = tree.join(".git/info");
        fs::create_dir_all(&info)?;
        fs::copy(listed, info.join("exclude"))?;
    }
    let mut named = git(top);
    named.args(["config", "--local", "--type=path", "core.excludesFile"]);
    let named = named.stderr(Stdio::null()).output()?;
    if named.status.success() {
        let file = top.join(trimmed(named.stdout)?);
        output(git(tree).args(["config", "core.excludesFile"]).arg(file))?;
    }
    Ok(())
}

/// A T3 Code with data of its own. It uses the sign-ins of the user.
struct Code<'a> {
    program: &'a str,
    data: PathBuf,
    server: Child,
}

fn t3(program: &str) -> Command {
    let mut t3 = Command::new(program);
    // Inside another T3 Code these name its data and its thread.
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("T3CODE_") {
            t3.env_remove(name);
        }
    }
    t3
}

impl<'a> Code<'a> {
    fn start(program: &'a str, here: &Path, project: &Path) -> io::Result<Self> {
        let data = here.join(PASSING[1]);
        fs::create_dir(&data)?;
        // Free now, and nobody else is likely to take it within the next moment.
        let port = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
        let log = File::options().create(true).append(true).open(LOG)?;
        let mut serve = t3(program);
        serve.args(["serve", "--host", "127.0.0.1", "--no-browser"]);
        serve.arg("--port").arg(port.to_string());
        serve.arg("--base-dir").arg(&data).arg(project);
        let server = logged(&mut serve)?.stdin(Stdio::null()).stdout(log);
        let server = server
            .spawn()
            .map_err(|error| wrong(format!("{program}: {error}")))?;
        let mut code = Self {
            program,
            data,
            server,
        };
        while !code.data.join("userdata/server-runtime.json").exists() {
            if let Some(status) = code.server.try_wait()? {
                return Err(wrong(format!("t3 serve ended with {status}")));
            }
            thread::sleep(LOOK);
        }
        Ok(code)
    }

    /// Give it the task and wait until it is done. Returns its report.
    fn ask(
        &mut self,
        project: &Path,
        task: &str,
        patch: bool,
        options: &[String],
    ) -> io::Result<String> {
        let mut add = t3(self.program);
        add.args(["project", "add", "--base-dir"]).arg(&self.data);
        output(add.arg(project))?;
        let schema = self.data.join("report.json");
        let shape = json!({"type":"object","additionalProperties":false,
            "required":["text"],"properties":{"text":{"type":"string"}}});
        fs::write(&schema, shape.to_string())?;
        let mut start = t3(self.program);
        start.args(["thread", "start", "--wait", "--json", "--base-dir"]);
        start.arg(&self.data).args(options);
        let task = if patch {
            format!("{task}\n\nMake the change in this folder. Nobody can answer a question.")
        } else {
            start.arg("--output-schema").arg(&schema);
            format!(
                "{task}\n\nChange no file. Give the whole report in `text`, as Markdown. \
                 Nobody can answer a question."
            )
        };
        start.arg(project).arg("-").stdin(Stdio::piped());
        let mut asked = logged(&mut start)?.stdout(Stdio::piped()).spawn()?;
        asked
            .stdin
            .take()
            .ok_or_else(|| wrong("no input"))?
            .write_all(task.as_bytes())?;
        let done = asked.wait_with_output()?;
        File::options()
            .append(true)
            .open(LOG)?
            .write_all(&done.stdout)?;
        match done.status.code() {
            Some(0) => {}
            Some(2) => return Err(wrong("T3 Code waits for an answer that nobody can give")),
            _ => return Err(wrong(format!("T3 Code failed with {}", done.status))),
        }
        let run = String::from_utf8_lossy(&done.stdout);
        let run = run.lines().rev().find_map(|line| {
            let run: Value = serde_json::from_str(line).ok()?;
            run.is_object().then_some(run)
        });
        let run = run.ok_or_else(|| wrong("T3 Code gave no result"))?;
        if run["status"] != "completed" {
            return Err(wrong(format!("the run of T3 Code is {}", run["status"])));
        }
        let text = if patch {
            &run["reply"]
        } else {
            &run["output"]["text"]
        };
        let text = text.as_str();
        text.map(str::to_owned)
            .ok_or_else(|| wrong("T3 Code gave no report"))
    }

    /// What its server leaves behind ends with this worker.
    fn end(mut self) -> io::Result<()> {
        self.server.kill()?;
        self.server.wait().map(drop)
    }
}
