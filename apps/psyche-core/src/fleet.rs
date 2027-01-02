// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche fleet` and `psyche worker`: attach other computers and give them work.
//!
//! Commands of the owner write to the hub's file directly, so they work whether
//! or not the hub is serving. Nothing here runs unless somebody asks for it.
mod inputs;
mod ledger;
mod lend;

use crate::{
    cli::Exit,
    config,
    hub::Offered,
    program::Failure,
    words::{USAGE, Words, usage},
};
use inputs::{Cache, Desk, Inputs};
use lend::{Lender, Lending, Loan, Place};
use psys_fleet::{
    BoxFuture, Error,
    http::{HttpLink, router, serve_app},
    hub::{Hub, Inbox, LOCAL},
    key::{Digest, Token, fresh_id},
    process::{Processes, Program},
    records::*,
    spool::{self, Spool},
    tls::Certificate,
    worker::{Pace, Quit, Worker, join},
};
use serde_json::{Value, json};
use std::{
    fs::{DirBuilder, File},
    io::{self, IsTerminal, Read, Write},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
    sync::watch,
};

pub const HELP: &str = "\
Give work to other computers
Usage:
  psyche fleet serve [--listen ADDRESS] [--slots N] [--cache GIB] [--no-local]
                    [--no-models]
                                Answer workers and work on this computer too
  psyche fleet invite [--name NAME] [--label KEY=VALUE]... [--minutes N]
                                Print a token that lets one computer join
  psyche fleet nodes [--jsonl]    List the computers
  psyche fleet drain|resume NODE  Give it nothing new, or give it work again
  psyche fleet disable|enable NODE
                                The same, for as long as you want
  psyche fleet rotate NODE        Ask it to make a new key
  psyche fleet revoke NODE        Refuse it from now on and move its jobs
  psyche fleet label NODE [KEY=VALUE]...
                                Replace its labels
  psyche fleet assign [--id ID] [--node NODE] [--label KEY=VALUE]... [--dir DIR]
                    [--outward] [--model M]... [--account A]... [--budget TOKENS]
                    [--concurrency N] [--repo REPO] [--branch B] [--file PATH]...
                    -- PROGRAM [ARGUMENT]...
                                Queue a program for one fitting computer.
                                With --model and --account it may call models.
                                With --repo it may clone that repository of
                                psyche git and push one branch of it.
                                With --file it finds these files at its computer
  psyche fleet jobs [--all] [--jsonl]
                                List open jobs, or all of them
  psyche fleet job ID             Show one job as JSON
  psyche fleet stop ID            End it. It shows as stopping until every
                                process of it is gone
  psyche fleet retry|ended|abandon|forget ID
                                Settle a job that needs a decision or a check
  psyche fleet reassign ID [--node NODE]
                                Let another computer take a waiting job, or any
                                fitting one without --node
  psyche worker join URL [--name NAME]
                                Join a hub. Reads the token from the terminal or
                                standard input
  psyche worker run [--slots N] [--cache GIB]
                                Work for that hub
  psyche worker unconfirmed       List jobs here that may not have ended
  psyche worker ended JOB         Say that nothing of it is left here

A computer takes part only after someone made it join. A worker connects to its
hub and opens no port. The hub listens on 127.0.0.1:7433 unless --listen names
another address. Use one on a private network such as a LAN or Tailscale. The
connection is encrypted, and a worker accepts only the hub that made its token.

A worker runs the programs of its hub with the rights of the user who started it.

If a computer falls silent, its job moves to another one, and a late result is
kept beside the job. Mark a program that acts outside, such as a deploy, with
--outward. It never runs again until you looked: retry runs it again, abandon
gives up, and ended says that nothing of it is left on any computer.

A job shows needs_check if its computer cannot tell whether the program ended,
for example after a crash on a Mac. Look there and end what is left. Then run
psyche fleet ended ID, or psyche worker ended JOB on that computer. Until then
it holds its slot there. A job shows needs_node if its only computer was revoked.
Give it to another one with reassign.

Jobs can use the model accounts of this computer. List those accounts in
PSYCHE_HUB, as psyche hub --help describes, before serve. A job that names models
and accounts can then run psyche without any sign-in or setting on its computer.
The first model is its main one and the second its background model. Keys and
sign-ins stay here, and the access ends with the job, or when you stop it, or
revoke or rotate its computer. Each run may send 4 requests at once unless you
choose otherwise. Its tokens are counted and have no limit without --budget.
Model calls are answered only on private addresses. --no-models turns them off.

