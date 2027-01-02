// SPDX-License-Identifier: AGPL-3.0-only
//! The life of a correction without any product around the engine.
mod support;
use psys_behavior::{
    adaptation::{Kind, Origin, Verdict},
    habits::{Corrections, Decision, Habits, Hint, Learner, Lesson, State},
    host::{Judges, Said, Switched},
};
use psys_outlets::{
    At, BoxFuture, Cancel,
    commit::*,
    judgment::*,
    outlets::{Cx, HeardIn, Plug},
    seat::SessionSeat,
    seat_test::block,
};
use psys_types::Note;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use support::*;

struct Person {
    talk: Arc<Talk>,
    habits: Arc<Habits>,
    session: String,
}

impl Person {
    async fn at(desk: &Desk, name: &str, judge: &Script) -> Self {
        Self::with(desk, name, judge, |habits| habits).await
    }

    async fn with(
        desk: &Desk,
        name: &str,
        judge: &Script,
        plus: impl FnOnce(Habits) -> Habits,
    ) -> Self {
        let talk = Arc::new(Talk::default());
        let judges: Arc<dyn Judges> = Arc::new(judge.clone());
        let habits = Habits::new(
            desk.store(),
            desk.host(),
            talk.clone(),
            judges,
            session(name),
            2,
        );
        let habits = Arc::new(plus(habits));
        habits.open().await.unwrap();
        Self {
            talk,
            habits,
            session: name.into(),
        }
    }

    /// What the host does with every message, before the model reads it.
    async fn say(&self, words: &str) -> Vec<Note> {
        let count = self.talk.moment.lock().unwrap().through;
        let source = self.talk.say(&format!("{}/{count}", self.session), words);
        self.habits.hear(source, words).await.unwrap();
        self.notes(words).await
    }

    async fn notes(&self, words: &str) -> Vec<Note> {
        let input = HeardIn {
            owner: owner(),
            session: self.session.clone(),
            words: words.into(),
        };
        let cx = Cx {
            now: At(NOON),
            utc_offset_min: None,
            deadline: At(u64::MAX),
            cancel: Cancel::default(),
        };
        Corrections(self.habits.clone())
            .at(&input, &cx)
            .await
            .unwrap()
    }

    async fn correct(&self, change: &str) -> psys_behavior::habits::Listing {
        let count = self.talk.moment.lock().unwrap().through;
        let source = self.talk.say(&format!("{}/{count}", self.session), change);
        let said = (source, change);
        let listed = self
            .habits
            .correct(said, change, Kind::Method, Origin::Direct);
        listed.await.unwrap()
    }
}

#[test]
fn only_the_person_approves_a_repeated_rule_and_only_they_end_it() {
    block(async {
        let desk = Desk::new();
        let away = Script::away();
        let first = Person::at(&desk, "one", &away).await;
        let listed = first.correct("Put the total first").await;
        let rule = listed.rules[0].rule.clone();
        assert_eq!(listed.rules[0].state, State::CaseOnly);
        let early = first.habits.decide(&rule, Decision::Approve, None).await;
        assert!(early.unwrap_err().contains("not been repeated"));
        // It holds here, but nobody has approved it.
        assert!(!first.say("Sum this").await.is_empty());
        assert!(first.habits.approved().await.unwrap().is_empty());

        // A separate case makes it a proposal, which applies nowhere new yet.
        let second = Person::at(&desk, "two", &away).await;
        assert!(second.say("Sum this").await.is_empty());
        let listed = second.correct("Put the total first").await;
        assert_eq!(
            (
                listed.rules.len(),
                listed.rules[0].cases,
                listed.rules[0].state
            ),
            (1, 2, State::Proposed)
        );
        let third = Person::at(&desk, "three", &away).await;
        assert!(third.say("Sum this").await.is_empty());
        assert!(third.habits.approved().await.unwrap().is_empty());

        third
            .habits
            .decide(&rule, Decision::Approve, None)
            .await
            .unwrap();
        assert!(texts(&third.say("Sum this").await)[0].ends_with("): Put the total first"));
        let approved = third.habits.approved().await.unwrap();
        assert_eq!(texts(&approved), ["Put the total first"]);
        assert!(!approved[0].from.is_empty());

        // A conflict suspends it everywhere until the person resolves it.
        let listed = third
            .habits
            .decide(&rule, Decision::Suspend, None)
            .await
            .unwrap();
        assert_eq!(listed.rules[0].state, State::Conflict);
        assert!(third.say("Sum this").await.is_empty());
        assert!(third.habits.approved().await.unwrap().is_empty());
        third
            .habits
            .decide(&rule, Decision::Resume, None)
            .await
            .unwrap();
        third
            .habits
            .decide(&rule, Decision::Approve, None)
            .await
            .unwrap();
        assert_eq!(third.say("Sum this").await.len(), 1);

        let listed = third
            .habits
            .decide(&rule, Decision::Withdraw, None)
            .await
            .unwrap();
        assert!(listed.rules.is_empty() && desk.rows("pieria_correction").is_empty());
        for person in [first, second, third] {
            assert!(person.say("Sum this").await.is_empty());
        }
    });
}

