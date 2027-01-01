// SPDX-License-Identifier: AGPL-3.0-only
//! Connects open decisions to Moirai, which keeps their review dates.
use super::host::Desk;
use crate::protocol::Event;
use psys_behavior::{
    host::Store,
    questions::{Change, Due, Lifecycle, View},
};
use psys_cognition::mind::{
    claim::Moment,
    decision::{Decision, Event as Moved, Status},
};
use psys_kit::{exclusions::Exclusions, project, seat::CoreSeat};
use psys_types::Owner;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct Kept(Decision);

pub(crate) type Questions = psys_behavior::questions::Questions<Kept>;

impl Lifecycle for Kept {
    fn open(now_ms: i64) -> Self {
        Self(Decision::unresolved(Moment(now_ms)))
    }

    fn settled(&self) -> bool {
        matches!(self.0.status(), Status::Confirmed | Status::Discarded)
    }

    fn opened_at(&self) -> i64 {
        self.0.opened_at().0
    }

    fn review_due_at(&self) -> i64 {
        self.0.review_due_at().0
    }

    fn expired(&self, now_ms: i64, pinned: bool) -> bool {
        self.0.expired(Moment(now_ms), pinned)
    }

    fn eligible(&self, now_ms: i64, pinned: bool) -> bool {
        self.0.eligible(Moment(now_ms), pinned)
    }

    fn overdue(&self, now_ms: i64, pinned: bool) -> bool {
        self.0.doctor(Moment(now_ms), pinned)
    }

    fn apply(&mut self, change: Change, now_ms: i64, pinned: bool) -> bool {
        let moved = match change {
            Change::Delivered { at_ms } => Moved::Delivered { at: Moment(at_ms) },
            Change::Confirm => Moved::Confirm,
            Change::KeepDeferred => Moved::KeepDeferred,
            Change::Discard => Moved::Discard,
        };
        self.0.apply(moved, Moment(now_ms), pinned)
    }
}

pub(crate) fn open(
    seat: Arc<dyn CoreSeat>,
    owner: Owner,
    folder: &str,
    exclusions: Exclusions,
) -> Questions {
    let (project, older) = (project::id(folder), project::folders(folder));
    let store = Store::new(seat);
    Questions::new(store, Arc::new(Desk(exclusions)), owner, &project, &older)
}

pub(crate) fn listed(id: u64, decisions: Vec<View>) -> Event {
    Event::Undecided { id, decisions }
}

pub(crate) fn asked(due: Due) -> Event {
    Event::DecisionQuestion {
        decision: due.decision,
        text: due.text,
        options: due.options,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_behavior::questions::{Choice, Overdue};
    use psys_cognition::mind::decision::{ASK_AGAIN_AFTER_MS, REVIEW_AFTER_MS};
    use psys_types::SourceRef;

    const DAY: i64 = 24 * 60 * 60 * 1_000;

    fn source(id: &str) -> SourceRef {
        SourceRef {
            id: id.into(),
            revision: 1,
        }
    }

    fn now() -> i64 {
        psys_model::Clock::now(&crate::live::Wall).0 as i64
    }

    /// The same storage for every folder.
    fn desk(dir: &std::path::Path) -> impl Fn(&str) -> Questions {
        let seat: Arc<dyn CoreSeat> = Arc::new(crate::seat::open(dir.join("seat")).unwrap());
        let owner = Owner::new("desk", "sam", "ada").unwrap();
        let dir = dir.to_owned();
        move |folder: &str| {
            let rules = Exclusions::open(&dir, &owner, &[]).unwrap();
            open(seat.clone(), owner.clone(), folder, rules)
        }
    }

    #[tokio::test]
    async fn an_open_decision_follows_the_dates_of_the_memory_engine() {
        let dir = tempfile::tempdir().unwrap();
        let at = desk(dir.path());
        let here = at("/work");
        here.open().await.unwrap();
        let noted = here.note(source("line/1"), "Which bank to use").await;
        let id = noted.unwrap().remove(0).decision;
        assert_eq!(here.due().await.unwrap(), None);
        let later = now() + REVIEW_AFTER_MS + 1_000;
        assert_eq!(here.due_at(later).await.unwrap().unwrap().decision, id);
        assert_eq!(at("/other").due_at(later).await.unwrap(), None);

        // A delivered question rests, and keeping it open does not end it.
        let asked = Change::Delivered { at_ms: later };
        here.change_at(&id, asked, later).await.unwrap();
        assert_eq!(
            here.decide(&id, Choice::KeepDeferred).await.unwrap().len(),
            1
        );
        let rested = later + ASK_AGAIN_AFTER_MS;
        assert_eq!(here.due_at(rested - 1).await.unwrap(), None);
        assert!(here.due_at(rested).await.unwrap().is_some());

        assert!(here.decide(&id, Choice::Confirm).await.unwrap().is_empty());
        assert_eq!(here.due_at(rested).await.unwrap(), None);
        assert!(here.decide(&id, Choice::Discard).await.is_err());
    }

    #[tokio::test]
    async fn doctor_reports_long_open_decisions_without_changing_them() {
        let dir = tempfile::tempdir().unwrap();
        let at = desk(dir.path());
        let here = at("/work");
        here.open().await.unwrap();
        let mut ids = vec![];
        for (line, text) in [("line/1", "Which bank"), ("line/2", "Which boat")] {
            let listed = here.note(source(line), text).await.unwrap();
            let new = listed.into_iter().find(|d| d.text == text).unwrap();
            ids.push(new.decision);
        }
        assert_eq!(here.decide(&ids[1], Choice::Pin).await.unwrap().len(), 2);
        let day = |days: i64| now() + days * DAY + DAY / 24;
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
        here.change_at(&ids[1], Change::Confirm, day(400))
            .await
            .unwrap();
        let settled = at("/other").overdue_at(day(400)).await.unwrap();
        assert_eq!(settled, Overdue::default());
    }
}