A job with --repo finds the repository at $PSYCHE_GIT_URL and the one branch it
may push in $PSYCHE_GIT_BRANCH, which is job/ID unless --branch names another:
  git clone \"$PSYCHE_GIT_URL\" work
  git -C work push origin \"HEAD:$PSYCHE_GIT_BRANCH\"
git needs no sign-in there, and that access ends with the job too. Review and
merge what arrives with psyche git pull. Create the first repository before serve.
Files over 8 MiB come and go as files and stay out of the history.

A job with --file finds each file under its own name in the folder $PSYCHE_INPUTS,
to read. It gets them as they were at assign. A computer fetches a file once and
keeps it for later jobs, up to 20 GiB unless --cache says otherwise. The hub lets
go of the files when you forget the job.

The hub keeps its computers and jobs in a file. With PSYCHE_SEAT_POSTGRES it keeps
them in that PostgreSQL database, and takes those of the file along. Keep the
setting from then on.
";

const LISTEN: &str = "127.0.0.1:7433";

fn failed(error: impl std::fmt::Display) -> Failure {
    Failure::new(Exit::Failed, error.to_string())
}

impl Words {
    /// The models and accounts of the hub that a job may use.
    fn loan(&mut self) -> Result<Option<Loan>, Failure> {
        let (models, accounts) = (self.all("--model"), self.all("--account"));
        if models.is_empty() && accounts.is_empty() {
            return Ok(None);
        }
        if models.is_empty() || accounts.is_empty() {
            return Err(usage("give --model and --account together"));
        }
        Offered::check(&accounts).map_err(|why| Failure::new(Exit::Config, why))?;
        Ok(Some(Loan {
            models,
            accounts,
            max_tokens: self.cap("--budget")?,
            max_concurrent: self.number("--concurrency", 4)? as usize,
        }))
    }

    fn labels(&mut self) -> Result<Labels, Failure> {
        labels(&self.all("--label"))
    }
}

fn labels(list: &[String]) -> Result<Labels, Failure> {
    let pairs = list.iter().map(|pair| {
        let (key, value) = pair.split_once('=')?;
        Some((key.to_owned(), value.to_owned()))
    });
    let pairs: Option<Labels> = pairs.collect();
    pairs.ok_or_else(|| usage("a label has the form KEY=VALUE"))
}

/// # Errors
/// Names a wrong argument, or why the hub or the worker could not go on.
pub fn execute(args: &[String], out: &mut impl Write) -> Result<Exit, Failure> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let flags = ["--jsonl", "--all", "--outward", "--no-local", "--no-models"];
    let [side, action, rest @ ..] = args else {
        return Err(usage(USAGE));
    };
    let words = Words::parse(rest, &flags)?;
    let ended = runtime.block_on(async {
        match (side.as_str(), action.as_str()) {
            ("worker", "join") => attach(words, out).await,
            ("worker", "run") => labour(words, out).await,
            ("worker", "unconfirmed" | "ended") => looked(action, words, out),
            ("fleet", "serve") => host(words, out).await,
            ("fleet", action) => own(action, words, out).await,
            _ => Err(usage(USAGE)),
        }
    });
    // A read from a closed-over terminal or pipe cannot hold the exit back.
    runtime.shutdown_background();
    ended
}

fn folder() -> Result<PathBuf, Failure> {
    let home = config::home().map_err(|cause| Failure::new(Exit::Config, cause))?;
    let folder = std::path::absolute(home)?.join("fleet");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&folder)
        .map_err(|error| failed(format!("{}: {error}", folder.display())))?;
    Ok(folder)
}

fn certificate(folder: &Path) -> Result<Certificate, Failure> {
    Certificate::open(&folder.join("hub.key")).map_err(failed)
}

/// A node by its ID or, if only one has it, by its name.
async fn node(hub: &Hub, name: &str) -> Result<String, Failure> {
    let nodes = hub.nodes().await.map_err(failed)?;
    if nodes.iter().any(|node| node.id == name) {
        return Ok(name.into());
    }
    let mut same = nodes
        .iter()
        .filter(|node| node.name == name && node.revoked_at.is_none());
    match (same.next(), same.next()) {
        (Some(node), None) => Ok(node.id.clone()),
        (None, _) => Err(failed(format!("no computer is called {name}"))),
        _ => Err(failed(format!(
            "several computers are called {name}; use an ID from psyche fleet nodes"
        ))),
    }
}