#[test]
fn a_judge_advises_on_a_proposal_and_approves_nothing() {
    block(async {
        let desk = Desk::new();
        // It holds generally and conflicts with nothing.
        let judge = Script::new(|q| {
            let yes = if q.prompt.contains("conflict") {
                0.0
            } else {
                1.0
            };
            Ok(Judgment::Noul { yes })
        });
        Person::at(&desk, "one", &judge)
            .await
            .correct("Put the total first")
            .await;
        let second = Person::at(&desk, "two", &judge).await;
        second.correct("Put the total first").await;
        assert_eq!(judge.calls(), 0, "nothing is asked before the turn ends");
        second.habits.after_turn(&Cancel::default()).await.unwrap();
        let listed = second.habits.list().await.unwrap();
        assert_eq!(listed.rules[0].advice, Some(Verdict::Supported));
        assert_eq!(listed.rules[0].state, State::Proposed);
        let calls = judge.calls();
        second.habits.after_turn(&Cancel::default()).await.unwrap();
        assert_eq!(
            judge.calls(),
            calls,
            "the same question is not paid for twice"
        );
    });
}

#[test]
fn the_same_correction_in_other_words_counts_as_one_rule() {
    block(async {
        let desk = Desk::new();
        let away = Script::away();
        for (name, first, second) in [
            ("en", "Don't use emoji.", "Please do not use emoji"),
            ("ko", "이모지 쓰지 마", "이모지는 쓰지 말아 주세요"),
        ] {
            let one = Person::at(&desk, &format!("{name}-1"), &away).await;
            one.correct(first).await;
            let two = Person::at(&desk, &format!("{name}-2"), &away).await;
            let listed = two.correct(second).await;
            let rule = listed.rules.iter().find(|r| r.change == second).unwrap();
            assert_eq!((rule.cases, rule.state), (2, State::Proposed));
        }
        // The opposite is never merged.
        let three = Person::at(&desk, "en-3", &away).await;
        let listed = three.correct("Use emoji").await;
        assert_eq!(listed.rules.len(), 3);
    });
}

#[test]
fn a_judge_joins_a_paraphrase_only_if_it_agrees_and_nobody_has_decided() {
    block(async {
        for (agrees, rules) in [(1.0, 1), (0.0, 2)] {
            let desk = Desk::new();
            let judge = Script::always(agrees);
            let one = Person::at(&desk, "one", &judge).await;
            one.correct("Use commas in totals").await;
            let two = Person::at(&desk, "two", &judge).await;
            two.correct("Put commas in every total.").await;
            two.habits.after_turn(&Cancel::default()).await.unwrap();
            let listed = two.habits.list().await.unwrap();
            assert_eq!(listed.rules.len(), rules, "{listed:?}");
            if rules == 1 {
                // The latest wording speaks for both.
                assert_eq!(listed.rules[0].cases, 2);
                assert_eq!(listed.rules[0].change, "Put commas in every total.");
                assert_eq!(two.say("Sum this").await.len(), 1);
            }
        }
        // Without a judge both stay, and a judge who is back is asked again.
        let desk = Desk::new();
        let back = Arc::new(AtomicBool::new(false));
        let judge = Script::new({
            let back = back.clone();
            move |_| match back.load(Ordering::SeqCst) {
                true => Ok(Judgment::Noul { yes: 1.0 }),
                false => Err(FallbackReason::Unconfigured),
            }
        });
        let two = Person::at(&desk, "two", &judge).await;
        two.correct("Use commas in totals").await;
        two.correct("Put commas in every total.").await;
        two.habits.after_turn(&Cancel::default()).await.unwrap();
        assert_eq!(two.habits.list().await.unwrap().rules.len(), 2);
        back.store(true, Ordering::SeqCst);
        two.habits.after_turn(&Cancel::default()).await.unwrap();
        assert_eq!(two.habits.list().await.unwrap().rules.len(), 1);
    });
}

