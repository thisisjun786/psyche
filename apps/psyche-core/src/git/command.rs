// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche git`: what the person does with the repositories of this computer.
use super::{FILES, Server, failed, git, learned, outside, run};
use crate::{
    cli::Exit,
    files,
    program::Failure,
    words::{USAGE, Words, usage},
};
use psys_git_sync::checkout::ELSEWHERE;
use psys_storage::forge::{
    Ask, Caller, Hub, Kind, Threshold,
    folder::{self, Source},
    lfs_agent, router,
};
use serde_json::Value;
use std::{
    env,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    process::Stdio,
};

pub const HELP: &str = "\
Keep repositories, issues and pull requests on this computer
Usage:
  psyche git list               List the repositories
  psyche git create REPO [--kind KIND] [--from FOLDER_OR_URL]
                                KIND is code, desk, runs, inbox or research
  psyche git clone REPO FOLDER [--branch B]
                                Make a working folder. Again brings the origin
                                branches of that folder up to date
  psyche git push [FOLDER] [--repo REPO] [--branch B]
                                Send its commits, forward only
  psyche git branches REPO
  psyche git log REPO [PATH] [--at COMMIT] [--limit N]
  psyche git files REPO [FOLDER] [--at COMMIT]
  psyche git show REPO PATH [--at COMMIT]
  psyche git restore REPO COMMIT  Bring back what this commit deleted

  psyche git source SOURCE      Show the exact version that a memory of a research
                                document names, such as git:research/a.md/1@COMMIT
  psyche git unlearn SOURCE [--all]
                                Forget what was learned from that version, or with
                                --all from the document, now and later. The
                                document and its history stay as they are

  psyche git issue open REPO TITLE [--body TEXT] [--card CARD]
  psyche git issue list REPO [--all]
  psyche git issue show|close|reopen REPO NUMBER
  psyche git issue comment REPO NUMBER TEXT

  psyche git pull open REPO BRANCH TITLE [--body TEXT] [--base B] [--closes N]...
  psyche git pull list REPO [--all]
  psyche git pull show|diff|close|reopen REPO NUMBER
  psyche git pull check REPO NUMBER NAME --passed|--failed [--detail TEXT]
                                Record a check of its newest commit
  psyche git pull check REPO NUMBER NAME -- PROGRAM [ARGUMENT]...
                                Run one on a clean copy of that commit
  psyche git pull review REPO NUMBER COMMIT --approve|--changes [--note TEXT]
  psyche git pull merge REPO NUMBER COMMIT
  psyche git require REPO [CHECK]...
                                The checks that a merge needs. The name approval
                                asks for a review that approves the commit

  psyche git serve [--listen ADDRESS]
                                Let git and other programs use them
  psyche git pass NAME [--repo REPO] [--branch B]
                                Print a new pass once. It opens everything, one
                                repository, or one branch of it
  psyche git passes             List them
  psyche git revoke NAME        End one

  psyche git link REPO OWNER/REPOSITORY_OR_URL
  psyche git unlink REPO
  psyche git sync REPO [BRANCH]...
                                Bring branches in step with that other host
  psyche git publish REPO NUMBER [--confirmed-absent ID]  Offer a pull request on GitHub too
  psyche git checks REPO NUMBER   Record how its checks went there
  psyche git ask JSON           Any single question or order, as on the network

A file over 8 MiB stays out of the history. In a folder from psyche git clone you
work with the file itself, and its commits hold three lines that name it. The bytes
are beside the large files of conversations, or in the store that
PSYCHE_LARGE_FILES names. Git LFS works with serve and keeps its bytes there too.

Nothing here needs GitHub or a network. A merge takes the exact COMMIT that pull
show names. Its checks have to have passed, and a commit that came later blocks it
until it is checked too. Nobody has to approve it, unless require names approval.
pull show also lists the tests it changed or removed, with what its text says about
each.

Add --json to get the whole answer. The repositories are in PSYCHE_HOME, or with
the live data once PSYCHE_RECOVERY names it, and backups hold them too. They use
the database that PSYCHE_SEAT_POSTGRES names, or the managed one without it.