/// The owner's commands.
async fn own(action: &str, mut words: Words, out: &mut impl Write) -> Result<Exit, Failure> {
    let folder = folder()?;
    let hub = ledger::hub(&folder).await?;
    match action {
        "invite" => {
            let (name, labels) = (words.one("--name")?, words.labels()?);
            let minutes = words.number("--minutes", 60)?;
            words.done()?;
            let certificate = certificate(&folder)?;
            let token = hub.invite(name, labels, minutes).await.map_err(failed)?;
            let token = token.with_pin(certificate.pin());
            writeln!(
                out,
                "On the other computer, run this with the address of this one:\n  \
                 psyche worker join https://ADDRESS:7433\n\
                 and enter this token within {minutes} minutes. It works once:\n{}",
                token.reveal()
            )?;
        }
        "nodes" => {
            let jsonl = words.flag("--jsonl");
            words.done()?;
            let (now, policy) = (hub.now(), hub.policy());
            for node in hub.nodes().await.map_err(failed)? {
                let shown = json!(node.presence(now, policy));
                if jsonl {
                    let line = json!({
                        "id": node.id, "name": node.name, "state": shown,
                        "enabled": node.enabled, "draining": node.draining,
                        "labels": node.labels, "facts": node.facts,
                        "joined_at": node.joined_at, "seen_at": node.seen_at,
                    });
                    writeln!(out, "{line}")?;
                } else {
                    let off = if node.enabled { "" } else { ", disabled" };
                    let shown = shown.as_str().unwrap_or_default();
                    let labels: Vec<_> = node
                        .labels
                        .iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect();
                    let labels = labels.join(" ");
                    writeln!(out, "{}  {}  {shown}{off}  {labels}", node.id, node.name)?;
                }
            }
        }
        "drain" | "resume" | "disable" | "enable" | "rotate" | "revoke" | "label" => {
            let id = node(&hub, &words.name()?).await?;
            let change = match action {
                "drain" => NodeChange::Draining(true),
                "resume" => NodeChange::Draining(false),
                "disable" => NodeChange::Enabled(false),
                "enable" => NodeChange::Enabled(true),
                "rotate" => NodeChange::Rotate,
                "revoke" => NodeChange::Revoke,
                _ => NodeChange::Labels(labels(&std::mem::take(&mut words.names))?),
            };
            words.done()?;
            hub.change(&id, change).await.map_err(failed)?;
            writeln!(out, "done")?;
        }
        "assign" => {
            let id = match words.one("--id")? {
                Some(id) => id,
                None => fresh_id("job").map_err(failed)?,
            };
            let only = match words.one("--node")? {
                Some(name) => Some(node(&hub, &name).await?),
                None => None,
            };
            let program = Program {
                argv: std::mem::take(&mut words.program),
                dir: words.one("--dir")?.map(PathBuf::from),
                env: Default::default(),
            };
            if program.argv.is_empty() {
                return Err(usage("name a program after --"));
            }
            let loan = words.loan()?;
            let place = match (words.one("--repo")?, words.one("--branch")?) {
                (None, None) => None,
                (None, Some(_)) => return Err(usage("name the --repo of the branch")),
                (Some(repo), branch) => Some(Place {
                    repo,
                    branch: branch.unwrap_or_else(|| format!("job/{id}")),
                }),
            };
            if let Some(place) = &place {
                place.check().await?;
            }
            let paths = words.all("--file");
            if loan.is_some() && !psys_model_relay::label(&id) {
                return Err(usage(
                    "the ID of a job with models takes 1 to 64 letters, digits, dots, hyphens or underscores",
                ));
            }
            let (needs, outward) = (words.labels()?, words.flag("--outward"));
            words.done()?;
            let desk = Desk::new(&folder)?;
            let given = given(&hub, &desk, &id, &paths).await?;
            let inputs = given.as_ref().map(|(inputs, _)| inputs);
            let work = NewJob {
                id: id.clone(),
                payload: lend::payload(program, loan.as_ref(), place.as_ref(), inputs),
                needs,
                node: only,
                outward,
            };
            let assigned = hub.assign(work).await;
            if let (Err(Error::Refused(_)), Some((inputs, Some(_)))) = (&assigned, &given) {
                desk.release(inputs).await?;
            }
            assigned.map_err(failed)?;
            writeln!(out, "{id}")?;
        }
        "jobs" => {
            let (jsonl, all) = (words.flag("--jsonl"), words.flag("--all"));
            words.done()?;
            for job in hub.jobs(all).await.map_err(failed)? {
                let shown = json!(job.shown(hub.policy()));
                let holder = job.runs.get(&job.epoch).map(|run| run.node.as_str());
                if jsonl {
                    let line = json!({"id": job.work.id, "state": shown,
                        "node": holder, "tries": job.epoch});
                    writeln!(out, "{line}")?;
                } else {
                    let (shown, holder) = (shown.as_str().unwrap_or_default(), holder);
                    writeln!(out, "{}  {shown}  {}", job.work.id, holder.unwrap_or("-"))?;
                }
            }
        }
        "job" => {
            let id = words.name()?;
            words.done()?;
            let job = hub.job(&id).await.map_err(failed)?;
            let mut shown = json!(job);
            shown["state"] = json!(job.shown(hub.policy()));
            lend::used(&folder, &job, &mut shown)?;
            writeln!(out, "{shown:#}")?;
        }
        "stop" | "retry" | "ended" | "abandon" => {
            let id = words.name()?;
            words.done()?;
            let job = match action {
                "stop" => hub.stop(&id).await,
                "retry" => hub.decide(&id, Decision::Retry).await,
                "ended" => hub.decide(&id, Decision::Ended).await,
                _ => hub.decide(&id, Decision::Abandon).await,
            };
            let shown = json!(job.map_err(failed)?.shown(hub.policy()));
            writeln!(out, "{}", shown.as_str().unwrap_or_default())?;
        }
        "reassign" => {
            let id = words.name()?;
            let only = match words.one("--node")? {
                Some(name) => Some(node(&hub, &name).await?),
                None => None,
            };
            words.done()?;
            let job = hub.reassign(&id, only).await.map_err(failed)?;
            let shown = json!(job.shown(hub.policy()));
            writeln!(out, "{}", shown.as_str().unwrap_or_default())?;
        }
        "forget" => {
            let job = words.name()?;
            words.done()?;
            let known = hub.job(&job).await.ok();
            // An open job is refused here and keeps its files. If this ends before
            // it let go of them, the next start of the hub does.
            hub.command(Command::Forget { job }).await.map_err(failed)?;
            if let Some(inputs) = known.and_then(|job| Inputs::of(&job.work.payload)) {
                Desk::new(&folder)?.release(&inputs).await?;
            }
            writeln!(out, "done")?;
        }
        _ => return Err(usage(USAGE)),
    }
    Ok(Exit::Success)
}

