// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche space`: read what a declared space noted or advised, withdraw a question or an
//! original from it, stop a matter or the whole space, and run the spaces that are always on
//! without a conversation.
use super::{JournalTalks, Wall, steps, tiers::Tiers};
use crate::{
    cli::Exit,
    config,
    declared::{
        self,
        pictures::Pictures,
        spaces::{Ground, check, hold},
        standing::Standing,
    },
    pieria::Product,
    program::Failure,
};
use psys_kit::seat::CoreSeat;
use psys_model::Clock as _;
use psys_outlets::{
    Owner,
    canon::{Ending, Event, SpaceEnded},
    commit::{Claimed, Committed, Record, RecordReader, Unsure},
    run::{CallKind, Todo, Worker as _, WorkerError},
};
use psys_world::space::{self as world, board::Reader};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::signal::unix::{SignalKind, signal};

const USAGE: &str = "expected space ID, space stop ID [MATTER], space start ID, space forget ID [MATTER] \
    or space run [--once] [--folder DIR], each with an optional --sessions DIR";

#[derive(Debug, PartialEq, Eq)]
enum Act {
    Show,
    /// The question to withdraw, by the name its records carry, or the original, by its
    /// address. Without one it is the whole space, for good.
    Forget(Option<String>),
    /// One matter for good, or the whole space until it is started again.
    Stop(Option<String>),
    Start,
}

#[derive(Debug, PartialEq, Eq)]
enum Request {
    One {
        space: String,
        act: Act,
    },
    /// Those that are always on. `once` ends when nothing is due.
    Run {
        once: bool,
        folder: Option<PathBuf>,
    },
}

fn parse(args: &[String]) -> Result<(Request, Option<PathBuf>), &'static str> {
    let (mut words, mut sessions) = (vec![], None);
    let (mut once, mut folder) = (false, None);
    let mut args = args.iter().skip(1);
    while let Some(arg) = args.next() {
        let mut dir = || {
            let dir = args.next().filter(|dir| !dir.trim().is_empty());
            dir.map(PathBuf::from).ok_or(USAGE)
        };
        match arg.as_str() {
            "--sessions" if sessions.is_none() => sessions = Some(dir()?),
            "--folder" if folder.is_none() => folder = Some(dir()?),
            "--once" if !once => once = true,
            flag if flag.starts_with('-') => return Err(USAGE),
            word => words.push(word),
        }
    }
    if words == ["run"] {
        return Ok((Request::Run { once, folder }, sessions));
    }
    if once || folder.is_some() {
        return Err(USAGE);
    }
    let (space, act) = match words.as_slice() {
        ["forget", space] => (space, Act::Forget(None)),
        ["forget", space, matter] => (space, Act::Forget(Some((*matter).into()))),
        ["stop", space] => (space, Act::Stop(None)),
        ["stop", space, matter] => (space, Act::Stop(Some((*matter).into()))),
        ["start", space] => (space, Act::Start),
        [space] => (space, Act::Show),
        _ => return Err(USAGE),
    };
    let space = (*space).into();
    Ok((Request::One { space, act }, sessions))
}

fn line(record: &Record) -> Value {
    let body: Value = serde_json::from_str(&record.proposal.body.0).unwrap_or_default();
    json!({"seq":record.seq,"at":record.proposal.at.0,"kind":record.proposal.kind,"body":body})
}

/// Withdraws every original at this address with all of its versions, and so whatever was taken
/// from them: what is on the board, in the memory and in the news. Says how many there were.
async fn forget_original(
    seat: &Arc<dyn CoreSeat>,
    space: &str,
    owner: &Owner,
    matter: &str,
) -> Result<usize, Failure> {
    let unread = |_| Failure::new(Exit::Session, "engine storage unavailable");
    // Only a real space has a board. Anything else is asked about its questions.
    let known = declared::is_real(seat.as_ref(), owner).await;
    if !known.map_err(|_| Failure::new(Exit::Session, "engine storage unavailable"))? {
        return Ok(0);
    }
    let real = world::Space::new(space, world::Reality::Real, world::Protocol::Observe);
    let real = real.map_err(|e| Failure::new(Exit::Usage, e.0))?;
    let board = Reader::new(real, owner.clone(), seat.clone());
    let pinned = board.pinned().await.map_err(unread)?;
    let known = board.known().await.map_err(unread)?;
    let named = pinned.iter().filter(|one| one.address == matter);
    let mut ids: std::collections::BTreeSet<_> = named.map(|one| one.id.clone()).collect();
    ids.extend(known.into_iter().filter(|id| id == matter));
    for id in &ids {
        // The original comes first. A conversation that opens later finishes what is cut off.
        for source in board.sources(id).await.map_err(unread)? {
            let gone = seat.withdraw_source(&source.id).await;
            gone.map_err(|_| Failure::new(Exit::Session, "the withdrawal was not confirmed"))?;
        }
    }
    Ok(ids.len())
}