serve listens on 127.0.0.1:7435 unless --listen names another address. Use one on
a private network such as Tailscale, as the connection itself is not encrypted:
  git clone http://git@127.0.0.1:7435/git/REPO.git
The password is a pass. Jobs of psyche fleet need neither: see --repo there.

sync uses the sign-in that git has for the other host. It only adds commits there
and never replaces any. publish and checks use PSYCHE_GITHUB_TOKEN, GH_TOKEN or
the sign-in of gh.
";

const LISTEN: &str = "127.0.0.1:7435";
const FLAGS: [&str; 6] = [
    "--all",
    "--json",
    "--passed",
    "--failed",
    "--approve",
    "--changes",
];

/// # Errors
/// Names a wrong argument, or what the server refused.
pub fn execute(args: &[String], out: &mut impl Write) -> Result<Exit, Failure> {
    let [_, action, rest @ ..] = args else {
        return Err(usage(USAGE));
    };
    let words = Words::parse(rest, &FLAGS)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let ended = runtime.block_on(act(action, words, out));
    runtime.shutdown_background();
    ended
}

fn number(words: &mut Words) -> Result<i64, Failure> {
    let text = words.name()?;
    let number = text.trim_start_matches('#').parse().ok();
    number.ok_or_else(|| usage(format!("{text} is no number")))
}

/// One of two flags.
fn either(words: &mut Words, yes: &str, no: &str) -> Result<bool, Failure> {
    match (words.flag(yes), words.flag(no)) {
        (true, false) => Ok(true),
        (false, true) => Ok(false),
        _ => Err(usage(format!("give {yes} or {no}"))),
    }
}

fn state(words: &mut Words) -> Option<String> {
    (!words.flag("--all")).then(|| "open".to_owned())
}

fn limit(words: &mut Words) -> Result<Option<usize>, Failure> {
    Ok(Some(words.number("--limit", 20)? as usize))
}

/// What a command asks the server itself. `None` for the others.
fn question(action: &str, words: &mut Words) -> Result<Option<Ask>, Failure> {
    let ask = match action {
        "list" => Ask::Repositories {},
        "branches" => Ask::Branches {
            repo: words.name()?,
        },
        "log" => Ask::Log {
            repo: words.name()?,
            path: words.name().ok(),
            at: words.one("--at")?,
            limit: limit(words)?,
        },
        "files" => Ask::Files {
            repo: words.name()?,
            folder: words.name().ok(),
            at: words.one("--at")?,
        },
        "show" => Ask::Read {
            repo: words.name()?,
            path: words.name()?,
            at: words.one("--at")?,
        },
        "source" => Ask::Source {
            source: words.name()?,
        },
        "restore" => Ask::Restore {
            repo: words.name()?,
            commit: words.name()?,
        },
        "require" => Ask::Require {
            repo: words.name()?,
            checks: std::mem::take(&mut words.names),
        },
        "ask" => {
            let text = words.name()?;
            serde_json::from_str(&text).map_err(|error| usage(error.to_string()))?
        }
        "issue" => issue(words)?,
        "pull" if words.names.first().is_none_or(|name| name != "check") => {
            let action = words.name()?;
            pull(&action, words)?
        }
        _ => return Ok(None),
    };
    Ok(Some(ask))
}

fn issue(words: &mut Words) -> Result<Ask, Failure> {
    let (action, repo) = (words.name()?, words.name()?);
    Ok(match action.as_str() {
        "open" => Ask::OpenIssue {
            repo,
            title: words.name()?,
            body: words.one("--body")?.unwrap_or_default(),
            card: words.one("--card")?,
        },
        "list" => Ask::Issues {
            repo,
            state: state(words),
        },
        "comment" => Ask::Comment {
            repo,
            number: number(words)?,
            text: words.name()?,
        },
        "show" => Ask::Issue {
            repo,
            number: number(words)?,
        },
        "close" => Ask::Close {
            repo,
            number: number(words)?,
        },
        "reopen" => Ask::Reopen {
            repo,
            number: number(words)?,
        },
        _ => return Err(usage(USAGE)),
    })
}