#[test]
fn from_now_on_outlives_the_conversation_until_it_is_withdrawn() {
    block(async {
        for words in [
            "From now on, use commas in totals",
            "앞으로는 숫자에 쉼표를 넣어줘",
        ] {
            let desk = Desk::new();
            let away = Script::away();
            let first = Person::at(&desk, "one", &away).await;
            assert_eq!(first.say(words).await.len(), 1);
            drop(first);
            let next = Person::at(&desk, "two", &away).await;
            let notes = next.say("Sum this").await;
            assert!(texts(&notes)[0].ends_with(words), "{notes:?}");
            let listed = next.habits.list().await.unwrap();
            assert_eq!(
                (listed.rules[0].state, listed.rules[0].applies),
                (State::Lasting, true)
            );

            // Another task or another reader is not what they spoke about.
            next.habits.set_case("invoices", "two", None).await.unwrap();
            assert!(next.say("Sum this").await.is_empty());
            next.habits
                .set_case("conversation", "two", Some("Bo"))
                .await
                .unwrap();
            assert!(next.say("Sum this").await.is_empty());

            let rule = listed.rules[0].rule.clone();
            next.habits
                .decide(&rule, Decision::Withdraw, None)
                .await
                .unwrap();
            let last = Person::at(&desk, "three", &away).await;
            assert!(last.say("Sum this").await.is_empty());
        }
    });
}

#[test]
fn a_note_falls_with_the_message_that_made_its_rule_last() {
    block(async {
        let desk = Desk::new();
        let one = Person::at(&desk, "one", &Script::away()).await;
        let words = "Use commas in totals";
        let first = one.talk.say("one/0", words);
        let said = (first, words);
        let saved = one
            .habits
            .correct(said, words, Kind::Ambiguous, Origin::Direct);
        assert_eq!(saved.await.unwrap().rules[0].state, State::CaseOnly);
        one.say("From now on, use commas in totals").await;
        assert_eq!(one.habits.list().await.unwrap().rules.len(), 1);

        let two = Person::at(&desk, "two", &Script::away()).await;
        let notes = two.say("Sum this").await;
        assert!(notes[0].from.contains(&line("one/1")), "{notes:?}");
        desk.seat.withdraw_source("one/1").await.unwrap();
        assert!(two.say("Sum that").await.is_empty());
        // The ordinary one still holds in its own case.
        assert_eq!(one.say("Sum this").await.len(), 1);
    });
}

#[test]
fn another_engine_learns_which_requests_are_kept_here() {
    block(async {
        let desk = Desk::new();
        let one = Person::at(&desk, "one", &Script::away()).await;
        one.say("From now on, use commas in totals").await;
        one.say("Sum this").await;
        one.correct("Put the total first").await;
        let two = Person::at(&desk, "two", &Script::away()).await;
        let kept = |id: &str| two.habits.keeps(&line(id));
        assert!(kept("one/0"));
        // Neither a message without a correction nor one for its own case only.
        assert!(!kept("one/1") && !kept("one/2"));

        // What the person withdrew stays withdrawn, also after reopening.
        let rule = two.habits.list().await.unwrap().rules[0].rule.clone();
        let gone = two.habits.decide(&rule, Decision::Withdraw, None);
        gone.await.unwrap();
        assert!(two.say("Sum this").await.is_empty() && kept("one/0"));
        let three = Person::at(&desk, "three", &Script::away()).await;
        assert!(three.habits.keeps(&line("one/0")));
        desk.seat.withdraw_source("one/0").await.unwrap();
        three.habits.list().await.unwrap();
        assert!(!three.habits.keeps(&line("one/0")));
    });
}

#[test]
fn classifying_what_was_heard_keeps_that_it_lasts() {
    block(async {
        let desk = Desk::new();
        let away = Script::away();
        let first = Person::at(&desk, "one", &away).await;
        let words = "From now on, use commas in totals";
        first.say(words).await;
        let said = (line("one/0"), words);
        let change = "Use commas in totals";
        let listed = first
            .habits
            .correct(said, change, Kind::Method, Origin::Direct);
        assert_eq!(listed.await.unwrap().rules.len(), 1);
        let next = Person::at(&desk, "two", &away).await;
        assert_eq!(next.say("Sum this").await.len(), 1);
    });
}

#[test]
fn what_an_older_version_heard_lasts_as_well() {
    block(async {
        let desk = Desk::new();
        let step = Step {
            engine: psys_behavior::ENGINE.into(),
            owner: owner(),
            key: StepKey("after/0".into()),
            basis: vec![],
            seen: Some(0),
        };
        let Claimed::Yours(claim) = desk.seat.claim(step, At(NOON), 1, 1).await.unwrap() else {
            panic!("claimed")
        };
        let place = r#""task":"conversation","case":"old","recipient":"sam""#;
        let rows = vec![
            old_row(
                "pieria_correction",
                &format!(
                    r#"{{"rule":"r1",{place},"kind":"ambiguous","origin":"direct","change":"From now on, use commas","heard":true}}"#
                ),
                Some("old/1"),
            ),
            old_row(
                "pieria_rule",
                r#"{"rule":"r1","recipient":"sam","standing":"noted"}"#,
                None,
            ),
        ];
        desk.seat.commit(claim, rows).await.unwrap();
        let next = Person::at(&desk, "new", &Script::away()).await;
        assert_eq!(next.say("Sum this").await.len(), 1);
    });
}

