// SPDX-License-Identifier: AGPL-3.0-only
//! What the core does with the board of a space that watches real work. It carries what was
//! found in the originals into the memory, offers it to Lachesis as news, lets a longer look
//! run at a provider that takes its time, and finishes a withdrawal that was cut off.
use crate::declared::documents::project_of;
use psys_behavior::notices::{News, Notices};
use psys_cognition::mind::external::{Fact, Originals, Version};
use psys_kit::seat::CoreSeat;
use psys_model::Clock as _;
use psys_outlets::{Cancel, Owner, canon::Reality, run::WorkerError};
use psys_world::space::{
    board::{Pinned, Reader, root, version},
    research::Research,
};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::sync::{Notify, watch};

/// Another process may have moved the board, so look now and then without a wake.
const LOOK: Duration = Duration::from_secs(60);

pub(crate) struct Field {
    pub space: String,
    pub board: Reader,
    pub seat: Arc<dyn CoreSeat>,
    /// The memory, and whose it is. Without one nothing is carried over.
    pub memory: Option<(Arc<Originals>, Owner)>,
    pub notices: Option<Arc<Notices>>,
    /// Rings when something landed on the board.
    pub landed: Arc<Notify>,
    /// Ends the rest of whoever goes through the notices.
    pub told: Arc<Notify>,
    pub research: Option<Research>,
    /// What this process carried over. Doing it again changes nothing and costs reads.
    pub done: Mutex<HashSet<String>>,
}

fn failed(cause: &str) -> WorkerError {
    WorkerError(cause.into())
}

impl Field {
    /// One pass over the whole board.
    pub async fn pass(&self) -> Result<(), WorkerError> {
        self.forget().await?;
        let all = self.board.pinned().await?;
        for pinned in &all {
            let newest = !all
                .iter()
                .any(|other| other.id == pinned.id && other.number > pinned.number);
            self.remember(pinned).await?;
            self.offer(pinned, newest).await?;
        }
        Ok(())
    }

    /// The versions follow an original whose withdrawal reached it alone.
    async fn forget(&self) -> Result<(), WorkerError> {
        let unsure = |_| failed("engine storage unavailable");
        let known = self.board.known().await?;
        let roots: Vec<_> = known.iter().map(|id| root(id)).collect();
        let gone = self.seat.fallen(&roots).await.map_err(unsure)?;
        for id in known.iter().filter(|id| gone.contains(&root(id))) {
            let sources = self.board.sources(id).await?;
            let fallen = self.seat.fallen(&sources).await.map_err(unsure)?;
            for source in sources.iter().filter(|source| !fallen.contains(source)) {
                let gone = self.seat.withdraw_source(&source.id).await;
                gone.map_err(unsure)?;
            }
        }
        Ok(())
    }

    /// Whether this was done in this process already.
    fn once(&self, key: &str) -> bool {
        let done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
        done.contains(key)
    }

    fn mark(&self, key: String) {
        let mut done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
        done.insert(key);
    }

    /// Only words that stand in the original enter the memory, and each names the original.
    async fn remember(&self, pinned: &Pinned) -> Result<(), WorkerError> {
        let (Some((originals, owner)), Some((_, grasp))) = (&self.memory, &pinned.grasp) else {
            return Ok(());
        };
        let key = format!("memory/{}/{}", pinned.id, pinned.number);
        if self.once(&key) {
            return Ok(());
        }
        let facts = grasp.facts.iter().map(|fact| Fact {
            quote: fact.quote.clone(),
            replaces: fact.replaces.clone(),
        });
        let version = Version {
            root: root(&pinned.id),
            source: version(&pinned.id, pinned.number),
            address: pinned.address.clone(),
            title: pinned.title.clone(),
            at: pinned.at,
            workspace: project_of(&pinned.place).into(),
            facts: facts.collect(),
            ended: grasp.ended.clone(),
        };
        let now = crate::live::Wall.now();
        let kept = originals.promote(owner, &version, now).await;
        kept.map_err(|cause| WorkerError(cause.0))?;
        self.mark(key);
        Ok(())
    }

    /// What a version is about, and later what a longer look at it found.
    async fn offer(&self, pinned: &Pinned, newest: bool) -> Result<(), WorkerError> {
        let Some(notices) = self.notices.as_ref().filter(|_| newest) else {
            return Ok(());
        };
        let gist = pinned.grasp.as_ref().map(|(_, grasp)| &grasp.gist);
        let answer = pinned.answer.as_ref().map(|(_, text)| text);
        for (what, text) in [("gist", gist), ("answer", answer)] {
            let Some(text) = text.filter(|text| !text.is_empty()) else {
                continue;
            };
            let about = format!("{}/{}/{what}", self.space, pinned.id);
            let key = format!("{about}/{}", pinned.number);
            if self.once(&key) {
                continue;
            }
            let news = News {
                key: key.clone(),
                about,
                title: pinned.title.clone(),
                text: text.clone(),
                address: pinned.address.clone(),
                reality: Reality::Real,
                sources: pinned.sources(),
            };
            // One that was withdrawn since the board was read is no news. The next pass knows.
            let offered = notices.offer(&news).await.map_err(failed)?;
            self.mark(key);
            if offered {
                self.told.notify_one();
            }
        }
        Ok(())
    }

    /// Runs beside a conversation until that ends. What fails is tried again later and never
    /// reaches the conversation.
    pub async fn run(self, mut wakes: watch::Receiver<()>, cancel: Cancel) {
        let mut reported = false;
        loop {
            let (watching, longer) = tokio::join!(self.pass(), async {
                let Some(research) = &self.research else {
                    return Ok(None);
                };
                let now = crate::live::Wall.now();
                let next = research.advance(now, &cancel).await?;
                Ok::<_, WorkerError>(next.map(|at| at.0.saturating_sub(now.0)))
            });
            let error = watching.err().or(longer.as_ref().err().cloned());
            if let Some(WorkerError(cause)) = &error
                && !std::mem::replace(&mut reported, true)
            {
                crate::report()(&format!(
                    "the space {} waits with what it found ({cause})",
                    self.space
                ));
            }
            reported &= error.is_some();
            let next = longer.ok().flatten().map(Duration::from_millis);
            let rest = next.unwrap_or(LOOK).clamp(Duration::from_secs(1), LOOK);
            tokio::select! {
                () = cancel.cancelled() => return,
                () = self.landed.notified() => {}
                woken = wakes.changed() => if woken.is_err() { return },
                () = tokio::time::sleep(rest) => {}
            }
        }
    }
}