fn unavailable(_: impl Sized) -> Failure {
    Failure::new(Exit::Session, "engine storage unavailable")
}

/// Ends one matter of a room. Its records stay.
async fn stop_matter(
    seat: &Arc<dyn CoreSeat>,
    space: world::Space,
    owner: &Owner,
    matter: &str,
) -> Result<(), Failure> {
    let refused = |error: WorkerError| Failure::new(Exit::Usage, error.0);
    let engine = space.engine();
    let stop = world::Stop::new(space, owner.clone(), seat.clone(), matter).map_err(refused)?;
    if !stop.pending().await.map_err(unavailable)? {
        let why = "no such question is open in this space. Use the matter that its records name";
        return Err(Failure::new(Exit::Usage, why));
    }
    seat.start(&engine).await.map_err(unavailable)?;
    // A step of the room may be out. It cannot be committed once this is.
    for _ in 0..50 {
        let now = Wall.now();
        let Some(Todo::Ready(step, rows)) = stop.next(owner, now).await.map_err(unavailable)?
        else {
            return Ok(());
        };
        let claimed = seat.claim(step, now, 5_000, u8::MAX).await;
        match claimed.map_err(unavailable)? {
            Claimed::Yours(claim) | Claimed::GiveUp(claim) => {
                let done = seat.commit(claim, rows).await.map_err(unavailable)?;
                if matches!(done, Committed::Written(_) | Committed::Already(_)) {
                    return Ok(());
                }
            }
            Claimed::Already => return Ok(()),
            Claimed::Held(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            Claimed::No(_) => break,
        }
    }
    Err(Failure::new(
        Exit::Failed,
        "the matter could not be stopped. Try again",
    ))
}

/// The sources that belong to this space alone: its questions and its versions of documents.
async fn own_sources(
    seat: &dyn CoreSeat,
    engine: &str,
    space: &str,
    owner: &Owner,
) -> Result<BTreeSet<String>, Unsure> {
    let (mut all, mut after) = (BTreeSet::new(), 0);
    loop {
        let page = RecordReader::read(seat, engine, owner, after, 1024).await?;
        let Some(last) = page.last() else {
            return Ok(all);
        };
        after = last.seq;
        let sources = page.iter().flat_map(|record| &record.proposal.made_from);
        let own = sources.filter(|source| {
            let version = source.id.strip_prefix("external/");
            let version = version.and_then(|rest| rest.split('/').nth(1));
            source.id.starts_with(&format!("{engine}/")) || version == Some(space)
        });
        all.extend(own.map(|source| source.id.clone()));
    }
}

/// Puts down that a whole space rests or is over. Whoever runs it asks before each step.
async fn end(seat: &dyn CoreSeat, owner: &Owner, how: Ending) -> Result<(), Failure> {
    let engine = psys_outlets::stream::EngineId::Clotho.name();
    seat.start(engine).await.map_err(unavailable)?;
    let event = Event::SpaceEnded(SpaceEnded { how, matter: None });
    let holds = |known: &Standing| match known.ended {
        Some((_, Ending::Forgotten)) => true,
        Some((_, known)) => known == how,
        None => false,
    };
    let now = Wall.now();
    let put = declared::put(seat, owner, now, "ended", &event, holds);
    put.await.map_err(unavailable)
}

async fn forget(
    seat: &Arc<dyn CoreSeat>,
    product: &Product,
    space: &str,
    owner: &Owner,
    matter: &str,
) -> Result<Value, Failure> {
    let originals = forget_original(seat, space, owner, matter).await?;
    if originals > 0 {
        return Ok(json!({"matter":matter,"originals":originals,"withdrawn":true}));
    }
    let engine = format!("{}{space}", psys_outlets::stream::SPACE);
    if !super::advise::asked(seat.as_ref(), &engine, owner, matter).await? {
        let why = "no such question or original in this space. Use the matter or the address \
                   that its records name";
        return Err(Failure::new(Exit::Usage, why));
    }
    if matter.starts_with("link-") {
        let why = "another space handed this over. Stop it with psyche space stop, or forget the \
                   document or the question that it came from in that space";
        return Err(Failure::new(Exit::Usage, why));
    }
    let source = declared::question::source(&engine, &product.owner, matter, "question");
    let gone = seat.withdraw_source(&source).await;
    gone.map_err(|_| Failure::new(Exit::Session, "the withdrawal was not confirmed"))?;
    Ok(json!({"matter":matter,"withdrawn":true}))
}

/// Changes one space and says what became of it.
async fn change(
    seat: &Arc<dyn CoreSeat>,
    product: &Product,
    space: &str,
    act: Act,
) -> Result<Value, Failure> {
    let owner = declared::owner(space, &product.owner)?;
    let known = Standing::read(seat.as_ref(), &owner).await;
    let known = known.map_err(unavailable)?;
    let whole = matches!(act, Act::Stop(None) | Act::Start | Act::Forget(None));
    let Some(reality) = known.reality() else {
        if whole || matches!(act, Act::Stop(_)) {
            let why = format!("nothing ran in a space {space} yet");
            return Err(Failure::new(Exit::Usage, why));
        }
        // What is older than the record of its opening can be withdrawn all the same.
        let Act::Forget(Some(matter)) = act else {
            unreachable!("only a withdrawal is left");
        };
        return forget(seat, product, space, &owner, &matter).await;
    };
    let forgotten = matches!(known.ended, Some((_, Ending::Forgotten)));
    Ok(match act {
        Act::Show => Value::Null,
        Act::Forget(Some(matter)) => forget(seat, product, space, &owner, &matter).await?,
        Act::Stop(Some(matter)) => {
            let room = world::Space::new(space, reality, world::Protocol::BlindRound);
            let room = room.map_err(|e| Failure::new(Exit::Usage, e.0))?;
            stop_matter(seat, room, &owner, &matter).await?;
            json!({"space":space,"matter":matter,"stopped":true})
        }
        Act::Stop(None) => {
            end(seat.as_ref(), &owner, Ending::Stopped).await?;
            json!({"space":space,"stopped":true})
        }
        Act::Forget(None) => {
            // First, so that nothing new comes while the rest goes.
            end(seat.as_ref(), &owner, Ending::Forgotten).await?;
            let engine = format!("{}{space}", psys_outlets::stream::SPACE);
            let sources = own_sources(seat.as_ref(), &engine, space, &owner).await;
            for source in sources.map_err(unavailable)? {
                let gone = seat.withdraw_source(&source).await;
                let unsure = "the withdrawal was not confirmed. Run this again";
                gone.map_err(|_| Failure::new(Exit::Session, unsure))?;
            }
            json!({"space":space,"forgotten":true})
        }
        Act::Start if forgotten => {
            let why = format!("the space {space} was forgotten, so its ID stays taken");
            return Err(Failure::new(Exit::Usage, why));
        }
        Act::Start => {
            let (_, opened) = known.opened.expect("it has a reality");
            let event = Event::SpaceOpened(opened);
            let holds = |known: &Standing| known.ended.is_none();
            let now = Wall.now();
            let put = declared::put(seat.as_ref(), &owner, now, "opened", &event, holds);
            put.await.map_err(unavailable)?;
            json!({"space":space,"started":true})
        }
    })
}

/// How often it looks whether somebody changed the questions.
const EDITED: Duration = Duration::from_secs(2);

/// Every file in a folder and below it, with what tells that it changed.
fn stamps(folder: &Path, all: &mut BTreeMap<PathBuf, (Option<SystemTime>, u64)>) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        // A link is not followed, or a circle would have no end.
        match entry.metadata() {
            Ok(meta) if meta.is_dir() => stamps(&entry.path(), all),
            Ok(meta) => drop(all.insert(entry.path(), (meta.modified().ok(), meta.len()))),
            Err(_) => {}
        }
    }
}