#[test]
fn a_request_for_one_time_only_is_never_kept() {
    block(async {
        let desk = Desk::new();
        let here = Person::at(&desk, "one", &Script::away()).await;
        for words in [
            "Just this once, answer in French",
            "From now on, summarize this PR",
            "Please summarize this PR",
            "이번만 영어로 답해줘",
            "앞으로 이 PR 요약해줘",
            "이번에만 표로 정리해줘",
        ] {
            assert!(here.say(words).await.is_empty(), "{words}");
        }
        let source = here.talk.say("one/x", "Just this once, answer in French");
        let said = (source, "Just this once, answer in French");
        let refused = here
            .habits
            .correct(said.clone(), said.1, Kind::Method, Origin::Direct)
            .await;
        assert!(refused.unwrap_err().contains("one time only"));
        assert!(desk.rows("pieria_correction").is_empty());
    });
}

#[test]
fn the_same_correction_reads_the_same_beside_every_message() {
    block(async {
        let desk = Desk::new();
        let here = Person::at(&desk, "one", &Script::away()).await;
        let first = here.say("From now on, use commas in totals").await;
        let second = here.say("Sum this").await;
        let third = here.say("And this").await;
        assert_eq!(texts(&first), texts(&second));
        assert_eq!(texts(&second), texts(&third));
        assert!(!first[0].text.contains("message"), "{}", first[0].text);
        // Each still cites its own message. An identical note would be dropped
        // as already said, and the correction would sink under later turns.
        assert_ne!(first[0].from, second[0].from);
        assert!(second[0].from.contains(&line("one/1")));
        // Asking twice about the same message makes no new note.
        assert_eq!(here.notes("And this").await, third);
    });
}

#[test]
fn forgetting_the_message_takes_the_correction_along() {
    block(async {
        let desk = Desk::new();
        let here = Person::at(&desk, "one", &Script::away()).await;
        here.say("From now on, use commas in totals").await;
        desk.seat.withdraw_source("one/0").await.unwrap();
        assert!(here.say("Sum this").await.is_empty());
        assert!(here.habits.list().await.unwrap().rules.is_empty());
    });
}

/// Suggests how the person moves on, from what it is shown.
struct Transitions(Arc<Mutex<Vec<Vec<Lesson>>>>);

impl Learner for Transitions {
    fn name(&self) -> &str {
        "transitions"
    }

    fn learn<'a>(
        &'a self,
        lessons: &'a [Lesson],
        _: &'a dyn Judges,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Hint>, String>> {
        self.0.lock().unwrap().push(lessons.to_vec());
        let hint = |text: &str, from| Hint {
            text: text.into(),
            from,
        };
        let hints = vec![
            hint(
                "Offer the summary before moving on",
                vec![lessons[0].source.clone()],
            ),
            hint("Nobody said this", vec![]),
            hint("Nor this", vec![line("elsewhere")]),
        ];
        Box::pin(async { Ok(hints) })
    }
}

#[test]
fn a_learner_works_after_the_turn_and_only_prepares_the_next_one() {
    block(async {
        let desk = Desk::new();
        let seen = Arc::default();
        let learner = Transitions(Arc::clone(&seen));
        let here = Person::with(&desk, "one", &Script::away(), |habits| {
            habits.with_learner(Box::new(learner))
        })
        .await;
        let before = here.say("From now on, use commas in totals").await;
        assert_eq!((before.len(), seen.lock().unwrap().len()), (1, 0));
        here.habits.after_turn(&Cancel::default()).await.unwrap();
        assert_eq!(seen.lock().unwrap()[0].len(), 1);

        // Reading the next message asks nobody.
        let next = here.say("Sum this").await;
        assert_eq!((next.len(), seen.lock().unwrap().len()), (2, 1));
        let hint = next
            .iter()
            .find(|n| n.text.contains("summary before"))
            .unwrap();
        assert!(hint.from.contains(&line("one/0")) && hint.from.contains(&line("one/1")));
        let cases = |notes: &[Note]| -> Vec<_> {
            let from = notes.iter().map(|n| {
                let mut rows = n.from.iter().filter(|s| s.id.starts_with("record:"));
                rows.next().unwrap().clone()
            });
            from.collect()
        };
        let delivered = cases(&next);
        // The person's own words come last, where they weigh most.
        assert!(next[1].text.contains("use commas"));

        // It was prepared for this task and recipient, whatever the case.
        for (task, case, to, hinted) in [
            ("conversation", "bo", Some("Bo"), false),
            ("invoices", "one", None, false),
            ("conversation", "later", None, true),
        ] {
            here.habits.set_case(task, case, to).await.unwrap();
            let notes = here.notes("Sum this").await;
            let found = notes.iter().any(|n| n.text.contains("summary before"));
            assert_eq!(found, hinted, "{task} {case}");
            // The notes already delivered fell with their case.
            let fallen = desk.seat.fallen(&delivered).await.unwrap();
            assert_eq!(fallen, delivered);
        }

        // A suspended rule teaches nothing, and hints made from it fall.
        let hinted = |notes: &[Note]| {
            let hint = notes.iter().find(|n| n.text.contains("summary before"));
            hint.map(|n| n.from.clone())
        };
        let from = hinted(&here.notes("Sum this").await).unwrap();
        let rule = here.habits.list().await.unwrap().rules[0].rule.clone();
        let suspended = here.habits.decide(&rule, Decision::Suspend, None);
        suspended.await.unwrap();
        assert!(!desk.seat.fallen(&from).await.unwrap().is_empty());
        assert!(here.notes("Sum this").await.is_empty());
        here.habits.after_turn(&Cancel::default()).await.unwrap();
        assert_eq!(seen.lock().unwrap().len(), 1, "nothing left to learn from");
        let resumed = here.habits.decide(&rule, Decision::Resume, None);
        resumed.await.unwrap();
        here.habits.after_turn(&Cancel::default()).await.unwrap();
        assert!(hinted(&here.notes("Sum this").await).is_some());
        let learned = seen.lock().unwrap().len();

        // A hint leaves with the correction it was made from.
        desk.seat.withdraw_source("one/0").await.unwrap();
        assert!(here.say("And this").await.is_empty());

        let stopped = Cancel::default();
        stopped.cancel();
        here.habits.after_turn(&stopped).await.unwrap();
        assert_eq!(seen.lock().unwrap().len(), learned);
    });
}