fn pull(action: &str, words: &mut Words) -> Result<Ask, Failure> {
    let repo = words.name()?;
    Ok(match action {
        "open" => {
            let closes = words.all("--closes").into_iter().map(|text| {
                let number = text.trim_start_matches('#').parse();
                number.map_err(|_| usage(format!("{text} is no number")))
            });
            Ask::OpenPull {
                repo,
                closes: closes.collect::<Result<_, _>>()?,
                branch: words.name()?,
                title: words.name()?,
                body: words.one("--body")?.unwrap_or_default(),
                base: words.one("--base")?,
            }
        }
        "list" => Ask::Pulls {
            repo,
            state: state(words),
        },
        "show" => Ask::Pull {
            repo,
            number: number(words)?,
        },
        "diff" => Ask::Diff {
            repo,
            number: number(words)?,
        },
        "close" => Ask::Close {
            repo,
            number: number(words)?,
        },
        "reopen" => Ask::Reopen {
            repo,
            number: number(words)?,
        },
        "review" => Ask::Review {
            repo,
            number: number(words)?,
            commit: words.name()?,
            approve: either(words, "--approve", "--changes")?,
            note: words.one("--note")?.unwrap_or_default(),
        },
        "merge" => Ask::Merge {
            repo,
            number: number(words)?,
            commit: words.name()?,
        },
        _ => return Err(usage(USAGE)),
    })
}

/// The name that stands beside what the person does.
async fn owner() -> Caller {
    let here = Path::new(".");
    let name = run(here, &["config", "user.name"]).await.ok();
    let name = name.and_then(|out| String::from_utf8(out.stdout).ok());
    let name = name.map(|name| name.trim().to_owned());
    let name = name.filter(|name| !name.is_empty());
    Caller::owner(
        name.or_else(|| env::var("USER").ok())
            .unwrap_or_else(|| "owner".into()),
    )
}

fn absolute(folder: &str) -> Result<PathBuf, Failure> {
    Ok(std::path::absolute(folder)?)
}