/// The files of a new job. If they were stored for it just now, the lock keeps
/// them until the job names them. The same order given again means the same job.
async fn given(
    hub: &Hub,
    desk: &Desk,
    id: &str,
    paths: &[String],
) -> Result<Option<(Inputs, Option<File>)>, Failure> {
    if paths.is_empty() {
        return Ok(None);
    }
    let (inputs, lock) = desk.store(paths).await?;
    let known = hub.job(id).await.ok();
    let known = known.and_then(|job| Inputs::of(&job.work.payload));
    if let Some(known) = known.filter(|known| known.files == inputs.files) {
        desk.release(&inputs).await?;
        return Ok(Some((known, None)));
    }
    Ok(Some((inputs, Some(lock))))
}

/// Turns true at the first request to end this program.
pub(crate) fn asked_to_quit() -> io::Result<watch::Receiver<bool>> {
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let (quit, asked) = watch::channel(false);
    tokio::spawn(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
        quit.send_replace(true);
        // Ending every process can take a moment. A second request does not
        // wait. The next start finds what is left.
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
        std::process::exit(i32::from(Exit::Failed as u8));
    });
    Ok(asked)
}

/// Room for the files of jobs on this computer, in GiB.
fn cache(words: &mut Words) -> Result<u64, Failure> {
    Ok(words.up_to(1 << 20, "--cache", 20)? << 30)
}

/// Programs of a job do not get the settings of this installation.
fn runner(hub: String, pin: Option<Digest>, cache: Cache) -> Arc<Lending> {
    let programs = Processes::without(&["PSYCHE_", "ICARUS_", "RIYA_"]);
    Arc::new(Lending::new(programs, hub, pin, cache))
}

/// Shows the person what happened. The ledger keeps the jobs themselves.
struct Screen;