/// Tells each time a file of the questions changed. It opens none and asks no model.
async fn edited(folder: &Path, tell: impl Fn()) {
    let now = || {
        let mut all = BTreeMap::new();
        stamps(folder, &mut all);
        all
    };
    let mut before = now();
    loop {
        tokio::time::sleep(EDITED).await;
        let after = now();
        if after != before {
            before = after;
            tell();
        }
    }
}

/// Runs the spaces that the product keeps always on, until a signal, or with `once` until
/// nothing is due. An open conversation may run them at the same time: each step is claimed.
fn run(
    product: &Product,
    sessions: PathBuf,
    once: bool,
    folder: Option<PathBuf>,
) -> Result<Exit, Failure> {
    let Some(declared) = product.declared(None)? else {
        return Err(Failure::new(Exit::Config, "the product declares no spaces"));
    };
    let spaces = declared.spaces()?;
    check(&spaces, &product.members())?;
    let always = Some(psys_contract::core::Running::AlwaysOn);
    if spaces.iter().all(|space| space.run != always) {
        return Err(Failure::new(
            Exit::Config,
            "no space that is on says run: always_on",
        ));
    }
    let home = config::home().map_err(|e| Failure::new(Exit::Config, e))?;
    let folder = match folder {
        Some(folder) => folder,
        None => std::env::current_dir()?,
    };
    let folder = folder.canonicalize()?;
    let steps::Routed {
        plan, mut hidden, ..
    } = steps::routed(product)?;
    let advice = plan.advice();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let setting = std::env::var_os(crate::database::SETTING);
    let crate::seat::Selected {
        seat,
        policy,
        views,
        db,
        ..
    } = rt.block_on(crate::seat::select_for_chat(
        &sessions,
        setting.as_deref(),
        &mut hidden,
    ))?;
    let known = declared.known(seat.as_ref(), views.clotho.as_ref(), &product.owner);
    declared.settle(&rt.block_on(known)?)?;
    let tiers = Tiers::open(&sessions, plan, "spaces")?;
    let exclusions =
        psys_kit::exclusions::Exclusions::open_with_log(&sessions, &product.owner, policy.clone())
            .map_err(|cause| Failure::new(Exit::Session, cause))?;
    let cast = super::cast(product, &sessions, seat.clone(), policy, views)?;
    let reads = |tools: &BTreeSet<String>| tools.contains("read");
    let may_read = product.agent.tools.as_ref().is_none_or(reads);
    let models = tiers.members(&spaces);
    let pictures = Arc::new(Pictures::new(&home));
    let shift = crate::clotho::Shift::default();
    let village = || {
        let declared = |space: &&psys_contract::core::Space| {
            space.id == declared::VILLAGE && space.run == always
        };
        let Some(declared) = spaces.iter().find(declared) else {
            return Ok(None);
        };
        let talks = JournalTalks {
            db: db.clone(),
            key: crate::index::session(&product.owner, "world"),
            // Nobody talks through this process.
            writer: std::sync::Weak::new(),
        };
        let engine = crate::clotho::worker(
            &home,
            &product.owner,
            seat.clone(),
            &tiers.profile(CallKind::World),
            Some(Arc::new(talks)),
            shift,
            &cast,
        );
        let engine = engine.map_err(|why| Failure::new(Exit::Config, why))?;
        let Some((owner, engine)) = engine else {
            let why = "the declared space village needs its people in cradle.json";
            return Err(Failure::new(Exit::Config, why));
        };
        let memories = super::world::remembers(product)?.then(|| {
            let mind = super::memory_engine(
                seat.clone(),
                Arc::new(db.clone()),
                Arc::new(psys_cognition::mind::recall::MemoryView::default()),
                // It only reads and never asks a model.
                String::new(),
            );
            let mind = crate::clotho::Recollection::new(mind, product.owner.clone(), shift);
            Arc::new(mind)
        });
        if let Some(memories) = &memories {
            rt.block_on(memories.open(&psys_outlets::Cancel::default()));
        }
        let engine = engine
            .with_meetings(tiers.profile(CallKind::WorldMeeting))
            .with_memories(memories)
            .with_profiles(models.of(declared::VILLAGE))
            .map_err(|cause| {
                Failure::new(Exit::Config, format!("the space village: {}", cause.0))
            })?;
        Ok(Some((declared, owner, engine)))
    };
    let begin = || {
        let mut background =
            psys_kit::background::Background::new(once, crate::seat::engines(), crate::report());
        background.outlive_outage = !once;
        background.model_advice.clone_from(&advice);
        let mut kernel = world::Kernel::default();
        let ground = Ground {
            seat: seat.clone(),
            home: &product.owner,
            members: product.members(),
            cast: &cast,
            profile: tiers.profile(CallKind::World),
            models: &models,
            meetings: tiers.profile(CallKind::WorldMeeting),
            files: home.clone(),
            folder: may_read.then_some(folder.as_path()),
            exclusions: exclusions.clone(),
            sieve: None,
            links: declared.links(),
            receipts: tiers.receipts.clone(),
            wake: Arc::downgrade(&background.wake),
        };
        rt.block_on(ground.attach(&mut kernel, &spaces, Wall.now()))?;
        if let Some((declared, owner, engine)) = village()? {
            let stream = owner.clone();
            let space = crate::clotho::space().with_running(world::Running::AlwaysOn);
            let attached = engine.attach(&mut kernel, space, true, owner, shift);
            attached
                .and_then(|()| hold(&mut kernel, declared, tiers.receipts.clone(), stream))
                .map_err(|cause| Failure::new(Exit::Session, cause.0))?;
        }
        for space in kernel.unattended() {
            let (owner, of) = (space.owner().clone(), space.space());
            let host = tiers.space(crate::clotho::rank(of), of.id(), pictures.clone(), &models);
            background.start(&rt, host, seat.clone(), owner, space);
        }
        Ok::<_, Failure>(background)
    };
    let signals = || {
        let _in = rt.enter();
        let (mut term, mut int) = (
            signal(SignalKind::terminate())?,
            signal(SignalKind::interrupt())?,
        );
        Ok::<_, std::io::Error>(async move {
            tokio::select! {
                _ = term.recv() => {}
                _ = int.recv() => {}
            }
        })
    };
    if !once {
        let asked = home.join("spaces");
        let (stop, background) = (signals()?, begin()?);
        rt.block_on(async {
            tokio::select! {
                () = stop => {}
                () = edited(&asked, || {
                    let _ = background.wake.send(());
                }) => {}
            }
            background.finish(true).await;
        });
        return Ok(Exit::Success);
    }
    // What one space came to is a question for the next one, which may have been quiet already.
    for _ in 0..=declared.links().len() {
        let (stop, background) = (signals()?, begin()?);
        let stopped = rt.block_on(async {
            let cancel = background.cancel.clone();
            let done = background.finish(false);
            tokio::pin!(done);
            tokio::select! {
                () = &mut done => false,
                () = stop => {
                    cancel.cancel();
                    done.await;
                    true
                }
            }
        });
        if stopped {
            return Err(steps::stopped());
        }
    }
    Ok(Exit::Success)
}

