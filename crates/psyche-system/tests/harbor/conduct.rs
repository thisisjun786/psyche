// SPDX-License-Identifier: AGPL-3.0-only
//! Lachesis in the harbor's core. The core lends its clock, journal, judge and
//! seat. Habits, contact limits, quiet hours and open questions stay the engine's.
use super::{Core, owner, says};
use psyche_system::{
    icarus::drive::seat::FileSeat,
    kit::evidence,
    outlets::{
        BoxFuture,
        judgment::{
            Judgment, JudgmentBatchRequest, JudgmentError, JudgmentOutcome, JudgmentOutlet,
            JudgmentScope, Primitive,
        },
        outlets::{Cx, Heard, HeardIn, Plug, PlugError, Plugs},
    },
    pieria::{
        contacts::{Held, Notice, Policy, Room, Shown},
        habits::{Decision, Reach},
        host::{Conversation, Host, Judges, Moment, Store},
        lachesis::{self, Lachesis, Settings},
        parts::Parts,
        persona::Temper,
        questions::{Change, Choice, Lifecycle, Questions},
    },
    record::Sessions,
    types::{At, Cancel, Entry, Item, Note, SessionKey, SourceRef},
};
use psys_mock_gateway::MockGateway;
use serde::{Deserialize, Serialize};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering::SeqCst},
    },
    task::Poll,
};

const HOUR: u64 = 3_600_000;
const DAY: u64 = 24 * HOUR;
/// 2026-12-29, 12:00 UTC.
const NOON: u64 = 1_798_545_600_000;
const RULE: &str = "use commas in totals";

/// The harbor's clock. It moves when the engine sleeps or a test moves it.
struct Tower(AtomicU64);

impl Host for Tower {
    fn now(&self) -> At {
        At(self.0.load(SeqCst))
    }
    fn utc_offset_min(&self, _: At) -> Option<i32> {
        Some(0)
    }
    fn sleep(&self, ms: u64) -> BoxFuture<'_, ()> {
        let mut waited = false;
        Box::pin(std::future::poll_fn(move |cx| {
            if std::mem::replace(&mut waited, true) {
                self.0.fetch_add(ms, SeqCst);
                return Poll::Ready(());
            }
            cx.waker().wake_by_ref();
            Poll::Pending
        }))
    }
}

/// One conversation in the harbor's own journal.
struct Talk {
    sessions: Sessions,
    key: SessionKey,
}

impl Talk {
    /// The person's messages that still stand.
    fn said(&self) -> Result<Vec<(Item, SourceRef, String)>, String> {
        let entries = self.sessions.entries(&self.key);
        let entries = entries.map_err(|error| format!("{error:?}"))?;
        let standing = entries.items.iter();
        let standing = standing.filter(|item| !entries.withdrawn.contains(&item.seq));
        let words = standing.filter_map(|item| match &item.event {
            Entry::Words(words) => {
                let source = evidence::source(&self.key, item, &entries.origins);
                Some((item.clone(), source, words.text.clone()))
            }
            _ => None,
        });
        Ok(words.collect())
    }
}

impl Conversation for Talk {
    fn parent(&self) -> Option<String> {
        None
    }
    fn latest(&self) -> Result<Option<SourceRef>, String> {
        Ok(self.said()?.pop().map(|(_, source, _)| source))
    }
    fn notes(&self) -> Result<Vec<(String, Note)>, String> {
        let shown = self.sessions.shown(&self.key);
        shown
            .map(|shown| shown.notes)
            .map_err(|error| format!("{error:?}"))
    }
    fn moment(&self) -> Result<Moment, &'static str> {
        let said = self.said().map_err(|_| "unreadable")?;
        Ok(Moment {
            through: said.last().map_or(0, |(item, ..)| item.seq),
            answering: false,
            lines: said.iter().map(|(_, _, text)| text.clone()).collect(),
            sources: said.iter().map(|(_, source, _)| source.clone()).collect(),
            spoke: said.last().map(|(item, ..)| item.at),
        })
    }
}

/// Agrees to everything, so only the engine's own limits hold a contact back.
#[derive(Clone, Default)]
struct Agreeable(Arc<AtomicU64>);

impl JudgmentOutlet for Agreeable {
    fn judge<'a>(
        &'a self,
        request: JudgmentBatchRequest,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<JudgmentOutcome>, JudgmentError>> {
        self.0.fetch_add(1, SeqCst);
        let answers = request.questions.iter().map(|question| {
            Ok(match &question.primitive {
                Primitive::Choice { .. } => Judgment::Choice {
                    probabilities: vec![1.0, 0.0],
                },
                _ => Judgment::Noul { yes: 1.0 },
            })
        });
        let answers = answers.collect();
        Box::pin(async { Ok(answers) })
    }
}

