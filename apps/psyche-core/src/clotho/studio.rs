// SPDX-License-Identifier: AGPL-3.0-only
//! Runs the spaces that somebody opened by talking. They come and go while the conversation
//! goes on, so each has workers of its own, and one that fails takes nothing else along.
use super::{
    opened::{By, Catalog, Opened, is_here},
    tending::{How, Tending},
};
use crate::{
    declared::spaces::Ground,
    live::{Wall, tiers::Members, tiers::Tiers},
    pieria::people::Cast,
    program::Failure,
};
use psys_behavior::notices::Manner;
use psys_kit::{
    background::{Apart, Background},
    exclusions::Exclusions,
    judgments::Judge,
};
use psys_model::Clock as _;
use psys_outlets::{Cancel, Owner, canon::Ending, run::CallKind, store::Files};
use psys_runtime::host::line::Rank;
use psys_world::space::{Kernel, Space, board::Sieve};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::{
    runtime::Handle,
    sync::{Notify, watch},
};

/// Another process may have opened or forgotten one, so look now and then without a bell.
const LOOK: Duration = Duration::from_secs(30);
/// How long a closing window looks whether something is left to do.
const PATIENCE: Duration = Duration::from_secs(2);

pub(crate) struct Studio {
    pub catalog: Catalog,
    pub cast: Cast,
    pub tiers: Arc<Tiers>,
    /// Who talks in a room. Two advisers without a name, if the product has fewer people.
    pub members: Vec<String>,
    /// Psyche's own folder.
    pub home: PathBuf,
    /// The folder of the conversation, if the agent may read it.
    pub folder: Option<PathBuf>,
    pub exclusions: Exclusions,
    pub sieve: Option<Arc<dyn Sieve>>,
    /// The pictures that came with a message.
    pub files: Arc<dyn Files>,
    pub apart: Apart,
    /// What becomes of the results. Without a conversation they wait for the next one.
    pub tending: Option<Tending>,
    /// Says whether a conclusion that nobody asked for is worth telling.
    pub judge: Option<Judge>,
    /// Who follows the folder of the conversation already.
    pub peers: Vec<(Space, Owner)>,
}

/// Goes on with what is left once the window closes, in a process of its own that ends by
/// itself. See `psyche space run --opened`.
pub(crate) struct Leaving {
    pub catalog: Catalog,
    pub sessions: PathBuf,
    pub folder: PathBuf,
    /// What the conversation was opened with, which its environment may not say.
    pub model: String,
    pub engines: String,
}

impl Leaving {
    pub async fn start(&self) {
        let left = tokio::time::timeout(PATIENCE, self.catalog.unfinished()).await;
        if !matches!(left, Ok(Ok(left)) if !left.is_empty()) {
            return;
        }
        // Another program that embeds this core has commands of its own.
        let program = std::env::current_exe().ok();
        let Some(program) = program.filter(|path| path.file_stem().is_some_and(|n| n == "psyche"))
        else {
            return;
        };
        use std::{os::unix::process::CommandExt, process::Stdio};
        let spawned = std::process::Command::new(program)
            .args(["space", "run", "--opened", "--sessions"])
            .arg(&self.sessions)
            .arg("--folder")
            .arg(&self.folder)
            .env("PSYCHE_MODEL", &self.model)
            .env("PSYCHE_ENGINES", &self.engines)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // A key that interrupts this terminal is not meant for it.
            .process_group(0)
            .spawn();
        if let Err(cause) = spawned {
            let why = "the opened spaces go on with the next conversation";
            crate::report()(&format!("{why} ({cause})"));
        }
    }
}

/// The members of an opened room.
pub(crate) fn members(product: Vec<String>) -> Vec<String> {
    match product.len() {
        0 | 1 => vec!["first".into(), "second".into()],
        _ => product,
    }
}

/// What runs now.
#[derive(Default)]
pub(crate) struct Running {
    all: BTreeMap<String, Background>,
    /// Those that this process does not take up again, because they are over.
    done: BTreeSet<String>,
    /// Those that could not start. Each look tries them again and tells of it once.
    failed: BTreeSet<String>,
}

impl Running {
    /// Waits until nothing of it is due, or stops all of it.
    pub async fn finish(self, interrupted: bool) {
        if interrupted {
            for one in self.all.values() {
                one.cancel.cancel();
            }
        }
        for one in self.all.into_values() {
            one.finish(interrupted).await;
        }
    }

    /// What stops each of them.
    pub fn cancels(&self) -> Vec<Cancel> {
        self.all.values().map(|one| one.cancel.clone()).collect()
    }

    pub fn wake(&self) {
        for one in self.all.values() {
            // Nobody listens once its workers are done.
            let _ = one.wake.send(());
        }
    }
}

