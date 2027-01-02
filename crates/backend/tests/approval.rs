// SPDX-License-Identifier: AGPL-3.0-only
//! One question on several screens, one answer, and nothing it does not cover.
use psys_backend::{
    Error,
    approval::{Ending, Event, Missed, Question, Relay, SurfaceKeys, Vote},
    store::{Change, FileStore, Row, RowError, Store},
};
use psys_outlets::BoxFuture;
use psys_permission::{Decision, Gate, Rules};
use psys_types::{Act, At, Call, Kind, Owner, RunId, SessionKey};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const NOW: At = At(1_000);
const LATER: At = At(61_000);
const RUN: RunId = RunId(4);
const TERMINAL: &[u8] = &[1; 32];
const PHONE: &[u8] = &[2; 32];
const OTHERS: &[u8] = &[3; 32];

fn who() -> SessionKey {
    SessionKey {
        owner: Owner::new("harbour", "mara", "clerk").unwrap(),
        name: "main".into(),
    }
}

fn payment(revision: u64, account: &str) -> Call {
    Call {
        act: Act {
            id: 9,
            rev: revision,
            kind: Kind::Outward,
        },
        tool: "pay".into(),
        args: format!(r#"{{"to":"{account}","amount":200}}"#),
    }
}

fn question(call: &Call) -> Question {
    Question::new(&who(), RUN, call, "Pay the printer", false, LATER)
}

fn relay(dir: &Path) -> Relay {
    relay_over(Arc::new(FileStore::open(dir).unwrap()))
}

fn relay_over(store: Arc<dyn Store>) -> Relay {
    let mut keys = SurfaceKeys::default();
    keys.add("terminal", "mara", TERMINAL.into()).unwrap();
    keys.add("phone", "mara", PHONE.into()).unwrap();
    keys.add("office", "oskar", OTHERS.into()).unwrap();
    assert!(keys.add("weak", "mara", vec![1; 8]).is_err());
    Relay::new(store, Box::new(keys))
}

/// Payments ask. Everything else is ordinary work.
struct Payments;
impl Rules for Payments {
    fn may(&self, _: &SessionKey, call: &Call, said_yes: bool) -> Option<bool> {
        (call.tool != "pay" || said_yes).then_some(true)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_answer_wins_and_clears_every_screen() {
    let dir = tempfile::tempdir().unwrap();
    let relay = Arc::new(relay(dir.path()));
    let mut terminal = relay.subscribe("harbour", "mara").await.unwrap();
    let mut office = relay.subscribe("harbour", "oskar").await.unwrap();
    let card = relay.ask(&question(&payment(1, "A")), NOW).await.unwrap();
    // The phone connects later and still sees the open question.
    let mut phone = relay.subscribe("harbour", "mara").await.unwrap();
    assert_eq!(phone.cards, std::slice::from_ref(&card));
    let Ok(Some(Event::Asked(shown))) = terminal.next().await else {
        panic!("the terminal saw nothing");
    };
    assert_eq!(*shown, card);
    assert_eq!(
        card.question.args,
        payment(1, "A").args,
        "the whole act is there"
    );

    let yes = Vote::new(&card, true, "terminal", "mara").signed(TERMINAL);
    let no = Vote::new(&card, false, "phone", "mara").signed(PHONE);
    let decide = |vote: Vote| {
        let relay = relay.clone();
        tokio::spawn(async move { relay.decide(&vote, NOW).await })
    };
    let (first, second) = (decide(yes.clone()), decide(no.clone()));
    let results = [first.await.unwrap(), second.await.unwrap()];
    let winner = results.iter().flatten().collect::<Vec<_>>();
    assert_eq!(winner.len(), 1, "{results:?}");
    let ending = winner[0].ending.unwrap();
    assert!(results.contains(&Err(Error::AlreadyResolved(ending))));
    // The same vote again changes nothing either.
    for vote in [&yes, &no] {
        let again = relay.decide(vote, NOW).await;
        assert_eq!(again, Err(Error::AlreadyResolved(ending)));
    }
    let gone = Event::Resolved {
        card: card.id.clone(),
        revision: 1,
        ending,
    };
    assert_eq!(terminal.next().await, Ok(Some(gone.clone())));
    assert_eq!(phone.next().await, Ok(Some(gone)));
    assert_eq!(relay.wait(&card.id, 1).await, Ok(ending));
    assert!(
        relay
            .subscribe("harbour", "mara")
            .await
            .unwrap()
            .cards
            .is_empty()
    );
    // Another person's screen heard nothing of it.
    let quiet = tokio::time::timeout(Duration::from_millis(20), office.next()).await;
    assert!(quiet.is_err() && office.cards.is_empty());
}

#[tokio::test]
async fn only_the_person_with_the_right_key_can_answer() {
    let dir = tempfile::tempdir().unwrap();
    let relay = relay(dir.path());
    let card = relay.ask(&question(&payment(1, "A")), NOW).await.unwrap();
    let vote = |surface, person| Vote::new(&card, true, surface, person);
    let mut turned = Vote::new(&card, false, "phone", "mara").signed(PHONE);
    turned.allow = true;
    for wrong in [
        vote("phone", "mara"),
        vote("phone", "mara").signed(TERMINAL),
        vote("office", "oskar").signed(OTHERS),
        vote("office", "mara").signed(OTHERS),
        vote("unknown", "mara").signed(PHONE),
        turned,
    ] {
        let refused = relay.decide(&wrong, NOW).await;
        assert_eq!(refused, Err(Error::Unauthorized), "{wrong:?}");
    }
    assert_eq!(relay.answer(&card.id).await, Ok(None));
}

#[tokio::test]
async fn an_answer_covers_exactly_the_act_that_was_shown() {
    let dir = tempfile::tempdir().unwrap();
    let relay = relay(dir.path());
    let gate = Gate::new(Box::new(Payments));
    let old = relay.ask(&question(&payment(1, "A")), NOW).await.unwrap();
    let early = Vote::new(&old, true, "phone", "mara").signed(PHONE);
    let mut phone = relay.subscribe("harbour", "mara").await.unwrap();

    // Other content cannot hide under the same revision.
    let swapped = relay.ask(&question(&payment(1, "B")), NOW).await;
    assert_eq!(swapped, Err(Error::Changed));

    let new = relay.ask(&question(&payment(2, "B")), NOW).await.unwrap();
    let superseded = Event::Resolved {
        card: old.id.clone(),
        revision: 1,
        ending: Ending::Superseded,
    };
    assert_eq!(phone.next().await, Ok(Some(superseded)));
    assert_eq!(
        phone.next().await,
        Ok(Some(Event::Asked(Box::new(new.clone()))))
    );
    assert_eq!(relay.wait(&old.id, 1).await, Ok(Ending::Superseded));
    // The answer to the first account arrives late.
    assert_eq!(
        relay.decide(&early, NOW).await,
        Err(Error::Stale { current: 2 })
    );
    let back = relay.ask(&question(&payment(1, "A")), NOW).await;
    assert_eq!(back, Err(Error::Stale { current: 2 }));
    let mut forged = Vote::new(&old, true, "phone", "mara");
    forged.revision = 2;
    let forged = relay.decide(&forged.signed(PHONE), NOW).await;
    assert_eq!(forged, Err(Error::Changed));

    let vote = Vote::new(&new, true, "phone", "mara").signed(PHONE);
    relay.decide(&vote, NOW).await.unwrap();
    let answer = relay.answer(&new.id).await.unwrap().unwrap();
    let decide = |run, call| gate.decide(&who(), run, call, Some(&answer));
    assert!(matches!(decide(RUN, payment(2, "B")), Decision::Allowed(_)));
    for (run, call) in [
        (RUN, payment(2, "C")),
        (RUN, payment(3, "B")),
        (RunId(5), payment(2, "B")),
    ] {
        assert!(matches!(decide(run, call), Decision::Ask));
    }

    // The core takes it back before it acts.
    relay.withdraw(&new.id, NOW).await.unwrap();
    assert_eq!(relay.answer(&new.id).await, Ok(None));
}

#[tokio::test]
async fn silence_and_late_answers_allow_nothing_and_hold_up_nobody() {
    let dir = tempfile::tempdir().unwrap();
    let relay = Arc::new(relay(dir.path()));
    let card = relay.ask(&question(&payment(1, "A")), NOW).await.unwrap();
    let mut other = payment(1, "B");
    other.act.id = 10;
    let mut other = question(&other);
    other.expires_ms = LATER.0 + 1_000;
    let other = relay.ask(&other, NOW).await.unwrap();

    let waiting = {
        let (relay, id) = (relay.clone(), card.id.clone());
        tokio::spawn(async move { relay.wait(&id, 1).await })
    };
    // The second act is answered while the first still waits.
    let vote = Vote::new(&other, true, "phone", "mara").signed(PHONE);
    relay.decide(&vote, NOW).await.unwrap();
    assert!(!waiting.is_finished());

    let mut terminal = relay.subscribe("harbour", "mara").await.unwrap();
    let vote = Vote::new(&card, true, "phone", "mara").signed(PHONE);
    assert_eq!(relay.decide(&vote, LATER).await, Err(Error::Expired));
    assert_eq!(relay.decide(&vote, LATER).await, Err(Error::Expired));
    assert!(matches!(
        terminal.next().await,
        Ok(Some(Event::Resolved {
            ending: Ending::Expired,
            ..
        }))
    ));
    assert_eq!(waiting.await.unwrap(), Ok(Ending::Expired));
    assert_eq!(relay.answer(&card.id).await, Ok(None));

    // The core may ask about the same act again.
    let mut again = question(&payment(1, "A"));
    assert!(relay.ask(&again, LATER).await.is_err(), "already over");
    again.expires_ms = LATER.0 + 5;
    let card = relay.ask(&again, LATER).await.unwrap();
    assert_eq!(card.ending, None);
    // The late answer was to the first asking and does not count for this one.
    assert_eq!(relay.decide(&vote, LATER).await, Err(Error::Expired));
    assert_eq!(relay.card(&card.id).await, Ok(Some(card.clone())));
    assert_eq!(relay.expire(LATER).await, Ok(Some(At(LATER.0 + 5))));
    assert_eq!(relay.expire(At(LATER.0 + 5)).await, Ok(None));
    assert_eq!(relay.wait(&card.id, 1).await, Ok(Ending::Expired));
}

#[tokio::test]
async fn a_workers_question_crosses_the_wire_and_a_hub_restart() {
    let dir = tempfile::tempdir().unwrap();
    let call = payment(1, "A\n\"quoted\" \u{202e}");
    let frame = serde_json::to_string(&question(&call)).unwrap();
    let card = {
        let relay = relay(dir.path());
        let received: Question = serde_json::from_str(&frame).unwrap();
        relay.ask(&received, NOW).await.unwrap()
    };
    let relay = relay(dir.path());
    // The worker lost the connection and asks again. No second card appears.
    let received: Question = serde_json::from_str(&frame).unwrap();
    assert_eq!(relay.ask(&received, NOW).await.unwrap(), card);
    assert_eq!(
        relay
            .subscribe("harbour", "mara")
            .await
            .unwrap()
            .cards
            .len(),
        1
    );
    let vote = Vote::new(&card, true, "terminal", "mara").signed(TERMINAL);
    relay.decide(&vote, NOW).await.unwrap();
    assert_eq!(
        relay.ask(&received, NOW).await.unwrap().ending,
        Some(Ending::Allowed)
    );
    // The worker's core checks the answer against the act it kept.
    let answer = relay.answer(&card.id).await.unwrap();
    let gate = Gate::new(Box::new(Payments));
    let decision = gate.decide(&who(), RUN, call, answer.as_ref());
    assert!(matches!(decision, Decision::Allowed(_)));
}

#[tokio::test]
async fn a_surface_that_falls_behind_is_told_so() {
    let dir = tempfile::tempdir().unwrap();
    let relay = relay(dir.path());
    let mut slow = relay.subscribe("harbour", "mara").await.unwrap();
    for id in 0..300 {
        let mut call = payment(1, "A");
        call.act.id = id;
        relay.ask(&question(&call), NOW).await.unwrap();
    }
    assert_eq!(slow.next().await, Err(Missed));
    assert_eq!(
        relay
            .subscribe("harbour", "mara")
            .await
            .unwrap()
            .cards
            .len(),
        300
    );
    relay.expire(LATER).await.unwrap();
    relay.forget(At(u64::MAX)).await.unwrap();
    let mut call = payment(1, "A");
    call.act.id = 5;
    assert_eq!(relay.card(&question(&call).card_id()).await, Ok(None));
}

/// A store whose first reply takes longer than the later ones.
struct Distant(FileStore, AtomicBool);
impl Store for Distant {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Row>, RowError>> {
        self.0.get(key)
    }
    fn scan<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<(String, Row)>, RowError>> {
        self.0.scan(prefix)
    }
    fn commit(&self, changes: Vec<Change>) -> BoxFuture<'_, Result<(), RowError>> {
        Box::pin(async move {
            self.0.commit(changes).await?;
            if !self.1.swap(true, Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Ok(())
        })
    }
    fn durable(&self) -> bool {
        self.0.durable()
    }
}

#[tokio::test]
async fn a_surface_hears_of_changes_in_the_order_they_were_saved() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::open(dir.path()).unwrap();
    let relay = relay_over(Arc::new(Distant(store, AtomicBool::new(false))));
    let mut phone = relay.subscribe("harbour", "mara").await.unwrap();
    let (older, newer) = (question(&payment(1, "A")), question(&payment(2, "B")));
    let (first, second) = tokio::join!(relay.ask(&older, NOW), relay.ask(&newer, NOW));
    first.unwrap();
    let newest = second.unwrap();

    let mut shown = None;
    for _ in 0..3 {
        match phone.next().await.unwrap().unwrap() {
            Event::Asked(card) => shown = Some(*card),
            Event::Resolved { revision, .. } => {
                assert_eq!(
                    shown.take().map(|card| card.question.revision),
                    Some(revision)
                );
            }
        }
    }
    assert_eq!(shown, Some(newest));
}

#[tokio::test]
async fn a_wait_for_a_new_revision_never_ends_with_the_old_answer() {
    let dir = tempfile::tempdir().unwrap();
    let relay = relay(dir.path());
    let old = relay.ask(&question(&payment(1, "A")), NOW).await.unwrap();
    let vote = Vote::new(&old, true, "phone", "mara").signed(PHONE);
    relay.decide(&vote, NOW).await.unwrap();
    assert_eq!(relay.wait(&old.id, 1).await, Ok(Ending::Allowed));

    // The core waits before its second question has arrived.
    let mut waiting = Box::pin(relay.wait(&old.id, 2));
    let early = tokio::time::timeout(Duration::from_millis(50), &mut waiting).await;
    assert!(early.is_err(), "{early:?}");
    let new = relay.ask(&question(&payment(2, "B")), NOW).await.unwrap();
    let early = tokio::time::timeout(Duration::from_millis(50), &mut waiting).await;
    assert!(early.is_err(), "{early:?}");
    let vote = Vote::new(&new, false, "phone", "mara").signed(PHONE);
    relay.decide(&vote, NOW).await.unwrap();
    assert_eq!(waiting.await, Ok(Ending::Denied));
}