impl Judges for Agreeable {
    fn snapshot(
        &self,
        visibility_scope: String,
        _: Vec<SourceRef>,
    ) -> (JudgmentScope, Box<dyn JudgmentOutlet>) {
        let scope = JudgmentScope {
            owner: owner("mara"),
            visibility_scope,
            reference_timestamp: At(0),
            source_revision: 1,
            model_path: "fixture".into(),
            deadline: At(u64::MAX),
        };
        (scope, Box::new(self.clone()))
    }
    fn min_confidence(&self) -> f32 {
        0.7
    }
}

/// When this harbor asks again: after a week, and not twice on one day.
#[derive(Clone, Serialize, Deserialize)]
struct Tide {
    opened: i64,
    asked: Option<i64>,
    settled: bool,
}

impl Lifecycle for Tide {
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
        self.opened + 7 * DAY as i64
    }
    fn expired(&self, _: i64, _: bool) -> bool {
        false
    }
    fn eligible(&self, now_ms: i64, _: bool) -> bool {
        let rested = self.asked.is_none_or(|at| now_ms >= at + DAY as i64);
        now_ms >= self.review_due_at() && rested
    }
    fn overdue(&self, _: i64, _: bool) -> bool {
        false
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

/// Hands each message to the engine and then collects what it has to say. Plugs
/// run side by side, so separate ones could miss a habit stated just now.
struct Ears {
    engine: Lachesis,
    talk: Arc<Talk>,
    plugs: Plugs,
}

impl Plug<Heard> for Ears {
    fn name(&self) -> &str {
        "harbor.ears"
    }
    fn at<'a>(
        &'a self,
        input: &'a HeardIn,
        cx: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            let source = self.talk.latest().map_err(PlugError)?;
            let source = source.ok_or(PlugError("nothing was said".into()))?;
            let heard = self.engine.heard(&source, &input.words).await;
            heard.map_err(|cause| PlugError(cause.into()))?;
            let mut notes = vec![];
            for plug in &self.plugs.heard {
                notes.extend(plug.at(input, cx).await?);
            }
            Ok(notes)
        })
    }
}

/// The harbor opened for one conversation, from what is on disk.
struct Shift {
    core: Core,
    tower: Arc<Tower>,
    talk: Arc<Talk>,
    engine: Lachesis,
    questions: Questions<Tide>,
}

impl Shift {
    async fn start(root: &Path, provider: &str, name: &str, now: u64, judge: &Agreeable) -> Self {
        let seat = Arc::new(FileSeat::open(root.join("seat")).unwrap());
        let tower = Arc::new(Tower(AtomicU64::new(now)));
        let key = SessionKey {
            owner: owner("mara"),
            name: name.into(),
        };
        let talk = Arc::new(Talk {
            sessions: Sessions::at(root.join("sessions")),
            key: key.clone(),
        });
        let store = Store::new(seat.clone());
        let policy = format!(
            r#"{{"cap":2,"window_ms":{DAY},"first_gap_ms":{HOUR},"quiet":["22:00","08:00"],"check_ins":true}}"#
        );
        let lent = lachesis::Core {
            store: store.clone(),
            host: tower.clone(),
            talk: talk.clone(),
            judges: Arc::new(judge.clone()),
            key,
            origin: None,
        };
        let chosen = Settings {
            parts: Parts {
                rules_and_intervention: true,
                self_preference_and_growth: false,
                mood_and_closeness: false,
            },
            reach: Reach {
                agent: owner("mara"),
                project: Some("quay".into()),
            },
            repetitions: Some(2),
            contacts: Some(Policy::parse(&policy).unwrap()),
            temper: Temper::Checks,
        };
        let engine = Lachesis::new(lent, chosen);
        engine.open().await.unwrap();
        let questions = Questions::new(store, tower.clone(), owner("mara"), "quay", &[]);
        questions.open().await.unwrap();
        let mut plugs = Plugs::default();
        engine.register(&mut plugs, true);
        let ears = Ears {
            engine: engine.clone(),
            talk: talk.clone(),
            plugs,
        };
        let plugs = Plugs {
            heard: vec![Box::new(ears)],
            ..Plugs::default()
        };
        Self {
            core: Core::on(root, provider, seat, plugs).await,
            tower,
            talk,
            engine,
            questions,
        }
    }

    fn room(&self) -> &Room {
        self.engine.room.as_ref().unwrap()
    }

