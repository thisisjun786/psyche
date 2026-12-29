// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Decisions the person has left open. They mark one, and a later session asks
//! about it once its review is due. Only their answer settles it.
use super::log::{ATTEMPTS, BUSY, ENGINE, Log, Row, UNAVAILABLE, record};
use crate::{
    live::Wall,
    protocol::{DecisionChoice, DecisionView, Event},
};
use psyche_behavior::decision::{Entry, Reader, question};
use psyche_cognition::mind::{
    claim::Moment,
    decision::{Decision, Event as Change, Status},
};
use psyche_kit::{exclusions::Exclusions, seat::CoreSeat};
use psyche_model::Clock;
use psyche_types::{Owner, SourceRef};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::Arc;

const DECISION: &str = "pieria_decision";
const TEXT_CHARS: usize = 500;
const UNKNOWN: &str = "No such open decision. See /undecided.";

#[derive(Clone, Serialize, Deserialize)]
struct Saved {
    decision: String,
    /// Names the folder it belongs to without storing its path.
    project: String,
    text: String,
    state: Decision,
    /// The person wants to keep it open for as long as it takes.
    #[serde(default)]
    pinned: bool,
}

/// What a health check finds, without changing anything.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Overdue {
    /// Open for too long in this folder: its ID, how many days, and its words
    /// unless the person has excluded some of them since.
    pub here: Vec<(String, i64, Option<String>)>,
    pub elsewhere: usize,
}

struct Kept {
    seq: u64,
    saved: Saved,
    /// The message it came from. Forgetting that message erases it.
    source: SourceRef,
}

pub(crate) struct Questions {
    log: Log,
    owner: Owner,
    project: String,
    exclusions: Exclusions,
}

fn now() -> Moment {
    Moment(i64::try_from(Wall.now().0).unwrap_or(i64::MAX))
}

fn digest(text: &str) -> String {
    base16ct::lower::encode_string(&Sha256::digest(text))
}

impl Questions {
    pub fn new(
        seat: Arc<dyn CoreSeat>,
        owner: Owner,
        folder: &str,
        exclusions: Exclusions,
    ) -> Self {
        Self {
            log: Log {
                seat,
                owner: owner.clone(),
            },
            owner,
            project: digest(folder),
            exclusions,
        }
    }

