// SPDX-License-Identifier: AGPL-3.0-only
//! Decisions the person has left open. They mark one, and a later session asks
//! about it once its review is due. Only their answer settles it. The host
//! binds whatever keeps the review dates as [`Lifecycle`].
use crate::{
    decision::{Entry, Reader, question},
    host::{Host, Store},
    log::{ATTEMPTS, BUSY, Log, Row, record},
};
use psys_types::{Owner, SourceRef};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{marker::PhantomData, sync::Arc};

/// What happened to an open decision. The host has authenticated it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// The question reached the person at this time.
    Delivered {
        at_ms: i64,
    },
    Confirm,
    KeepDeferred,
    Discard,
}

/// The dates and status of one decision, in milliseconds since 1970. `pinned`
/// means that the person wants to keep it open for as long as it takes.
pub trait Lifecycle: Clone + Send + Sync + Serialize + DeserializeOwned {
    fn open(now_ms: i64) -> Self;
    /// Confirmed or discarded.
    fn settled(&self) -> bool;
    fn opened_at(&self) -> i64;
    fn review_due_at(&self) -> i64;
    fn expired(&self, now_ms: i64, pinned: bool) -> bool;
    /// Due for review, and not asked about a short while ago.
    fn eligible(&self, now_ms: i64, pinned: bool) -> bool;
    /// Open for so long that a health check mentions it.
    fn overdue(&self, now_ms: i64, pinned: bool) -> bool;
    /// Returns whether anything changed and needs saving.
    fn apply(&mut self, change: Change, now_ms: i64, pinned: bool) -> bool;
}

/// The person's answer about one open decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Choice {
    /// Settled. It is removed from the list.
    Confirm,
    KeepDeferred,
    Discard,
    /// Keep it open past its deadline.
    Pin,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct View {
    pub decision: String,
    pub text: String,
    pub review_due_ms: u64,
}

/// One question to show now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Due {
    pub decision: String,
    pub text: String,
    pub options: Vec<String>,
}

const DECISION: &str = "pieria_decision";
const TEXT_CHARS: usize = 500;
const UNKNOWN: &str = "No such open decision. See /undecided.";

#[derive(Clone, Serialize, Deserialize)]
#[serde(bound(deserialize = "D: DeserializeOwned"))]
struct Saved<D> {
    decision: String,
    /// Names the project it belongs to without storing a path.
    project: String,
    text: String,
    state: D,
    /// The person wants to keep it open for as long as it takes.
    #[serde(default)]
    pinned: bool,
}

/// What a health check finds, without changing anything.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Overdue {
    /// Open for too long in this project: its ID, how many days, and its words
    /// unless the person has excluded some of them since.
    pub here: Vec<(String, i64, Option<String>)>,
    pub elsewhere: usize,
}

struct Kept<D> {
    seq: u64,
    saved: Saved<D>,
    /// The stored row still has an earlier name of this project.
    renamed: bool,
    /// The message it came from. Forgetting that message erases it.
    source: SourceRef,
}

/// The open decisions of one agent and project.
pub struct Questions<D> {
    log: Log,
    owner: Owner,
    project: String,
    /// How an earlier version named the folders of this project.
    older: Vec<String>,
    lifecycle: PhantomData<fn() -> D>,
}

fn digest(text: &str) -> String {
    base16ct::lower::encode_string(&Sha256::digest(text))
}

impl<D: Lifecycle> Questions<D> {
    /// `project` is the stable name that rules and memory use too. An earlier
    /// version kept a digest of each folder instead. Its decisions of these
    /// `folders` stay open and take the new name.
    pub fn new(
        store: Store,
        host: Arc<dyn Host>,
        owner: Owner,
        project: &str,
        folders: &[String],
    ) -> Self {
        Self {
            log: Log {
                store,
                host,
                owner: owner.clone(),
            },
            owner,
            project: project.into(),
            older: folders.iter().map(|folder| digest(folder)).collect(),
            lifecycle: PhantomData,
        }
    }

    fn now(&self) -> i64 {
        i64::try_from(self.log.host.now().0).unwrap_or(i64::MAX)
    }

    /// Whether the person may still read exactly these words.
    fn readable(&self, text: &str) -> bool {
        self.log.host.permitted(text).as_deref() == Some(text)
    }