impl Inbox for Screen {
    fn accept<'a>(&'a self, receipt: &'a Receipt) -> BoxFuture<'a, Result<(), Error>> {
        let said = match &receipt.event {
            Event::Progress { .. } => None,
            event => match json!(event) {
                Value::String(name) => Some(name),
                Value::Object(event) => event.keys().next().cloned(),
                _ => None,
            },
        };
        if let Some(said) = said {
            eprintln!("psyche: job {} {}", receipt.job, said.replace('_', " "));
        }
        Box::pin(async { Ok(()) })
    }
}

async fn host(mut words: Words, out: &mut impl Write) -> Result<Exit, Failure> {
    let listen = words.one("--listen")?.unwrap_or_else(|| LISTEN.into());
    let (slots, room) = (words.number("--slots", 2)?, cache(&mut words)?);
    let local = !words.flag("--no-local");
    let lends = !words.flag("--no-models");
    words.done()?;
    let folder = folder()?;
    let lock = File::options()
        .create(true)
        .append(true)
        .open(folder.join("hub.lock"))?;
    lock.try_lock()
        .map_err(|_| failed("another psyche fleet serve is running"))?;
    let hub = Arc::new(ledger::hub(&folder).await?);
    let certificate = certificate(&folder)?;
    let mut quit = asked_to_quit()?;
    let listener = TcpListener::bind(&listen)
        .await
        .map_err(|error| failed(format!("cannot listen on {listen}: {error}")))?;
    let here = listener.local_addr()?;
    // Jobs matter more than a wrong setting for models.
    let models = if lends {
        lend::open(&folder, here.ip()).unwrap_or_else(|why| {
            eprintln!("psyche: this hub lends no models: {why}");
            None
        })
    } else {
        None
    };
    let (relay, accounts) = models.unzip();
    // Jobs without a repository work without it too.
    let repositories = lend::repositories(&hub)
        .await
        .unwrap_or_else(|Failure(_, why)| {
            eprintln!("psyche: this hub has no repositories: {why}");
            None
        });
    if let Err(Failure(_, why)) = Desk::new(&folder)?.check(&hub).await {
        eprintln!("psyche: the files of the jobs are not checked: {why}");
    }
    hub.wake().await.map_err(failed)?;
    let lender = Arc::new(Lender::new(hub.clone(), relay));
    let tending = hub.clone();
    tokio::spawn(async move { tending.tend().await });

    let worker = if local {
        let spool = Spool::open(&folder.join(LOCAL)).map_err(failed)?;
        match hub.join_here(&spool).await {
            Ok(_) => {
                let slots = slots as usize;
                let cache = Cache::new(folder.join("inputs/local"), room);
                let runner = runner(lend::nearby(here), Some(certificate.pin().clone()), cache);
                let worker = Worker::new(spool, hub.clone(), runner, slots, Pace::default());
                Some(tokio::spawn(worker.work(quit.clone())))
            }
            Err(error) => {
                eprintln!("psyche: this computer takes no jobs: {error}");
                None
            }
        }
    } else {
        None
    };
    writeln!(out, "listening on {here}")?;
    out.flush()?;
    if let Some(accounts) = accounts {
        // A reader that leaves after the address must not end the hub.
        let _ = writeln!(out, "models: {}", accounts.join(", "));
    }
    let _ = out.flush();

    let (finish, finished) = tokio::sync::oneshot::channel::<()>();
    let mut app = router(hub.clone()).merge(lender.router());
    match inputs::routes(hub.clone()) {
        Ok(routes) => app = app.merge(routes),
        Err(Failure(_, why)) => eprintln!("psyche: this hub gives no files to jobs: {why}"),
    }
    let _repositories = repositories.map(|(server, routes)| {
        server.tidy();
        app = std::mem::take(&mut app).merge(routes);
        server
    });
    let server = tokio::spawn(async move {
        let finished = async {
            let _ = finished.await;
        };
        serve_app(listener, app, &certificate, finished).await
    });
    let mut changes = hub.changes();
    loop {
        changes.borrow_and_update();
        // Whatever fails now is still there for the next round.
        let _ = hub.deliver(&Screen).await;
        lender.sweep().await;
        tokio::select! {
            _ = quit.wait_for(|quit| *quit) => break,
            _ = changes.changed() => {}
            () = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
        }
    }
    // The programs on this computer end first and are recorded as ended, and
    // every model call leaves its receipt.
    let working = async {
        match worker {
            Some(worker) => worker.await.map_err(failed)?.map_err(failed).map(drop),
            None => Ok(()),
        }
    };
    let (worked, ()) = tokio::join!(working, lender.close());
    worked?;
    let _ = finish.send(());
    server.await.map_err(failed)??;
    let _ = hub.deliver(&Screen).await;
    Ok(Exit::Success)
}