async fn act(action: &str, mut words: Words, out: &mut impl Write) -> Result<Exit, Failure> {
    let json = words.flag("--json");
    if let Some(ask) = question(action, &mut words)? {
        words.done()?;
        let server = Server::open().await?;
        let value = server.service.ask(&owner().await, ask).await;
        show(out, &value.map_err(failed)?, json || action == "ask")?;
        return Ok(Exit::Success);
    }
    match action {
        "create" => {
            let (repo, kind) = (words.name()?, words.one("--kind")?);
            let from = words.one("--from")?;
            words.done()?;
            let kind = kind.as_deref().unwrap_or("code");
            let kind = Kind::parse(kind).ok_or_else(|| usage(format!("{kind} is no kind")))?;
            create(&repo, kind, from.as_deref()).await?;
            writeln!(out, "{repo}")?;
        }
        "clone" => {
            let (repo, folder) = (words.name()?, absolute(&words.name()?)?);
            let branch = words.one("--branch")?;
            words.done()?;
            let server = Server::open().await?;
            let made = server.clone(&repo, branch.as_deref(), &folder).await;
            show(out, &made.map_err(failed)?, json)?;
        }
        "push" => {
            let folder = absolute(&words.name().unwrap_or_else(|_| ".".into()))?;
            let (repo, branch) = (words.one("--repo")?, words.one("--branch")?);
            words.done()?;
            let server = Server::open().await?;
            let sent = server.push(&owner().await, &folder, repo, branch).await;
            show(out, &sent.map_err(failed)?, json)?;
        }
        "pull" => return check(words, out).await,
        "pass" => {
            let (name, repo, branch) =
                (words.name()?, words.one("--repo")?, words.one("--branch")?);
            words.done()?;
            let server = Server::open().await?;
            let db = server.service.connect().await.map_err(failed)?;
            let forge = &server.service.forge;
            let pass = forge.grant(&db, &name, repo.as_deref(), branch.as_deref());
            writeln!(out, "{}", pass.await.map_err(failed)?)?;
        }
        "passes" => {
            words.done()?;
            let server = Server::open().await?;
            let db = server.service.connect().await.map_err(failed)?;
            for pass in server.service.forge.passes(&db).await.map_err(failed)? {
                let repo = pass.repository.as_deref().unwrap_or("everything");
                let branch = pass.branch.as_deref().unwrap_or("-");
                writeln!(out, "{}  {repo}  {branch}", pass.name)?;
            }
        }
        "revoke" => {
            let name = words.name()?;
            words.done()?;
            let server = Server::open().await?;
            let db = server.service.connect().await.map_err(failed)?;
            server
                .service
                .forge
                .revoke(&db, &name)
                .await
                .map_err(failed)?;
            writeln!(out, "done")?;
        }
        "unlearn" => {
            let (source, all) = (words.name()?, words.flag("--all"));
            words.done()?;
            let server = Server::open().await?;
            let db = server.service.connect().await.map_err(failed)?;
            let version = server.service.forge.version_of(&db, &source).await;
            let version = version.map_err(failed)?;
            let gone = match all {
                true => vec![version.document()],
                // A memory from before its commit was rewritten has the older name.
                false => vec![version.source(), source],
            };
            learned::forget(&gone).await?;
            writeln!(out, "done")?;
        }
        "filter" => {
            words.done()?;
            let (folder, mut input) = (Path::new("."), io::stdin());
            let (source, most) = (source(folder).await, Threshold::default());
            folder::filter(folder, source.as_ref(), most, &mut input, out).await?;
        }
        "lfs-agent" => {
            words.done()?;
            let folder = Path::new(".");
            let source = source(folder).await;
            lfs_agent::answer(folder, source.as_ref(), io::stdin().lock(), out).await?;
        }
        "serve" => {
            let listen = words.one("--listen")?.unwrap_or_else(|| LISTEN.into());
            words.done()?;
            serve(&listen, out).await?;
        }
        "link" | "unlink" => {
            let repo = words.name()?;
            let to = match action {
                "link" => Some(words.name()?),
                _ => None,
            };
            words.done()?;
            let to = match to {
                Some(to) if to.starts_with("./") || to.starts_with("../") => {
                    Some(absolute(&to)?.to_string_lossy().into_owned())
                }
                to => to,
            };
            outside::link(&Server::open().await?, &repo, to.as_deref()).await?;
            writeln!(out, "done")?;
        }
        "sync" => {
            let repo = words.name()?;
            let branches = std::mem::take(&mut words.names);
            words.done()?;
            let (server, caller) = (Server::open().await?, owner().await);
            let mut there = outside::Outside::open(&server, &caller, &repo).await?;
            if branches.is_empty() {
                writeln!(out, "{}", there.sync(None).await?)?;
            }
            for branch in branches {
                writeln!(out, "{}", there.sync(Some(&branch)).await?)?;
            }
        }
        "publish" | "checks" => {
            let (repo, number) = (words.name()?, number(&mut words)?);
            let confirmed = if action == "publish" {
                words
                    .one("--confirmed-absent")?
                    .map(|id| {
                        id.parse()
                            .map_err(|_| usage("expected a numeric attempt ID"))
                    })
                    .transpose()?
            } else {
                None
            };
            words.done()?;
            let (server, caller) = (Server::open().await?, owner().await);
            let mut there = outside::Outside::open(&server, &caller, &repo).await?;
            if action == "publish" {
                writeln!(out, "{}", there.publish(number, confirmed).await?)?;
                return Ok(Exit::Success);
            }
            let (recorded, waiting) = there.checks(number).await?;
            writeln!(out, "recorded {recorded}")?;
            if !waiting.is_empty() {
                writeln!(out, "still running: {}", waiting.join(", "))?;
            }
        }
        _ => return Err(usage(USAGE)),
    }
    Ok(Exit::Success)
}