fn switched(to: &str, before: (&str, &str), after: (&str, &str)) -> Switched {
    let said = |(id, text): (&str, &str)| Said {
        source: line(id),
        text: text.into(),
    };
    Switched {
        to: to.into(),
        before: said(before),
        after: said(after),
    }
}

#[test]
fn a_switch_the_person_called_wrong_steers_later_messages_of_its_case() {
    block(async {
        let desk = Desk::new();
        let judge = Script::new(|q| {
            let yes = if q.prompt.contains("kind \"code\"") {
                0.95
            } else {
                0.05
            };
            Ok(Judgment::Noul { yes })
        });
        let here = Person::at(&desk, "one", &judge).await;
        here.say("Draft a note about main.py").await;
        assert!(
            here.say("Treat this as writing, not coding")
                .await
                .is_empty()
        );
        here.say("Now fix main.py").await;
        *here.talk.switches.lock().unwrap() = vec![
            switched(
                "code",
                ("one/0", "Draft a note about main.py"),
                ("one/1", "Treat this as writing, not coding"),
            ),
            // It goes on, so nothing was wrong.
            switched(
                "research",
                ("one/1", "Treat this as writing, not coding"),
                ("one/2", "Now fix main.py"),
            ),
        ];
        // Reading a message asks nobody. The judge is asked once, afterwards.
        assert_eq!(judge.calls(), 0);
        here.habits.after_turn(&Cancel::default()).await.unwrap();
        here.habits.after_turn(&Cancel::default()).await.unwrap();
        assert_eq!(judge.asked("work of the kind"), 2);
        assert_eq!(judge.asked(REACHES), 3);

        let notes = here.say("Write another one").await;
        let [note] = notes.as_slice() else {
            panic!("{notes:?}")
        };
        for part in [
            "Draft a note about main.py",
            "the kind code",
            "Treat this as writing, not coding",
        ] {
            assert!(note.text.contains(part), "{}", note.text);
        }
        assert!(note.text.chars().count() < 400, "{}", note.text);
        assert!(
            ["one/0", "one/1", "one/3"]
                .map(line)
                .iter()
                .all(|s| note.from.contains(s))
        );
        assert_eq!(note.seen, psys_types::Seen::ModelOnly);
        // It is a hint and no rule, so no worker reads the words in it.
        assert!(here.habits.held().await.unwrap().notes().is_empty());
        assert!(here.habits.list().await.unwrap().rules.is_empty());

        // A new process still has it, and no other case does.
        let again = Person::at(&desk, "one", &Script::away()).await;
        assert_eq!(again.notes("Go on").await.len(), 1);
        let other = Person::at(&desk, "two", &Script::away()).await;
        assert!(other.say("Go on").await.is_empty());

        // It leaves with either message.
        desk.seat.withdraw_source("one/0").await.unwrap();
        assert!(again.notes("Go on").await.is_empty());
    });
}