impl Studio {
    /// Starts what is new and lets go of what was forgotten.
    pub async fn pass(&self, running: &mut Running) -> Result<(), String> {
        let all = self.catalog.all().await.map_err(|why| why.0)?;
        let known: BTreeSet<_> = all.iter().map(|one| one.brief.id.as_str()).collect();
        let gone = |id: &String| !known.contains(id.as_str());
        let gone: Vec<_> = running.all.keys().filter(|id| gone(id)).cloned().collect();
        for id in gone {
            if let Some(background) = running.all.remove(&id) {
                background.finish(true).await;
            }
        }
        for one in &all {
            let id = &one.brief.id;
            if running.all.contains_key(id)
                || running.done.contains(id)
                || !is_here(&one.brief, self.folder.as_deref())
            {
                continue;
            }
            match self.start(one).await {
                Ok(Some(background)) => {
                    running.failed.remove(id);
                    running.all.insert(id.clone(), background);
                }
                Ok(None) => drop(running.done.insert(id.clone())),
                Err(Failure(_, cause)) => {
                    if running.failed.insert(id.clone()) {
                        crate::report()(&format!("the space {id} does not run yet ({cause})"));
                    }
                }
            }
        }
        Ok(())
    }

    async fn start(&self, one: &Opened) -> Result<Option<Background>, Failure> {
        let brief = &one.brief;
        let space = brief.space();
        let look = self.catalog.look(&space).await;
        let look = look.map_err(|why| Failure::new(crate::cli::Exit::Session, why.0))?;
        if look.ended == Some(Ending::Forgotten) {
            return Ok(None);
        }
        let mut background = self.apart.open();
        let mut kernel = Kernel::default();
        let models = Members::default();
        let ground = Ground {
            seat: self.catalog.seat.clone(),
            home: &self.catalog.home,
            members: self.members.clone(),
            cast: &self.cast,
            profile: self.tiers.profile(CallKind::World),
            models: &models,
            meetings: self.tiers.profile(CallKind::WorldMeeting),
            files: self.home.clone(),
            folder: self.folder.as_deref(),
            exclusions: self.exclusions.clone(),
            sieve: self.sieve.clone(),
            links: &[],
            receipts: self.tiers.receipts.clone(),
            wake: Arc::downgrade(&background.wake),
            briefs: std::slice::from_ref(one),
            peers: &self.peers,
        };
        let attached = ground.attach(&mut kernel, std::slice::from_ref(&space), Wall.now());
        let attached = attached.await?;
        let rt = Handle::current();
        if let Some(tending) = &self.tending {
            tending.start(&rt, &mut background, attached, |_| How {
                once: look.over,
                ..self.how(one)
            });
        }
        if look.over {
            // Its worker has nothing left to do. Only what it came to may wait to be told.
            return Ok(self.tending.is_some().then_some(background));
        }
        // With every window closed only what goes on by itself goes on.
        let workers: Vec<_> = match self.tending {
            Some(_) => kernel.running().collect(),
            None => kernel.unattended().collect(),
        };
        for worker in workers {
            let (owner, of) = (worker.owner().clone(), worker.space());
            let rank = match brief.by {
                By::Person => super::rank(of),
                // Nobody waits for it.
                By::Judge => Rank::Everyday,
            };
            let host = self.tiers.space(rank, of.id(), self.files.clone(), &models);
            background.start_on(&rt, host, self.catalog.seat.clone(), owner, worker);
        }
        Ok(Some(background))
    }

    fn how(&self, one: &Opened) -> How {
        let judged = one.brief.by == By::Judge;
        How {
            manner: match one.brief.kind.is_room() && !judged {
                // The person waits for the answer to their own question.
                true => Manner::Asked,
                false => Manner::Weighed,
            },
            worth: self.judge.clone().filter(|_| judged),
            ..How::default()
        }
    }

    /// Runs beside an open conversation until that ends.
    pub async fn run(self, bell: Arc<Notify>, mut wakes: watch::Receiver<()>, cancel: Cancel) {
        let (mut running, mut reported) = (Running::default(), false);
        loop {
            let failed = self.pass(&mut running).await.err();
            if let Some(cause) = &failed
                && !reported
            {
                crate::report()(&format!("the opened spaces wait ({cause})"));
            }
            reported = failed.is_some();
            tokio::select! {
                () = cancel.cancelled() => break,
                () = bell.notified() => running.wake(),
                woken = wakes.changed() => match woken {
                    Ok(()) => running.wake(),
                    Err(_) => break,
                },
                () = tokio::time::sleep(LOOK) => {}
            }
        }
        running.finish(true).await;
    }
}