/// Where the large files of the folder are that Git works in. `None` if it is
/// no folder of this installation or of this job.
async fn source(folder: &Path) -> Option<Source> {
    let set = async |args: &[&str]| git(folder, &[&["config"], args].concat()).await.ok();
    if let Ok(hub) = env::var("PSYCHE_GIT_URL")
        && set(&["--get", "remote.origin.url"]).await.as_ref() == Some(&hub)
    {
        let pass = set(&["--get-urlmatch", "http.extraHeader", &hub]).await?;
        let pass = pass.strip_prefix("Authorization: Bearer ")?;
        return Some(Source::Hub(Hub::new(hub.parse().ok()?, pass.into())));
    }
    let data = set(&["--local", "--get", FILES]).await?;
    let store = files::store(Path::new(&data));
    let store = store.inspect_err(|Failure(_, why)| eprintln!("psyche: {why}"));
    Some(Source::Store(store.ok()?))
}

async fn create(repo: &str, kind: Kind, from: Option<&str>) -> Result<(), Failure> {
    let server = Server::open().await?;
    let mut db = server.service.connect().await.map_err(failed)?;
    // The server has no sign-in of its own. The person's Git brings it here.
    let fetched = tempfile::tempdir()?;
    let from = match from {
        Some(url) if !Path::new(url).is_dir() => {
            let dir = fetched.path().join("from.git");
            let to = dir.to_string_lossy();
            let args = ["clone", "--quiet", "--bare", "--", url, &to];
            git(fetched.path(), &args).await.map_err(failed)?;
            Some(to.into_owned())
        }
        from => from.map(ToOwned::to_owned),
    };
    let made = server
        .service
        .forge
        .create(&mut db, repo, kind, from.as_deref());
    made.await.map_err(failed)
}

/// Record how a check of the newest commit went, or run it first.
async fn check(mut words: Words, out: &mut impl Write) -> Result<Exit, Failure> {
    words.name()?;
    let (repo, number, name) = (words.name()?, number(&mut words)?, words.name()?);
    let program = std::mem::take(&mut words.program);
    let known = match program.is_empty() {
        true => Some(either(&mut words, "--passed", "--failed")?),
        false => None,
    };
    let mut detail = words.one("--detail")?.unwrap_or_default();
    words.done()?;
    let server = Server::open().await?;
    let mut db = server.service.connect().await.map_err(failed)?;
    let forge = &server.service.forge;
    let pull = forge.pull(&mut db, &repo, number).await.map_err(failed)?;
    let gone = || failed(format!("branch {} is gone", pull.branch));
    let commit = pull.head.clone().ok_or_else(gone)?;
    let passed = match known {
        Some(passed) => passed,
        None => {
            // What it found before counts no more, whatever happens now.
            let gone = forge.drop_check(&db, &repo, &commit, &name);
            gone.await.map_err(failed)?;
            let at = tempfile::tempdir()?;
            let work = at.path().join(&repo);
            let copied = server.copy(&mut db, &repo, Some(&pull.branch), &work);
            copied.await.map_err(failed)?;
            // The branch can have moved since.
            let switch = ["checkout", "--quiet", "--detach", &commit];
            git(&work, &switch).await.map_err(failed)?;
            // Standard output is this command's own answer.
            let mut check = tokio::process::Command::new(&program[0]);
            for name in ELSEWHERE {
                check.env_remove(name);
            }
            let ended = check
                .args(&program[1..])
                .current_dir(&work)
                .stdin(Stdio::null())
                .stdout(io::stderr())
                .kill_on_drop(true)
                .status()
                .await
                .map_err(|error| failed(format!("{}: {error}", program[0])))?;
            if detail.is_empty() {
                detail = format!("{}: {ended}", program.join(" "));
            }
            ended.success()
        }
    };
    let ask = Ask::Check {
        repo,
        commit: commit.clone(),
        name: name.clone(),
        passed,
        detail,
    };
    let done = server.service.ask(&owner().await, ask).await;
    done.map_err(failed)?;
    let word = if passed { "passed" } else { "failed" };
    writeln!(out, "{name} {word} at {commit}")?;
    Ok(if passed { Exit::Success } else { Exit::Failed })
}