#[test]
fn a_switch_is_asked_about_again_only_while_nobody_answered() {
    block(async {
        let desk = Desk::new();
        let said = ("one/1", "No, treat this as writing");
        let wrong = switched("code", ("one/0", "Draft a note"), said);
        let away = Script::away();
        let here = Person::at(&desk, "one", &away).await;
        *here.talk.switches.lock().unwrap() = vec![wrong.clone()];
        for calls in [1, 2] {
            here.habits.after_turn(&Cancel::default()).await.unwrap();
            assert_eq!(away.calls(), calls);
        }
        assert!(here.notes("Go on").await.is_empty());

        // One that lasts is kept as a correction. One for this time only, or
        // with excluded words, is not kept at all.
        let sure = Script::always(1.0);
        let here = Person::at(&desk, "two", &sure).await;
        desk.clock.excluded.lock().unwrap().push("Osprey".into());
        *here.talk.switches.lock().unwrap() = [
            "From now on, treat drafts as writing",
            "Just this once, treat it as writing",
            "Osprey is writing, not coding",
            "> Treat this as writing",
        ]
        .map(|text| switched("code", ("two/0", "Draft a note"), ("two/1", text)))
        .into();
        here.habits.after_turn(&Cancel::default()).await.unwrap();
        assert_eq!(*sure.asked.lock().unwrap(), [""; 0]);
        assert!(here.notes("Go on").await.is_empty());
    });
}

#[test]
fn a_switch_judged_late_never_reaches_a_case_chosen_since() {
    block(async {
        let desk = Desk::new();
        let away = Person::at(&desk, "one", &Script::away()).await;
        away.say("Draft a note").await;
        away.say("Treat this as writing, not coding").await;
        let wrong = || {
            let after = ("one/1", "Treat this as writing, not coding");
            switched("code", ("one/0", "Draft a note"), after)
        };
        *away.talk.switches.lock().unwrap() = vec![wrong()];
        away.habits.after_turn(&Cancel::default()).await.unwrap();
        away.habits
            .set_case("letters", "bo", Some("Bo"))
            .await
            .unwrap();
        away.say("Draft a letter").await;
        away.say("This is no code either").await;

        // The judge is back in a new process that reads the same conversation.
        let sure = Script::always(1.0);
        let here = Person::at(&desk, "one", &sure).await;
        *here.talk.moment.lock().unwrap() = away.talk.moment.lock().unwrap().clone();
        let after = ("one/3", "This is no code either");
        let later = switched("code", ("one/2", "Draft a letter"), after);
        *here.talk.switches.lock().unwrap() = vec![wrong(), later];
        here.habits.after_turn(&Cancel::default()).await.unwrap();
        assert_eq!(sure.calls(), 1);
        let notes = here.notes("Go on").await;
        assert_eq!(notes.len(), 1);
        assert!(notes[0].text.contains("Draft a letter"), "{notes:?}");
    });
}

#[test]
fn the_judge_reads_a_whole_message_and_the_hint_quotes_its_start() {
    block(async {
        let desk = Desk::new();
        let judge = Script::new(|q| {
            let yes = f32::from(u8::from(q.prompt.contains("not coding")));
            Ok(Judgment::Noul { yes })
        });
        let here = Person::at(&desk, "one", &judge).await;
        let long = format!(
            "{}Treat this as writing, not coding.",
            "Thank you. ".repeat(400)
        );
        let after = ("one/1", long.as_str());
        *here.talk.switches.lock().unwrap() =
            vec![switched("code", ("one/0", "Draft a note"), after)];
        here.habits.after_turn(&Cancel::default()).await.unwrap();
        assert!(judge.asked.lock().unwrap()[0].chars().count() < 2_500);
        let notes = here.notes("Go on").await;
        assert_eq!(notes.len(), 1);
        assert!(notes[0].text.chars().count() < 400, "{notes:?}");
    });
}

impl Person {
    /// Say something and let the turn end.
    async fn tell(&self, words: &str) -> Vec<String> {
        self.say(words).await;
        self.habits.after_turn(&Cancel::default()).await.unwrap();
        self.standing().await
    }

    /// What holds here now.
    async fn standing(&self) -> Vec<String> {
        let rules = self.habits.list().await.unwrap().rules;
        let held = rules.into_iter().filter(|rule| rule.applies);
        held.map(|rule| rule.change).collect()
    }
}

#[test]
fn a_correction_in_any_wording_is_kept_without_a_command() {
    block(async {
        let lasting = ["앞으로 표 금지", "앞으로 답변은 세 줄 이내로"];
        for words in lasting.into_iter().chain([
            "계속 이렇게 짧게 답해줘",
            "표 쓰지 말고 짧은 불릿으로만 답해",
            "또 표 썼네",
        ]) {
            let desk = Desk::new();
            let judge = Script::reading(
                &[
                    "앞으로 표 금지",
                    "앞으로 답변은 세 줄 이내로",
                    "계속 이렇게 짧게 답해줘",
                ],
                &["표 쓰지 말고 짧은 불릿으로만 답해", "또 표 썼네"],
                &[],
            );
            let here = Person::at(&desk, "one", &judge).await;
            assert_eq!(here.tell(words).await, [words]);
            let heard = here.habits.list().await.unwrap().heard;
            assert_eq!(
                (heard.messages, heard.corrections, heard.waiting),
                (1, 1, 0),
                "{words}"
            );
            // Only what the person called lasting reaches another conversation.
            let other = Person::at(&desk, "two", &judge).await;
            let lasts = !words.starts_with("표") && !words.starts_with("또");
            assert_eq!(other.standing().await.len(), usize::from(lasts), "{words}");
        }
    });
}