    /// Let the room run for `ms`, and return the hour of the day and the words
    /// of each check-in that it made.
    async fn watch(&self, ms: u64) -> Vec<(u64, String)> {
        let (seen, stop) = (Mutex::new(vec![]), Cancel::default());
        let until = self.tower.now().0 + ms;
        {
            let mut run = std::pin::pin!(self.room().run(&stop, |notice| {
                // One that waited too long is dropped and not sent.
                if let Notice::CheckIn { text, .. } = notice {
                    let hour = self.tower.now().0 % DAY / HOUR;
                    seen.lock().unwrap().push((hour, text));
                }
                Box::pin(async { Shown::Yes })
            }));
            std::future::poll_fn(|cx| {
                if self.tower.now().0 > until {
                    stop.cancel();
                }
                run.as_mut().poll(cx)
            })
            .await;
        }
        seen.into_inner().unwrap()
    }
}

fn sent(at: u64, words: &str) -> (u64, String) {
    (at, words.into())
}

#[tokio::test(flavor = "multi_thread")]
async fn another_core_gets_habits_contact_limits_quiet_hours_and_open_questions() {
    let dir = tempfile::tempdir().unwrap();
    let provider = MockGateway::start(vec![says("Aye."), says("Forty."), says("Fifty.")]);
    let (url, judge) = (provider.base_url(), Agreeable::default());
    let start = |name, now| Shift::start(dir.path(), &url, name, now, &judge);
    let asked = |at: usize| provider.requests()[at].body["messages"].to_string();

    // A habit that the person states holds from that answer on.
    let first = start("first", NOON).await;
    first
        .core
        .talk("first", &format!("From now on, {RULE}"))
        .await;
    assert_eq!(asked(0).matches(RULE).count(), 2, "{}", asked(0));
    let (_, source, _) = first.talk.said().unwrap().pop().unwrap();
    first
        .questions
        .note(source.clone(), "Which pier to paint")
        .await
        .unwrap();
    assert_eq!(first.questions.due().await, Ok(None));

    // Two contacts a day, an hour apart, whatever the judge thinks.
    for words in ["one", "two", "three", "four"] {
        first.room().check_in(words, None).await.unwrap().unwrap();
    }
    assert_eq!(
        first.watch(6 * HOUR).await,
        [sent(12, "one"), sent(13, "two")]
    );
    drop(first);

    // After a restart another conversation hears the habit once, and the limit
    // still holds.
    let second = start("second", NOON + 7 * HOUR).await;
    assert_eq!(second.core.talk("second", "Sum the crates").await, "Forty.");
    assert_eq!(asked(1).matches(RULE).count(), 1, "{}", asked(1));
    assert_eq!(second.room().view().await.unwrap().waiting, 2);
    assert_eq!(second.watch(2 * HOUR).await, []);

    // A day later it has room again, and then the night holds a contact back.
    second
        .tower
        .0
        .store(NOON + DAY + 10 * HOUR + HOUR / 2, SeqCst);
    let calls = judge.0.load(SeqCst);
    assert!(!second.room().welcomes().await.unwrap());
    let draft = (second.room()).offer("Offer", || Ok(source.clone()), |_| Ok(Some(())));
    assert_eq!(draft.await, Ok(Err(Held("quiet_hours".into()))));
    second.room().check_in("five", None).await.unwrap().unwrap();
    assert_eq!(second.watch(HOUR).await, []);
    assert_eq!(judge.0.load(SeqCst), calls, "the night costs no judgment");
    assert_eq!(second.watch(10 * HOUR).await, [sent(8, "five")]);
    drop(second);

    // A week later the question comes back once a day, until it is settled.
    let third = start("third", NOON + 8 * DAY).await;
    let due = third.questions.due().await.unwrap().unwrap();
    assert_eq!(due.text, "Which pier to paint");
    third.questions.delivered(&due.decision).await.unwrap();
    assert_eq!(third.questions.due().await, Ok(None));
    third.tower.0.fetch_add(DAY, SeqCst);
    assert_eq!(third.questions.due().await, Ok(Some(due.clone())));
    let left = third.questions.decide(&due.decision, Choice::Confirm).await;
    assert_eq!(left, Ok(vec![]));

    // The person takes the habit back, and no later request carries it.
    let habits = third.engine.habits.as_ref().unwrap();
    let rule = habits.list().await.unwrap().rules[0].rule.clone();
    habits
        .decide(&rule, Decision::Withdraw, None)
        .await
        .unwrap();
    assert_eq!(third.core.talk("third", "Sum the crates").await, "Fifty.");
    assert!(!asked(2).contains(RULE), "{}", asked(2));
    assert_eq!(provider.requests().len(), 3);
}
