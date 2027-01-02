// SPDX-License-Identifier: AGPL-3.0-only
//! What the core does with the board of a space that watches real work. It carries what was
//! found in the originals into the memory, offers it to Lachesis as news, lets a longer look
//! run at a provider that takes its time, and finishes a withdrawal that was cut off.
use super::{
    minutes::{Done, retract},
    tending::Back,
};
use crate::declared::{documents::project_of, standing::Gate};
use psys_behavior::notices::{Manner, News, Notices};
use psys_cognition::mind::external::{Fact, Originals, Provenance, SourceKind, Version};
use psys_kit::seat::CoreSeat;
use psys_model::Clock as _;
use psys_outlets::{BoxFuture, Cancel, Owner, canon::Reality, run::WorkerError};
use psys_world::space::{
    board::{Pinned, Reader, root},
    research::Research,
};
use std::{
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::sync::{Notify, watch};

/// Another process may have moved the board, so look now and then without a wake.
const LOOK: Duration = Duration::from_secs(60);

pub(crate) struct Field {
    pub space: String,
    pub board: Reader,
    /// Whether somebody stopped or forgot the whole space meanwhile.
    pub gate: Gate,
    pub reality: Reality,
    pub seat: Arc<dyn CoreSeat>,
    /// The memory, and whose it is. Without one nothing is carried over.
    pub memory: Option<(Arc<Originals>, Owner)>,
    pub notices: Option<Arc<Notices>>,
    /// How its news reaches the person.
    pub manner: Manner,
    pub back: Option<Back>,
    /// Rings after each look at the board.
    pub seen: Arc<Notify>,
    /// Rings when something landed on the board.
    pub landed: Arc<Notify>,
    /// Ends the rest of whoever goes through the notices.
    pub told: Arc<Notify>,
    pub research: Option<Research>,
    /// What this process carried over. Doing it again changes nothing and costs reads.
    pub done: Mutex<Done>,
}

fn failed(cause: &str) -> WorkerError {
    WorkerError(cause.into())
}

/// What a version has to say, by kind. The answer takes the place of a gist that was not told
/// yet, so it brings the gist along.
fn pieces(gist: &str, answer: &str) -> Vec<(&'static str, String)> {
    let mut all = vec![("gist", gist.trim().to_owned())];
    if !answer.trim().is_empty() {
        let both = format!("{} {}", gist.trim(), answer.trim());
        all.push(("answer", both.trim().to_owned()));
    }
    all.retain(|(_, text)| !text.is_empty());
    all
}

/// Whether a later version leaves nothing to say about this one. A later one that brings no
/// news does not take away what this one brought.
fn overtakes(other: &Pinned, pinned: &Pinned) -> bool {
    let silent = other.grasp.as_ref().is_some_and(|(_, grasp)| !grasp.news);
    other.id == pinned.id && other.number > pinned.number && !silent
}

impl Field {
    /// One pass over the whole board.
    pub async fn pass(&self) -> Result<(), WorkerError> {
        self.forget().await?;
        let standing = self.gate.now().await?;
        self.since(standing.last());
        if standing.ended.is_some() {
            if let Some(notices) = &self.notices {
                retract(notices.clone(), vec![self.space.clone()]).await;
            }
            return Ok(());
        }
        // Asked before the board is read. What lands in between would be missing from the line.
        let back = self.back.as_ref().filter(|back| back.caught_up());
        let all = self.board.pinned().await?;
        for pinned in &all {
            let newest = !all.iter().any(|other| overtakes(other, pinned));
            self.remember(pinned).await?;
            self.offer(pinned, newest).await?;
        }
        if let (Some(back), Some(notices)) = (back, &self.notices) {
            back.greet(notices, &self.space, &all).await;
        }
        self.seen.notify_one();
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

    fn since(&self, last: u64) {
        let mut done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
        done.since(last);
    }

    /// Whether this was done in this process already.
    fn once(&self, key: &str) -> bool {
        let done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
        done.keys.contains(key)
    }

    fn mark(&self, key: String) {
        let mut done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
        done.keys.insert(key);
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
            from: Provenance {
                real: self.reality == Reality::Real,
                ..Provenance::person(SourceKind::Document)
            },
            root: root(&pinned.id),
            source: pinned.version(),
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
        let told = pinned.grasp.as_ref().filter(|(_, grasp)| grasp.news);
        let gist = told.map(|(_, grasp)| grasp.gist.as_str());
        let answer = pinned.answer.as_ref().map(|(_, text)| text.as_str());
        let about = format!("{}/{}", self.space, pinned.id);
        for (what, text) in pieces(gist.unwrap_or_default(), answer.unwrap_or_default()) {
            let key = format!("{about}/{what}/{}", pinned.number);
            if self.once(&key) {
                continue;
            }
            let news = News {
                key: key.clone(),
                // All there is to say about one document, so what an older version brought goes.
                about: about.clone(),
                version: pinned.number,
                title: pinned.title.clone(),
                text,
                address: pinned.address.clone(),
                reality: self.reality,
                manner: self.manner,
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
    pub async fn run(self, wakes: watch::Receiver<()>, cancel: Cancel) {
        let pass = || -> BoxFuture<'_, _> { Box::pin(self.pass()) };
        let cancelled = &cancel;
        let longer = self.research.as_ref().map(|research| {
            move || -> BoxFuture<'_, _> {
                Box::pin(async move {
                    let now = crate::live::Wall.now();
                    let next = research.advance(now, cancelled).await?;
                    Ok(next.map(|at| Duration::from_millis(at.0.saturating_sub(now.0))))
                })
            }
        });
        let report = |cause: &str| {
            crate::report()(&format!(
                "the space {} waits with what it found ({cause})",
                self.space
            ));
        };
        let caught_up = || -> BoxFuture<'_, ()> {
            match &self.back {
                Some(back) => Box::pin(back.ready()),
                None => Box::pin(std::future::pending()),
            }
        };
        beside(
            pass,
            longer,
            (&self.landed, caught_up),
            wakes,
            &cancel,
            report,
        )
        .await;
    }
}

/// Goes over the board again and again, and beside that as far with the longer looks as it can
/// now. A provider may take a minute to answer, and what lands on the board meanwhile does not
/// wait for it.
async fn beside<'a>(
    pass: impl Fn() -> BoxFuture<'a, Result<(), WorkerError>>,
    longer: Option<impl Fn() -> BoxFuture<'a, Result<Option<Duration>, WorkerError>>>,
    (landed, caught_up): (&Notify, impl Fn() -> BoxFuture<'a, ()>),
    wakes: watch::Receiver<()>,
    cancel: &Cancel,
    report: impl Fn(&str),
) {
    // What landed may ask for a longer look, and an answer to one is news for the board. A pass
    // after an answer asks for no look, or the two would wake each other for ever.
    let (asked, answered) = (Notify::new(), Notify::new());
    let tell = |error: Option<WorkerError>, reported: &mut bool| {
        if let Some(WorkerError(cause)) = &error
            && !std::mem::replace(reported, true)
        {
            report(cause);
        }
        *reported &= error.is_some();
    };
    let watching = async {
        let (mut wakes, mut reported) = (wakes.clone(), false);
        loop {
            tell(pass().await.err(), &mut reported);
            tokio::select! {
                () = cancel.cancelled() => return,
                () = landed.notified() => asked.notify_one(),
                () = answered.notified() => {}
                () = caught_up() => {}
                woken = wakes.changed() => if woken.is_err() { return },
                () = tokio::time::sleep(LOOK) => {}
            }
        }
    };
    let looking = async {
        let Some(longer) = longer else {
            return;
        };
        let (mut wakes, mut reported) = (wakes.clone(), false);
        loop {
            let next = longer().await;
            answered.notify_one();
            tell(next.as_ref().err().cloned(), &mut reported);
            let rest = next.ok().flatten().unwrap_or(LOOK);
            tokio::select! {
                () = cancel.cancelled() => return,
                () = asked.notified() => {}
                woken = wakes.changed() => if woken.is_err() { return },
                () = tokio::time::sleep(rest.clamp(Duration::from_secs(1), LOOK)) => {}
            }
        }
    };
    tokio::join!(watching, looking);
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::Instant;

    fn never() -> BoxFuture<'static, ()> {
        Box::pin(std::future::pending())
    }

    #[tokio::test(start_paused = true)]
    async fn a_provider_that_takes_a_minute_holds_back_nothing_that_lands_meanwhile() {
        const SLOW: Duration = Duration::from_secs(63);
        let begun = Instant::now();
        let (passes, looks) = (Mutex::new(vec![]), Mutex::new(vec![]));
        let pass = || -> BoxFuture<'_, _> {
            passes.lock().unwrap().push(begun.elapsed().as_secs());
            Box::pin(async { Ok(()) })
        };
        let longer = || -> BoxFuture<'_, _> {
            looks.lock().unwrap().push(begun.elapsed().as_secs());
            Box::pin(async {
                tokio::time::sleep(SLOW).await;
                Ok(Some(Duration::from_secs(3_600)))
            })
        };
        let (landed, cancel) = (Notify::new(), Cancel::default());
        let (_wake, wakes) = watch::channel(());
        let changes = async {
            for _ in 0..2 {
                tokio::time::sleep(Duration::from_secs(5)).await;
                landed.notify_one();
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
            cancel.cancel();
        };
        let run = beside(
            pass,
            Some(longer),
            (&landed, never),
            wakes,
            &cancel,
            |why| panic!("{why}"),
        );
        tokio::join!(run, changes);
        // Each change is taken as it lands, and the answer of the look once it is there.
        assert_eq!(*passes.lock().unwrap(), [0, 5, 10, 63]);
        // What landed during the look is looked at right after it, and only once.
        assert_eq!(*looks.lock().unwrap(), [0, 63]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failure_is_said_once_until_it_is_over_and_the_end_ends_both() {
        let said = Mutex::new(0);
        type Longer = fn() -> BoxFuture<'static, Result<Option<Duration>, WorkerError>>;
        let fails = || -> BoxFuture<'_, _> { Box::pin(async { Err(WorkerError("away".into())) }) };
        let (wake, wakes) = watch::channel(());
        let (landed, cancel) = (Notify::new(), Cancel::default());
        let report = |_: &str| *said.lock().unwrap() += 1;
        let run = beside(
            fails,
            None::<Longer>,
            (&landed, never),
            wakes,
            &cancel,
            report,
        );
        let end = async {
            tokio::time::sleep(LOOK * 3).await;
            drop(wake);
        };
        tokio::join!(run, end);
        assert_eq!(*said.lock().unwrap(), 1);
    }

    #[test]
    fn an_answer_brings_the_gist_whose_place_it_takes() {
        assert_eq!(
            pieces("The fee rises.", ""),
            [("gist", "The fee rises.".into())]
        );
        let both = pieces("The fee rises.", " It still pays off.");
        assert_eq!(
            both[1],
            ("answer", "The fee rises. It still pays off.".into())
        );
        assert!(pieces(" ", "").is_empty());
    }
}