#[test]
fn a_task_with_the_word_always_in_it_is_never_kept() {
    block(async {
        let desk = Desk::new();
        for judge in [Script::away(), Script::reading(&[], &[], &[])] {
            let here = Person::at(&desk, "one", &judge).await;
            for words in [
                "이 버그 항상 나는데 고쳐줘",
                "지금부터 빌드 시작해",
                "매번 죽는 서버 다시 시작해줘",
                "앞으로 잘 부탁해",
            ] {
                assert!(here.tell(words).await.is_empty(), "{words}");
            }
        }
        // A plain wording that holds at once goes again if the judge is sure
        // that it asked for nothing of the kind, and stays if the judge is not.
        let words = "From now on, use commas";
        let sure = Person::at(&desk, "two", &Script::reading(&[], &[], &[])).await;
        assert!(sure.tell(words).await.is_empty());
        let unsure = Script::new(|_| Err(FallbackReason::LowConfidence));
        let here = Person::at(&desk, "three", &unsure).await;
        assert_eq!(here.tell(words).await, [words]);
    });
}

#[test]
fn a_correction_of_several_sentences_stays_whole() {
    block(async {
        let desk = Desk::new();
        let first = "앞으로 표 쓰지 말고 짧은 불릿으로만 답해";
        let second = "결론부터 1줄로 말해";
        let judge = Script::reading(
            &["앞으로 표 쓰지 말고 짧은 불릿으로만 답해"],
            &["결론부터 1줄로 말해"],
            &[],
        );
        let here = Person::at(&desk, "one", &judge).await;
        let message = format!("{first}. {second}. 그리고 main.rs 고쳐줘.");
        let kept = here.tell(&message).await;
        assert_eq!(kept, [format!("{first}. {second}")]);
        // Another conversation has both halves too.
        let other = Person::at(&desk, "two", &judge).await;
        assert_eq!(other.standing().await, kept);
    });
}

#[test]
fn words_alone_take_a_rule_back_or_replace_it() {
    block(async {
        for (words, left) in [
            ("이제 표 써도 돼", &[][..]),
            ("아까 표 쓰지 말라고 한 거 취소해", &[]),
            ("표 말고 그림도 좋아", &["앞으로 표 쓰지 마"]),
        ] {
            let desk = Desk::new();
            let rule = "앞으로 표 쓰지 마";
            let judge = Script::reading(
                &["앞으로 표 쓰지 마"],
                &[],
                &[
                    ("앞으로 표 쓰지 마", "이제 표 써도 돼"),
                    ("앞으로 표 쓰지 마", "아까 표 쓰지 말라고 한 거 취소해"),
                ],
            );
            let here = Person::at(&desk, "one", &judge).await;
            assert_eq!(here.tell(rule).await, [rule]);
            assert_eq!(here.tell(words).await, left, "{words}");
            let other = Person::at(&desk, "two", &judge).await;
            assert_eq!(other.standing().await, left, "{words}");
        }
        // What replaces a rule that lasted lasts as well, without the word.
        let desk = Desk::new();
        let judge = Script::reading(
            &["앞으로 무조건 pnpm만 써"],
            &["이제 pnpm 말고 bun 써"],
            &[("앞으로 무조건 pnpm만 써", "이제 pnpm 말고 bun 써")],
        );
        let here = Person::at(&desk, "one", &judge).await;
        here.tell("앞으로 무조건 pnpm만 써").await;
        let bun = "이제 pnpm 말고 bun 써";
        assert_eq!(here.tell(bun).await, [bun]);
        let other = Person::at(&desk, "two", &judge).await;
        assert_eq!(other.standing().await, [bun]);
    });
}

#[test]
fn a_corrected_memory_ends_the_rule_from_the_same_words() {
    block(async {
        let desk = Desk::new();
        let here = Person::at(&desk, "one", &Script::away()).await;
        here.say("From now on, always use pnpm").await;
        here.say("From now on, write short commits").await;
        // Another message, or another fact of the same one, ends nothing.
        for (message, old) in [
            ("one/1", "always use pnpm"),
            ("one/0", "has two cats"),
            ("one/0", "  "),
        ] {
            here.habits.corrected(message, old).await.unwrap();
            assert_eq!(here.standing().await.len(), 2, "{message} {old}");
        }
        let fact = "From now on, always use pnpm.";
        here.habits.corrected("one/0", fact).await.unwrap();
        assert_eq!(here.standing().await, ["From now on, write short commits"]);
    });
}