    pub async fn open(&self) -> Result<(), &'static str> {
        self.log.seat.start(ENGINE).await.map_err(|_| UNAVAILABLE)?;
        self.load().await.map(drop)
    }

    async fn load(&self) -> Result<(u64, Vec<Kept>), &'static str> {
        let (latest, kept, stale) = self.scan().await?;
        for seq in stale {
            self.log.retire(seq).await?;
        }
        Ok((latest, kept))
    }

    /// The open rows, and those that a later one settled or replaced.
    async fn scan(&self) -> Result<(u64, Vec<Kept>, Vec<u64>), &'static str> {
        const DAMAGED: &str = "Decision records are damaged.";
        let read = self.log.read().await?;
        let mut kept: Vec<Kept> = vec![];
        let mut stale = vec![];
        for row in read.rows {
            if row.proposal.kind != DECISION {
                continue;
            }
            let saved: Saved = serde_json::from_str(&row.proposal.body.0).map_err(|_| DAMAGED)?;
            let [source] = row.proposal.made_from.as_slice() else {
                return Err(DAMAGED);
            };
            // A newer row replaces one whose removal was interrupted.
            if let Some(at) = kept.iter().position(|k| k.saved.decision == saved.decision) {
                stale.push(kept.remove(at).seq);
            }
            kept.push(Kept {
                seq: row.seq,
                saved,
                source: source.clone(),
            });
        }
        // A settled row goes last. Erased first, it would reopen the older one.
        kept.retain(|k| {
            let settled = matches!(
                k.saved.state.status(),
                Status::Confirmed | Status::Discarded
            );
            if settled {
                stale.push(k.seq);
            }
            !settled
        });
        Ok((read.latest, kept, stale))
    }

    /// Decisions of this owner that have been open for too long. It writes
    /// nothing, and a finding is never an error.
    pub async fn overdue(&self) -> Result<Overdue, &'static str> {
        self.overdue_at(now()).await
    }

    pub(crate) async fn overdue_at(&self, now: Moment) -> Result<Overdue, &'static str> {
        const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
        let (_, kept, _) = self.scan().await?;
        let mut found = Overdue::default();
        for Kept { saved, .. } in kept {
            if !saved.state.doctor(now, saved.pinned) {
                continue;
            }
            if saved.project != self.project {
                found.elsewhere += 1;
                continue;
            }
            let days = (now.0 - saved.state.opened_at().0) / DAY_MS;
            let shown = self.exclusions.receipt(saved.text.clone());
            let text = shown.filter(|shown| *shown == saved.text);
            found.here.push((saved.decision, days, text));
        }
        Ok(found)
    }

    fn here<'a>(&self, kept: &'a [Kept], now: Moment) -> impl Iterator<Item = &'a Kept> {
        kept.iter().filter(move |k| {
            k.saved.project == self.project && !k.saved.state.expired(now, k.saved.pinned)
        })
    }

    pub async fn list(&self, id: u64) -> Result<Event, &'static str> {
        let (_, kept) = self.load().await?;
        let decisions = self
            .here(&kept, now())
            .map(|k| DecisionView {
                decision: k.saved.decision.clone(),
                text: k.saved.text.clone(),
                review_due_ms: u64::try_from(k.saved.state.review_due_at().0).unwrap_or(0),
            })
            .collect();
        Ok(Event::Undecided { id, decisions })
    }

    pub async fn note(
        &self,
        id: u64,
        source: SourceRef,
        text: &str,
    ) -> Result<Event, &'static str> {
        let text = text.trim();
        if text.chars().count() > TEXT_CHARS || text.chars().any(char::is_control) {
            return Err("Use one short line.");
        }
        if self.exclusions.receipt(text.into()).as_deref() != Some(text) {
            return Err("An exclusion covers this text. Nothing was saved.");
        }
        for _ in 0..ATTEMPTS {
            let (latest, kept) = self.load().await?;
            if self
                .here(&kept, now())
                .any(|k| k.source.id == source.id && k.saved.text == text)
            {
                return self.list(id).await;
            }
            let saved = Saved {
                decision: digest(&format!("{}/{latest}", source.id))[..8].into(),
                project: self.project.clone(),
                text: text.into(),
                state: Decision::unresolved(now()),
                pinned: false,
            };
            let row = Row::new(DECISION, &saved).from(source.clone());
            if self.log.append(latest, vec![row]).await?.is_some() {
                return self.list(id).await;
            }
        }
        Err(BUSY)
    }

    /// False if another session changed the records after `latest`.
    async fn replace(&self, latest: u64, old: &Kept, new: &Saved) -> Result<bool, &'static str> {
        let row = Row::new(DECISION, new).from(old.source.clone());
        Ok(self.log.append(latest, vec![row]).await?.is_some())
    }

    /// Save the change. The next load erases what it replaced, and the whole
    /// decision once it is settled.
    async fn change(&self, decision: &str, event: Change) -> Result<(), &'static str> {
        self.change_at(decision, event, now()).await
    }

    pub(crate) async fn change_at(
        &self,
        decision: &str,
        event: Change,
        now: Moment,
    ) -> Result<(), &'static str> {
        let apply = |saved: &mut Saved| saved.state.apply(event, now, saved.pinned);
        self.update(decision, now, apply).await
    }

    async fn update(
        &self,
        decision: &str,
        now: Moment,
        change: impl Fn(&mut Saved) -> bool,
    ) -> Result<(), &'static str> {
        for _ in 0..ATTEMPTS {
            let (latest, kept) = self.load().await?;
            let Some(old) = self.here(&kept, now).find(|k| k.saved.decision == decision) else {
                return Err(UNKNOWN);
            };
            let mut saved = old.saved.clone();
            if !change(&mut saved) {
                return Ok(());
            }
            if self.replace(latest, old, &saved).await? {
                return self.load().await.map(drop);
            }
        }
        Err(BUSY)
    }

    pub async fn decide(
        &self,
        id: u64,
        decision: &str,
        choice: DecisionChoice,
    ) -> Result<Event, &'static str> {
        match choice {
            DecisionChoice::Confirm => self.change(decision, Change::Confirm).await?,
            DecisionChoice::KeepDeferred => self.change(decision, Change::KeepDeferred).await?,
            DecisionChoice::Discard => self.change(decision, Change::Discard).await?,
            DecisionChoice::Pin => {
                let pin = |saved: &mut Saved| !std::mem::replace(&mut saved.pinned, true);
                self.update(decision, now(), pin).await?;
            }
        }
        self.list(id).await
    }

    /// The one decision to ask about at this time, if any is due.
    pub async fn due(&self) -> Result<Option<Event>, &'static str> {
        self.due_at(now()).await
    }

    pub(crate) async fn due_at(&self, now: Moment) -> Result<Option<Event>, &'static str> {
        let (_, kept) = self.load().await?;
        let entries: Vec<_> = self
            .here(&kept, now)
            .filter(|k| k.saved.state.eligible(now, k.saved.pinned))
            .map(|k| Entry {
                owner: &self.owner,
                seat: self.owner.agent(),
                project: &k.saved.project,
                source: record(k.seq),
                text: &k.saved.text,
                review_due_at: k.saved.state.review_due_at().0,
            })
            .collect();
        let reader = Reader {
            owner: &self.owner,
            seat: self.owner.agent(),
            project: &self.project,
        };
        // The person may have excluded some of its words since.
        let readable = |source: &SourceRef| {
            kept.iter().any(|k| {
                record(k.seq) == *source
                    && self.exclusions.receipt(k.saved.text.clone()).as_ref() == Some(&k.saved.text)
            })
        };
        let Some(asked) = question(reader, &entries, readable) else {
            return Ok(None);
        };
        let found = kept.iter().find(|k| record(k.seq) == asked.source);
        Ok(found.map(|k| Event::DecisionQuestion {
            decision: k.saved.decision.clone(),
            text: asked.text.into(),
            options: asked.options.iter().map(|o| o.id().into()).collect(),
        }))
    }

    /// Only a question that was written out to the person starts the pause.
    pub async fn delivered(&self, decision: &str) -> Result<(), &'static str> {
        self.change(decision, Change::Delivered { at: now() }).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psyche_cognition::mind::decision::{ASK_AGAIN_AFTER_MS, REVIEW_AFTER_MS};

    fn source(id: &str) -> SourceRef {
        SourceRef {
            id: id.into(),
            revision: 1,
        }
    }

    fn views(event: Event) -> Vec<DecisionView> {
        let Event::Undecided { decisions, .. } = event else {
            panic!("{event:?}")
        };
        decisions
    }

    #[tokio::test]
    async fn an_open_decision_is_asked_once_when_due_and_settled_by_the_person() {
        let dir = tempfile::tempdir().unwrap();
        let seat: Arc<dyn CoreSeat> = Arc::new(crate::seat::open(dir.path().join("seat")).unwrap());
        let owner = Owner::new("desk", "sam", "ada").unwrap();
        let at = |folder: &str| {
            Questions::new(
                seat.clone(),
                owner.clone(),
                folder,
                Exclusions::open(dir.path(), &owner, &[]).unwrap(),
            )
        };
        let here = at("/work");
        here.open().await.unwrap();
        let noted = here.note(1, source("line/1"), "Which bank to use").await;
        let [view] = views(noted.unwrap()).try_into().unwrap();
        // The same words from the same message are one decision.
        let again = here.note(2, source("line/1"), "Which bank to use").await;
        assert_eq!(views(again.unwrap()).len(), 1);
        assert_eq!(here.due().await.unwrap(), None);

        let later = Moment(now().0 + REVIEW_AFTER_MS + 1_000);
        let due = here.due_at(later).await.unwrap();
        let Some(Event::DecisionQuestion {
            decision,
            text,
            options,
        }) = due
        else {
            panic!("{due:?}")
        };
        assert_eq!((&decision, &*text), (&view.decision, "Which bank to use"));
        assert_eq!(options, ["confirm", "keep_deferred", "discard"]);
        // Another folder never hears about it.
        assert_eq!(at("/other").due_at(later).await.unwrap(), None);
        assert!(views(at("/other").list(3).await.unwrap()).is_empty());

        // A delivered question rests, and keeping it open does not end it.
        here.change(&decision, Change::Delivered { at: now() })
            .await
            .unwrap();
        let kept = here
            .decide(4, &decision, DecisionChoice::KeepDeferred)
            .await;
        assert_eq!(views(kept.unwrap()).len(), 1);
        let (_, kept) = here.load().await.unwrap();
        let state = &kept[0].saved.state;
        assert!(state.last_asked_at().is_some() && state.deferred_at().is_some());
        let asked = state.last_asked_at().unwrap().0;
        assert!(!state.eligible(Moment(asked + ASK_AGAIN_AFTER_MS - 1), false));

        let left = here.decide(5, &decision, DecisionChoice::Confirm).await;
        assert!(views(left.unwrap()).is_empty());
        assert_eq!(here.due_at(later).await.unwrap(), None);
        let gone = here.decide(6, &decision, DecisionChoice::Discard).await;
        assert_eq!(gone, Err(UNKNOWN));
        let stored = std::fs::read_dir(dir.path()).unwrap().count();
        assert!(stored > 0);
    }

    #[tokio::test]
    async fn doctor_reports_long_open_decisions_without_changing_them() {
        const DAY: i64 = 24 * 60 * 60 * 1_000;
        let dir = tempfile::tempdir().unwrap();
        let seat: Arc<dyn CoreSeat> = Arc::new(crate::seat::open(dir.path().join("seat")).unwrap());
        let owner = Owner::new("desk", "sam", "ada").unwrap();
        let rules = || Exclusions::open(dir.path(), &owner, &[]).unwrap();
        let at = |folder: &str| Questions::new(seat.clone(), owner.clone(), folder, rules());
        let here = at("/work");
        here.open().await.unwrap();
        let mut ids = vec![];
        for (line, text) in [("line/1", "Which bank"), ("line/2", "Which boat")] {
            let listed = views(here.note(1, source(line), text).await.unwrap());
            ids.push(
                listed
                    .into_iter()
                    .find(|d| d.text == text)
                    .unwrap()
                    .decision,
            );
        }
        let pinned = here.decide(2, &ids[1], DecisionChoice::Pin).await.unwrap();
        assert_eq!(views(pinned).len(), 2);
        let day = |days: i64| Moment(now().0 + days * DAY + DAY / 24);
        let before = here.log.latest().await.unwrap();
        assert_eq!(here.overdue_at(day(182)).await, Ok(Overdue::default()));
        let found = here.overdue_at(day(183)).await.unwrap();
        let bank = (ids[0].clone(), 183, Some("Which bank".into()));
        assert_eq!(found.here.len(), 2);
        assert!(found.here.contains(&bank), "{found:?}");
        // Another folder learns that there is something, not what.
        let other = at("/other").overdue_at(day(183)).await.unwrap();
        assert_eq!((other.here.len(), other.elsewhere), (0, 2));
        // Only the pinned one outlives a year, and it can still be settled.
        let found = here.overdue_at(day(365)).await.unwrap();
        assert_eq!(found.here.len(), 1);
        assert_eq!(found.here[0].0, ids[1]);
        assert_eq!(here.log.latest().await.unwrap(), before);
        here.change_at(&ids[1], Change::Confirm, day(400))
            .await
            .unwrap();
        let settled = at("/other").overdue_at(day(400)).await.unwrap();
        assert_eq!(settled, Overdue::default());
    }

    #[tokio::test]
    async fn a_settled_decision_stays_settled_beside_another_session() {
        let dir = tempfile::tempdir().unwrap();
        let seat: Arc<dyn CoreSeat> = Arc::new(crate::seat::open(dir.path().join("seat")).unwrap());
        let owner = Owner::new("desk", "sam", "ada").unwrap();
        let session = || {
            let rules = Exclusions::open(dir.path(), &owner, &[]).unwrap();
            Questions::new(seat.clone(), owner.clone(), "/work", rules)
        };
        let (here, other) = (session(), session());
        here.open().await.unwrap();
        for (line, event) in [("line/1", Change::Confirm), ("line/2", Change::Discard)] {
            let noted = here.note(1, source(line), "Which bank to use").await;
            let [view] = views(noted.unwrap()).try_into().unwrap();
            let settle = |kept: &Kept| {
                let mut saved = kept.saved.clone();
                assert!(saved.state.apply(event, now(), false));
                saved
            };

            // The other session writes between this one's read and its answer.
            let (latest, kept) = here.load().await.unwrap();
            other.delivered(&view.decision).await.unwrap();
            let settled = settle(&kept[0]);
            assert!(!here.replace(latest, &kept[0], &settled).await.unwrap());

            // Settled first, the other session's late write is refused, also
            // while the replaced row still waits to be erased.
            let (latest, kept) = here.load().await.unwrap();
            let settled = settle(&kept[0]);
            assert!(here.replace(latest, &kept[0], &settled).await.unwrap());
            let mut late = kept[0].saved.clone();
            assert!(late.state.apply(Change::KeepDeferred, now(), false));
            assert!(!other.replace(latest, &kept[0], &late).await.unwrap());

            assert!(views(other.list(2).await.unwrap()).is_empty());
            assert!(here.log.read().await.unwrap().rows.is_empty());
            assert_eq!(other.delivered(&view.decision).await, Err(UNKNOWN));
        }
    }

    #[tokio::test]
    async fn forgetting_the_message_takes_the_decision_along() {
        let dir = tempfile::tempdir().unwrap();
        let seat: Arc<dyn CoreSeat> = Arc::new(crate::seat::open(dir.path().join("seat")).unwrap());
        let owner = Owner::new("desk", "sam", "ada").unwrap();
        let rules = Exclusions::open(dir.path(), &owner, &[]).unwrap();
        let here = Questions::new(seat.clone(), owner, "/work", rules);
        here.open().await.unwrap();
        here.note(1, source("line/1"), "Which bank to use")
            .await
            .unwrap();
        seat.withdraw_source("line/1").await.unwrap();
        assert!(views(here.list(2).await.unwrap()).is_empty());
    }
}