/// # Errors
/// Returns the reason the records cannot be read or changed.
pub fn execute(args: &[String], out: &mut impl Write) -> Result<Exit, Failure> {
    let (request, sessions) = parse(args).map_err(|e| Failure::new(Exit::Usage, e))?;
    let product = Product::load()?;
    let dir = match sessions {
        Some(dir) => dir,
        None => {
            let home = config::home().map_err(|e| Failure::new(Exit::Config, e))?;
            home.join("sessions")
        }
    };
    let (space, act) = match request {
        Request::Run { once, folder } => return run(&product, dir, once, folder),
        Request::One { space, act } => (space, act),
    };
    if space == declared::VILLAGE {
        return Err(Failure::new(
            Exit::Usage,
            "the village has commands of its own, see psyche world",
        ));
    }
    let owner = declared::owner(&space, &product.owner)?;
    let engine = format!("{}{space}", psys_outlets::stream::SPACE);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let database = std::env::var_os(crate::database::SETTING);
    let mut hidden = vec![];
    rt.block_on(async {
        let seat = crate::seat::select(&dir, database.as_deref(), &mut hidden).await?;
        if act != Act::Show {
            let said = change(&seat, &product, &space, act).await?;
            writeln!(out, "{said}")?;
            return Ok(Exit::Success);
        }
        let mut after = 0;
        loop {
            let page = seat.read(&engine, &owner, after, 1024).await;
            let page = page.map_err(unavailable)?;
            let Some(end) = page.last().map(|record| record.seq) else {
                return Ok(Exit::Success);
            };
            after = end;
            for record in &page {
                writeln!(out, "{}", line(record))?;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_line_names_a_space_or_a_question_to_withdraw() {
        let words = |words: &str| {
            let words: Vec<_> = words.split(' ').map(String::from).collect();
            parse(&words)
        };
        let one = |space: &str, act| Request::One {
            space: space.into(),
            act,
        };
        let matter = || Some("move-1a2b3c4d".to_owned());
        for (line, request) in [
            ("space desk", one("desk", Act::Show)),
            ("space start desk", one("desk", Act::Start)),
            ("space stop desk", one("desk", Act::Stop(None))),
            (
                "space stop desk move-1a2b3c4d",
                one("desk", Act::Stop(matter())),
            ),
            ("space forget desk", one("desk", Act::Forget(None))),
            (
                "space forget desk move-1a2b3c4d",
                one("desk", Act::Forget(matter())),
            ),
        ] {
            assert_eq!(words(line).unwrap(), (request, None), "{line}");
            let (_, sessions) = words(&format!("{line} --sessions here")).unwrap();
            assert_eq!(sessions, Some("here".into()));
        }
        let (run, _) = words("space run --once --folder there").unwrap();
        let folder = Some("there".into());
        assert_eq!(run, Request::Run { once: true, folder });
        for wrong in [
            "space",
            "space a b",
            "space start desk move",
            "space desk --all",
            "space desk --once",
            "space run desk",
            "space run --once --once",
            "space run --folder",
        ] {
            assert!(words(wrong).is_err(), "{wrong}");
        }
    }
}