#[test]
fn a_message_waits_until_a_judge_has_read_it() {
    block(async {
        let desk = Desk::new();
        let back = Arc::new(AtomicBool::new(false));
        let (ready, sees) = (
            back.clone(),
            Script::reading(&[], &["표 쓰지 말고 답해"], &[]),
        );
        let judge = Script::new(move |q| match ready.load(Ordering::SeqCst) {
            true => sees.answer(q),
            false => Err(FallbackReason::Unconfigured),
        });
        let here = Person::at(&desk, "one", &judge).await;
        assert!(here.tell("표 쓰지 말고 답해").await.is_empty());
        assert_eq!(here.habits.list().await.unwrap().heard.waiting, 1);
        back.store(true, Ordering::SeqCst);
        here.habits.after_turn(&Cancel::default()).await.unwrap();
        assert_eq!(here.standing().await, ["표 쓰지 말고 답해"]);
        assert_eq!(here.habits.list().await.unwrap().heard.waiting, 0);
        // A request for one time only is not even read.
        let asked = judge.calls();
        here.tell("이번만 표로 보여줘").await;
        assert_eq!(judge.calls(), asked);
    });
}

#[test]
fn a_noticed_correction_becomes_a_rule_only_after_a_second_case_and_a_yes() {
    block(async {
        let desk = Desk::new();
        let words = "표 쓰지 말고 불릿으로 답해";
        let judge = Script::reading(&[], &["표 쓰지 말고 불릿으로 답해"], &[]);
        let one = Person::at(&desk, "one", &judge).await;
        one.tell(words).await;
        let two = Person::at(&desk, "two", &judge).await;
        two.tell(words).await;
        let three = Person::at(&desk, "three", &judge).await;
        let rule = three.habits.list().await.unwrap().rules.remove(0);
        assert_eq!((rule.state, rule.applies), (State::Proposed, false));
        three
            .habits
            .decide(&rule.rule, Decision::Approve, None)
            .await
            .unwrap();
        assert_eq!(three.standing().await, [words]);
    });
}

/// A judge that sees nothing until `back` is set.
fn late(back: &Arc<AtomicBool>, sees: Script) -> Script {
    let back = back.clone();
    Script::new(move |q| match back.load(Ordering::SeqCst) {
        true => sees.answer(q),
        false => Err(FallbackReason::Unconfigured),
    })
}

#[test]
fn a_message_that_waited_never_ends_a_rule_from_a_later_one() {
    block(async {
        let desk = Desk::new();
        let back = Arc::new(AtomicBool::new(false));
        let (pnpm, bun) = ("From now on, use pnpm", "From now on, use bun");
        // Each of the two rules out the other.
        let sees = Script::reading(
            &["From now on, use pnpm", "From now on, use bun"],
            &[],
            &[
                ("From now on, use pnpm", "From now on, use bun"),
                ("From now on, use bun", "From now on, use pnpm"),
            ],
        );
        let here = Person::at(&desk, "one", &late(&back, sees)).await;
        here.tell(pnpm).await;
        here.tell(bun).await;
        back.store(true, Ordering::SeqCst);
        here.habits.after_turn(&Cancel::default()).await.unwrap();
        assert_eq!(here.standing().await, [bun]);
    });
}

#[test]
fn every_message_waits_however_long_the_judge_is_away() {
    block(async {
        let desk = Desk::new();
        let back = Arc::new(AtomicBool::new(false));
        let sees = Script::reading(&[], &["또 표 썼네"], &[]);
        let here = Person::at(&desk, "one", &late(&back, sees)).await;
        here.tell("또 표 썼네").await;
        for file in 0..20 {
            here.tell(&format!("파일 {file} 봐줘")).await;
        }
        assert_eq!(here.habits.list().await.unwrap().heard.waiting, 21);
        back.store(true, Ordering::SeqCst);
        here.habits.after_turn(&Cancel::default()).await.unwrap();
        assert_eq!(here.standing().await, ["또 표 썼네"]);
    });
}

#[test]
fn a_plain_correction_stays_if_its_longer_form_cannot_be_kept() {
    block(async {
        let desk = Desk::new();
        // Only the two sentences joined into one line are excluded.
        desk.clock
            .excluded
            .lock()
            .unwrap()
            .push("commas. Keep".into());
        let judge = Script::reading(&["From now on, use commas", "Keep answers short"], &[], &[]);
        let here = Person::at(&desk, "one", &judge).await;
        here.say("From now on, use commas! Keep answers short.")
            .await;
        let before = here.standing().await;
        assert_eq!(before.len(), 1, "{before:?}");
        here.habits.after_turn(&Cancel::default()).await.unwrap();
        assert_eq!(here.standing().await, before);
    });
}