fn spool() -> Result<Spool, Failure> {
    Spool::open(&folder()?.join("worker")).map_err(failed)
}

async fn attach(mut words: Words, out: &mut impl Write) -> Result<Exit, Failure> {
    let url = words.name()?;
    let name = words.one("--name")?;
    words.done()?;
    HttpLink::new(&url, None).map_err(|error| usage(error.to_string()))?;
    let input = io::stdin();
    let mut text = String::new();
    if input.is_terminal() {
        eprint!("Token: ");
        input.read_line(&mut text)?;
    } else {
        input.take(4096).read_to_string(&mut text)?;
    }
    let token = Token::parse(&text).ok_or_else(|| usage("that is not a token"))?;
    let link = HttpLink::new(&url, token.pin.as_ref()).map_err(failed)?;
    let name = name.unwrap_or_else(|| {
        let name = rustix::system::uname()
            .nodename()
            .to_string_lossy()
            .into_owned();
        if name.is_empty() {
            "worker".into()
        } else {
            name
        }
    });
    let who = join(&spool()?, &link, &url, &token, &name)
        .await
        .map_err(failed)?;
    writeln!(
        out,
        "joined as {name} ({})\nStart working with psyche worker run",
        who.node
    )?;
    Ok(Exit::Success)
}

/// What a person found on this computer. It works beside a running worker, and
/// also for the jobs that the hub gave to its own computer.
fn looked(action: &str, mut words: Words, out: &mut impl Write) -> Result<Exit, Failure> {
    let job = match action {
        "ended" => Some(words.name()?),
        _ => None,
    };
    words.done()?;
    let folder = folder()?;
    let mut waiting = 0;
    for spool in ["worker", LOCAL].map(|name| folder.join(name)) {
        if let Some(job) = &job {
            waiting += spool::check(&spool, job).map_err(failed)?;
            continue;
        }
        for left in spool::unconfirmed(&spool).map_err(failed)? {
            let why = left.unconfirmed.unwrap_or_default();
            writeln!(out, "{}  {why}", left.job)?;
        }
    }
    match job {
        Some(job) if waiting == 0 => Err(failed(format!(
            "no run of {job} waits for a check here; see psyche worker unconfirmed"
        ))),
        Some(_) => {
            writeln!(out, "done")?;
            Ok(Exit::Success)
        }
        None => Ok(Exit::Success),
    }
}

async fn labour(mut words: Words, out: &mut impl Write) -> Result<Exit, Failure> {
    let (slots, room) = (words.number("--slots", 1)?, cache(&mut words)?);
    words.done()?;
    let spool = spool()?;
    let who = spool.identity().map_err(failed)?;
    let who = who.ok_or_else(|| {
        Failure::new(Exit::Config, "join a hub first with psyche worker join URL")
    })?;
    let link = Arc::new(HttpLink::new(&who.hub, who.pin.as_ref()).map_err(failed)?);
    let quit = asked_to_quit()?;
    writeln!(out, "working for {}", who.hub)?;
    out.flush()?;
    let cache = Cache::new(folder()?.join("inputs/worker"), room);
    let runner = runner(who.hub, who.pin, cache);
    let worker = Worker::new(spool, link, runner, slots as usize, Pace::default());
    match worker.work(quit).await.map_err(failed)? {
        Quit::Asked => Ok(Exit::Success),
        Quit::Removed(refusal) => Err(failed(format!("the hub refused: {refusal}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn a_command_refuses_what_it_does_not_know() {
        let parse = |line: &str| Words::parse(&words(line), &["--all"]);
        let mut found = parse("name --label a=b --label c=d --all -- sh -c --all").unwrap();
        assert_eq!(found.labels().unwrap().len(), 2);
        assert!(found.flag("--all"));
        assert_eq!(found.name().unwrap(), "name");
        assert_eq!(std::mem::take(&mut found.program), words("sh -c --all"));
        found.done().unwrap();
        for wrong in ["--minutes", "--minutes --all"] {
            assert!(parse(wrong).is_err(), "{wrong}");
        }
        for left in ["--other 1", "extra", "-- extra"] {
            assert!(parse(left).unwrap().done().is_err(), "{left}");
        }
        assert!(parse("--slots 0").unwrap().number("--slots", 1).is_err());
        assert!(parse("--label x").unwrap().labels().is_err());
    }
}