async fn serve(listen: &str, out: &mut impl Write) -> Result<(), Failure> {
    let server = Server::open().await?;
    let listener = tokio::net::TcpListener::bind(listen).await;
    let listener =
        listener.map_err(|error| failed(format!("cannot listen on {listen}: {error}")))?;
    writeln!(out, "listening on {}", listener.local_addr()?)?;
    out.flush()?;
    let mut quit = crate::fleet::asked_to_quit()?;
    let asked = async move {
        let _ = quit.wait_for(|quit| *quit).await;
    };
    server.tidy();
    let app = router(server.service.clone(), None);
    axum::serve(listener, app)
        .with_graceful_shutdown(asked)
        .await?;
    Ok(())
}

/// Print an answer as a person reads it, or whole.
fn show(out: &mut impl Write, value: &Value, whole: bool) -> Result<(), Failure> {
    if whole {
        writeln!(out, "{value}")?;
        return Ok(());
    }
    // A file, exactly as it is.
    if let Some(text) = value["text"].as_str() {
        write!(out, "{text}")?;
        if !text.ends_with('\n') && io::stdout().is_terminal() {
            writeln!(out)?;
        }
        return Ok(());
    }
    if let Some(text) = value.as_str() {
        write!(out, "{text}")?;
        return Ok(());
    }
    match value.as_array() {
        Some(rows) => rows
            .iter()
            .try_for_each(|row| writeln!(out, "{}", brief(row)))?,
        None if value["title"].is_string() => item(out, value)?,
        None => {
            for (name, value) in value.as_object().into_iter().flatten() {
                writeln!(out, "{name}: {}", plain(value))?;
            }
        }
    }
    Ok(())
}

fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "-".into(),
        Value::Array(list) if list.iter().all(Value::is_string) => {
            let list: Vec<_> = list.iter().map(plain).collect();
            if list.is_empty() {
                "-".into()
            } else {
                list.join(", ")
            }
        }
        value => value.to_string(),
    }
}

/// One line of a list.
fn brief(row: &Value) -> String {
    let field = |name: &str| plain(&row[name]);
    if row["title"].is_string() {
        return format!("#{}  {}  {}", row["number"], field("state"), field("title"));
    }
    if row["message"].is_string() {
        let message = field("message");
        let first = message.lines().next().unwrap_or_default();
        return format!("{}  {}  {first}", field("commit"), field("author"));
    }
    let named = ["name", "kind", "branch", "commit", "version", "path"];
    let named = named.into_iter().filter(|name| row[*name].is_string());
    named.map(field).collect::<Vec<_>>().join("  ")
}

/// An issue or a pull request.
fn item(out: &mut impl Write, value: &Value) -> io::Result<()> {
    let field = |name: &str| plain(&value[name]);
    writeln!(
        out,
        "#{} {}  ({})",
        value["number"],
        field("title"),
        field("state")
    )?;
    if value["branch"].is_string() {
        writeln!(out, "{} into {}", field("branch"), field("base"))?;
        writeln!(out, "commit {}", field("head"))?;
    }
    if !field("body").is_empty() {
        writeln!(out, "\n{}", field("body"))?;
    }
    let rows = |name: &str| value[name].as_array().cloned().unwrap_or_default();
    for check in rows("checks") {
        let word = if check["passed"] == true {
            "passed"
        } else {
            "failed"
        };
        writeln!(
            out,
            "check {} {word}  {}",
            plain(&check["name"]),
            plain(&check["detail"])
        )?;
    }
    for verdict in rows("verdicts") {
        let word = if verdict["approved"] == true {
            "approved"
        } else {
            "asked for changes to"
        };
        let (who, commit) = (plain(&verdict["reviewer"]), plain(&verdict["commit"]));
        writeln!(out, "{who} {word} {commit}  {}", plain(&verdict["note"]))?;
    }
    for test in rows("changed_tests") {
        let (what, test, at) = (&test["change"], &test["test"], &test["location"]);
        writeln!(out, "test {} {}  {}", plain(test), plain(what), plain(at))?;
    }
    for remark in rows("remarks") {
        writeln!(
            out,
            "{}: {}",
            plain(&remark["author"]),
            plain(&remark["body"])
        )?;
    }
    for blocker in rows("blockers") {
        writeln!(out, "cannot merge: {}", plain(&blocker))?;
    }
    if value["merge_commit"].is_string() {
        writeln!(out, "merged as {}", field("merge_commit"))?;
    }
    Ok(())
}