    pub async fn open(&self) -> Result<(), &'static str> {
        self.log.start().await?;
        for _ in 0..ATTEMPTS {
            let (latest, kept) = self.load().await?;
            let old = kept.iter().filter(|k| k.renamed);
            let rows: Vec<_> = old
                .map(|k| Row::new(DECISION, &k.saved).from(k.source.clone()))
                .collect();
            if rows.is_empty() {
                return Ok(());
            }
            // The next load erases what these replace.
            self.log.append(latest, rows).await?;
        }
        Err(BUSY)
    }

    async fn load(&self) -> Result<(u64, Vec<Kept<D>>), &'static str> {
        let (latest, kept, stale) = self.scan().await?;
        for seq in stale {
            self.log.retire(seq).await?;
        }
        Ok((latest, kept))
    }

    /// The open rows, and those that a later one settled or replaced.
    async fn scan(&self) -> Result<(u64, Vec<Kept<D>>, Vec<u64>), &'static str> {
        const DAMAGED: &str = "Decision records are damaged.";
        let read = self.log.read().await?;
        let mut kept: Vec<Kept<D>> = vec![];
        let mut stale = vec![];
        for row in read.rows {
            if row.proposal.kind != DECISION {
                continue;
            }
            let mut saved: Saved<D> =
                serde_json::from_str(&row.proposal.body.0).map_err(|_| DAMAGED)?;
            let renamed = self.older.contains(&saved.project);
            if renamed {
                saved.project.clone_from(&self.project);
            }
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
                renamed,
                source: source.clone(),
            });
        }
        // A settled row goes last. Erased first, it would reopen the older one.
        kept.retain(|k| {
            let settled = k.saved.state.settled();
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
        self.overdue_at(self.now()).await
    }

    pub async fn overdue_at(&self, now: i64) -> Result<Overdue, &'static str> {
        const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
        let (_, kept, _) = self.scan().await?;
        let mut found = Overdue::default();
        for Kept { saved, .. } in kept {
            if !saved.state.overdue(now, saved.pinned) {
                continue;
            }
            if saved.project != self.project {
                found.elsewhere += 1;
                continue;
            }
            let days = (now - saved.state.opened_at()) / DAY_MS;
            let text = Some(saved.text).filter(|text| self.readable(text));
            found.here.push((saved.decision, days, text));
        }
        Ok(found)
    }

    fn here<'a>(&self, kept: &'a [Kept<D>], now: i64) -> impl Iterator<Item = &'a Kept<D>> {
        kept.iter().filter(move |k| {
            k.saved.project == self.project && !k.saved.state.expired(now, k.saved.pinned)
        })
    }

    pub async fn list(&self) -> Result<Vec<View>, &'static str> {
        let (_, kept) = self.load().await?;
        let views = self
            .here(&kept, self.now())
            .map(|k| View {
                decision: k.saved.decision.clone(),
                text: k.saved.text.clone(),
                review_due_ms: u64::try_from(k.saved.state.review_due_at()).unwrap_or(0),
            })
            .collect();
        Ok(views)
    }

    pub async fn note(&self, source: SourceRef, text: &str) -> Result<Vec<View>, &'static str> {
        let text = text.trim();
        if text.chars().count() > TEXT_CHARS || text.chars().any(char::is_control) {
            return Err("Use one short line.");
        }
        if !self.readable(text) {
            return Err("An exclusion covers this text. Nothing was saved.");
        }
        for _ in 0..ATTEMPTS {
            let (latest, kept) = self.load().await?;
            if self
                .here(&kept, self.now())
                .any(|k| k.source.id == source.id && k.saved.text == text)
            {
                return self.list().await;
            }
            let saved = Saved {
                decision: digest(&format!("{}/{latest}", source.id))[..8].into(),
                project: self.project.clone(),
                text: text.into(),
                state: D::open(self.now()),
                pinned: false,
            };
            let row = Row::new(DECISION, &saved).from(source.clone());
            if self.log.append(latest, vec![row]).await?.is_some() {
                return self.list().await;
            }
        }
        Err(BUSY)
    }

    /// False if another session changed the records after `latest`.
    async fn replace(
        &self,
        latest: u64,
        old: &Kept<D>,
        new: &Saved<D>,
    ) -> Result<bool, &'static str> {
        let row = Row::new(DECISION, new).from(old.source.clone());
        Ok(self.log.append(latest, vec![row]).await?.is_some())
    }

    /// Save the change. The next load erases what it replaced, and the whole
    /// decision once it is settled.
    async fn change(&self, decision: &str, change: Change) -> Result<(), &'static str> {
        self.change_at(decision, change, self.now()).await
    }

    pub async fn change_at(
        &self,
        decision: &str,
        change: Change,
        now: i64,
    ) -> Result<(), &'static str> {
        let apply = |saved: &mut Saved<D>| saved.state.apply(change, now, saved.pinned);
        self.update(decision, now, apply).await
    }

    async fn update(
        &self,
        decision: &str,
        now: i64,
        change: impl Fn(&mut Saved<D>) -> bool,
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

    pub async fn decide(&self, decision: &str, choice: Choice) -> Result<Vec<View>, &'static str> {
        match choice {
            Choice::Confirm => self.change(decision, Change::Confirm).await?,
            Choice::KeepDeferred => self.change(decision, Change::KeepDeferred).await?,
            Choice::Discard => self.change(decision, Change::Discard).await?,
            Choice::Pin => {
                let pin = |saved: &mut Saved<D>| !std::mem::replace(&mut saved.pinned, true);
                self.update(decision, self.now(), pin).await?;
            }
        }
        self.list().await
    }

    /// The one decision to ask about at this time, if any is due.
    pub async fn due(&self) -> Result<Option<Due>, &'static str> {
        self.due_at(self.now()).await
    }

    pub async fn due_at(&self, now: i64) -> Result<Option<Due>, &'static str> {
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
                review_due_at: k.saved.state.review_due_at(),
            })
            .collect();
        let reader = Reader {
            owner: &self.owner,
            seat: self.owner.agent(),
            project: &self.project,
        };
        // The person may have excluded some of its words since.
        let readable = |source: &SourceRef| {
            kept.iter()
                .any(|k| record(k.seq) == *source && self.readable(&k.saved.text))
        };
        let Some(asked) = question(reader, &entries, readable) else {
            return Ok(None);
        };
        let found = kept.iter().find(|k| record(k.seq) == asked.source);
        Ok(found.map(|k| Due {
            decision: k.saved.decision.clone(),
            text: asked.text.into(),
            options: asked.options.iter().map(|o| o.id().into()).collect(),
        }))
    }

    /// Only a question that was written out to the person starts the pause.
    pub async fn delivered(&self, decision: &str) -> Result<(), &'static str> {
        self.change(decision, Change::Delivered { at_ms: self.now() })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{Desk, line, owner};
    use psys_outlets::{seat::SessionSeat, seat_test::block};

    const DAY: i64 = 24 * 60 * 60 * 1_000;

    /// The least that a real one has to keep: due after a week, late after
    /// two, gone after three unless pinned.
    #[derive(Clone, Serialize, Deserialize)]
    struct Simple {
        opened: i64,
        asked: Option<i64>,
        settled: bool,
    }

    impl Lifecycle for Simple {
        fn open(now_ms: i64) -> Self {
            Self {
                opened: now_ms,
                asked: None,
                settled: false,
            }
        }
        fn settled(&self) -> bool {
            self.settled
        }
        fn opened_at(&self) -> i64 {
            self.opened
        }
        fn review_due_at(&self) -> i64 {
            self.opened + 7 * DAY
        }
        fn expired(&self, now_ms: i64, pinned: bool) -> bool {
            !pinned && now_ms >= self.opened + 21 * DAY
        }
        fn eligible(&self, now_ms: i64, _: bool) -> bool {
            now_ms >= self.review_due_at() && self.asked.is_none_or(|at| now_ms >= at + DAY)
        }
        fn overdue(&self, now_ms: i64, _: bool) -> bool {
            now_ms >= self.opened + 14 * DAY
        }
        fn apply(&mut self, change: Change, _: i64, _: bool) -> bool {
            match change {
                Change::Delivered { at_ms } => self.asked = Some(at_ms),
                Change::KeepDeferred => {}
                Change::Confirm | Change::Discard => self.settled = true,
            }
            true
        }
    }

    fn at(desk: &Desk, folder: &str) -> Questions<Simple> {
        Questions::new(desk.store(), desk.host(), owner(), folder, &[])
    }

    #[test]
    fn a_decision_kept_for_a_folder_moves_to_its_project_once() {
        block(async {
            let desk = Desk::new();
            // An earlier version named each folder by its digest.
            let old = at(&desk, &digest("/work/side"));
            old.open().await.unwrap();
            old.note(line("line/1"), "Which bank").await.unwrap();
            let elsewhere = at(&desk, &digest("/other"));
            elsewhere.note(line("line/2"), "Which boat").await.unwrap();

            let folders = ["/work/main".to_owned(), "/work/side".into()];
            let new =
                || Questions::<Simple>::new(desk.store(), desk.host(), owner(), "p1", &folders);
            // Looking alone changes nothing, and finds it already.
            desk.clock.pass(15 * DAY as u64);
            let found = new().overdue().await.unwrap();
            assert_eq!((found.here.len(), found.elsewhere), (1, 1));
            assert!(
                desk.rows(DECISION)
                    .iter()
                    .all(|row| !row.contains("\"p1\""))
            );

            new().open().await.unwrap();
            assert_eq!(new().list().await.unwrap()[0].text, "Which bank");
            // Another worktree of the project no longer needs the old names.
            let plain = at(&desk, "p1").list().await.unwrap();
            assert_eq!(plain.len(), 1);
            let rows = desk.rows(DECISION);
            assert_eq!(rows.len(), 2);
            new().open().await.unwrap();
            assert_eq!(desk.rows(DECISION), rows);
            assert!(rows.iter().any(|row| row.contains(&digest("/other"))));
            desk.seat.withdraw_source("line/1").await.unwrap();
            assert!(new().list().await.unwrap().is_empty());
        });
    }

    #[test]
    fn a_due_decision_is_asked_once_in_its_own_folder_until_the_person_settles_it() {
        block(async {
            let desk = Desk::new();
            let here = at(&desk, "/work");
            here.open().await.unwrap();
            let noted = here.note(line("line/1"), "Which bank").await.unwrap();
            let again = here.note(line("line/1"), "Which bank").await.unwrap();
            assert_eq!((noted.len(), again.len()), (1, 1));
            assert_eq!(here.due().await.unwrap(), None);

            desk.clock.pass(8 * DAY as u64);
            let due = here.due().await.unwrap().unwrap();
            assert_eq!(
                (&due.decision, &*due.text),
                (&noted[0].decision, "Which bank")
            );
            assert_eq!(due.options, ["confirm", "keep_deferred", "discard"]);
            assert_eq!(at(&desk, "/other").due().await.unwrap(), None);
            here.delivered(&due.decision).await.unwrap();
            assert_eq!(here.due().await.unwrap(), None);

            desk.clock.pass(7 * DAY as u64);
            let late = here.overdue().await.unwrap();
            assert_eq!(
                late.here,
                [(due.decision.clone(), 15, Some("Which bank".into()))]
            );
            assert_eq!(at(&desk, "/other").overdue().await.unwrap().elsewhere, 1);
            // Words excluded since are neither asked nor shown.
            desk.clock.excluded.lock().unwrap().push("bank".into());
            assert_eq!(here.due().await.unwrap(), None);
            assert_eq!(here.overdue().await.unwrap().here[0].2, None);
            desk.clock.excluded.lock().unwrap().clear();

            here.decide(&due.decision, Choice::Pin).await.unwrap();
            desk.clock.pass(30 * DAY as u64);
            assert_eq!(here.list().await.unwrap().len(), 1);
            let left = here.decide(&due.decision, Choice::Confirm).await.unwrap();
            assert!(left.is_empty() && desk.rows(DECISION).is_empty());
        });
    }

    #[test]
    fn a_settled_decision_stays_settled_beside_another_session() {
        block(async {
            let desk = Desk::new();
            let (here, other) = (at(&desk, "/work"), at(&desk, "/work"));
            here.open().await.unwrap();
            for (source, change) in [("line/1", Change::Confirm), ("line/2", Change::Discard)] {
                let noted = here.note(line(source), "Which bank to use").await.unwrap();
                let decision = &noted[0].decision;
                let settle = |kept: &Kept<Simple>| {
                    let mut saved = kept.saved.clone();
                    assert!(saved.state.apply(change, 0, false));
                    saved
                };

                // The other session writes between this one's read and its answer.
                let (latest, kept) = here.load().await.unwrap();
                other.delivered(decision).await.unwrap();
                let settled = settle(&kept[0]);
                assert!(!here.replace(latest, &kept[0], &settled).await.unwrap());

                // Settled first, the other session's late write is refused, also
                // while the replaced row still waits to be erased.
                let (latest, kept) = here.load().await.unwrap();
                let settled = settle(&kept[0]);
                assert!(here.replace(latest, &kept[0], &settled).await.unwrap());
                let mut late = kept[0].saved.clone();
                assert!(late.state.apply(Change::KeepDeferred, 0, false));
                assert!(!other.replace(latest, &kept[0], &late).await.unwrap());

                assert!(other.list().await.unwrap().is_empty());
                assert!(here.log.read().await.unwrap().rows.is_empty());
                assert_eq!(other.delivered(decision).await, Err(UNKNOWN));
            }
        });
    }

    #[test]
    fn forgetting_the_message_takes_the_decision_along() {
        use psys_outlets::seat::SessionSeat;
        block(async {
            let desk = Desk::new();
            let here = at(&desk, "/work");
            here.open().await.unwrap();
            here.note(line("line/1"), "Which bank").await.unwrap();
            desk.seat.withdraw_source("line/1").await.unwrap();
            assert!(here.list().await.unwrap().is_empty());
        });
    }
}
