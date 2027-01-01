// SPDX-License-Identifier: AGPL-3.0-only
//! Speaking first without any product around the engine: limits, quiet hours,
//! the person's wishes, promised reports and how readily an agent speaks up.
mod support;
use psys_behavior::{
    contacts::{Commitments, Held, Notice, Outcome, Policy, Promised, Promises, Room, Shown},
    initiative::Preference,
};
use psys_outlets::{
    At, Cancel,
    outlets::{Cx, HeardIn, Plug},
    seat_test::block,
};
use std::sync::{Arc, Mutex};
use support::*;

const HOUR: u64 = 60 * MINUTE;

/// Two contacts a day, an hour apart at first, never at night.
fn policy(more: &str) -> Policy {
    Policy::parse(&format!(
        r#"{{"cap":2,"window_ms":{},"first_gap_ms":{HOUR},"quiet":["22:00","08:00"],"check_ins":true{more}}}"#,
        24 * HOUR
    ))
    .unwrap()
}

fn room(desk: &Desk, judge: &Script, policy: Policy) -> Arc<Room> {
    let talk = Arc::new(Talk::default());
    let judges = Arc::new(judge.clone());
    let key = session("talk");
    Arc::new(Room::new(
        desk.store(),
        desk.host(),
        talk,
        judges,
        key,
        policy,
    ))
}

/// Run the room until it has rested past `until`, and return what it showed.
async fn shown(desk: &Desk, room: &Room, until: u64) -> Vec<(u64, Notice)> {
    use psys_behavior::host::Host;
    let (seen, stop) = (Mutex::new(vec![]), Cancel::default());
    {
        let mut run = std::pin::pin!(room.run(&stop, |notice| {
            seen.lock().unwrap().push((desk.clock.now().0, notice));
            Box::pin(async { Shown::Yes })
        }));
        std::future::poll_fn(|cx| {
            if desk.clock.now().0 > until {
                stop.cancel();
            }
            run.as_mut().poll(cx)
        })
        .await;
    }
    seen.into_inner().unwrap()
}

#[test]
fn contacts_keep_their_distance_and_their_daily_limit_across_sessions() {
    block(async {
        let desk = Desk::new();
        let yes = Script::always(1.0);
        let here = room(&desk, &yes, policy(""));
        here.open().await.unwrap();
        for text in ["one", "two", "three"] {
            here.check_in(text, None).await.unwrap().unwrap();
        }
        let seen = shown(&desk, &here, NOON + 9 * HOUR).await;
        let sent: Vec<_> = seen
            .iter()
            .map(|(at, notice)| match notice {
                Notice::CheckIn { agent, text } => ((at - NOON) / HOUR, &**agent, &**text),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(sent, [(0, "ada", "one"), (1, "ada", "two")]);
        // Another session of the same person spends the same allowance.
        let other = room(&desk, &yes, policy(""));
        assert_eq!(other.view().await.unwrap().waiting, 1);
        assert!(
            shown(&desk, &other, NOON + 9 * HOUR + 30 * MINUTE)
                .await
                .is_empty()
        );
    });
}

#[test]
fn nothing_is_said_at_night_or_where_nobody_knows_the_hour() {
    block(async {
        for (offset, sent) in [(Some(0), true), (Some(12 * 60), false), (None, false)] {
            let desk = Desk::new();
            *desk.clock.offset.lock().unwrap() = offset;
            let judge = Script::always(1.0);
            let here = room(&desk, &judge, policy(""));
            here.open().await.unwrap();
            assert_eq!(here.welcomes().await.unwrap(), sent);
            here.check_in("Tea?", None).await.unwrap().unwrap();
            let seen = shown(&desk, &here, NOON + HOUR).await;
            assert_eq!(!seen.is_empty(), sent, "{offset:?}: {seen:?}");
            // The night costs no judgment either.
            assert_eq!(judge.calls() > 0, sent);
        }
    });
}

#[test]
fn a_request_to_stop_cancels_what_waits_and_quiet_never_loosens_it() {
    block(async {
        let desk = Desk::new();
        let here = room(&desk, &Script::always(1.0), policy(""));
        here.open().await.unwrap();
        here.check_in("Tea?", None).await.unwrap().unwrap();
        assert!(here.heard("Stop messaging me").await.unwrap());
        let view = here.view().await.unwrap();
        assert_eq!((view.preference, view.waiting), (Preference::Stopped, 0));
        let refused = here.check_in("Tea?", None).await.unwrap();
        assert_eq!(refused, Err(Held("contact_closed".into())));
        here.prefer(Preference::Quiet).await.unwrap();
        here.prefer(Preference::Stopped).await.unwrap();
        here.heard("Please be quiet for now").await.unwrap();
        assert_eq!(here.view().await.unwrap().preference, Preference::Stopped);
        // Opening the room again brings nothing back.
        here.prefer(Preference::Open).await.unwrap();
        let seen = shown(&desk, &here, NOON + HOUR).await;
        assert!(
            matches!(&*seen, [(_, Notice::Dropped { reason, .. })] if reason == "contact_closed")
        );
    });
}

#[test]
fn doubt_and_an_absent_judge_are_silence() {
    block(async {
        for (judge, why) in [
            (Script::away(), "judgment_unavailable"),
            (Script::always(0.0), "intentional"),
            (Script::always(0.5), "abstained"),
        ] {
            let desk = Desk::new();
            let here = room(&desk, &judge, policy(""));
            here.open().await.unwrap();
            here.check_in("Tea?", Some("writing"))
                .await
                .unwrap()
                .unwrap();
            let seen = shown(&desk, &here, NOON + HOUR).await;
            assert!(
                matches!(&*seen, [(_, Notice::Dropped { reason, .. })] if reason == why),
                "{seen:?}"
            );
            let offered = here.offer("Offer", || Ok(line("file/1")), |_| Ok(Some("draft")));
            assert_eq!(offered.await.unwrap(), Err(Held(why.into())));
        }
    });
}

#[test]
fn the_product_turns_the_knob_and_starts_conservative() {
    block(async {
        let desk = Desk::new();
        let mut prompts = vec![];
        for knob in [
            "",
            r#","proactivity":"conservative""#,
            r#","proactivity":"balanced""#,
            r#","proactivity":"proactive""#,
        ] {
            let judge = Script::away();
            let here = room(&desk, &judge, policy(knob));
            here.open().await.unwrap();
            let offered = here.offer("Offer", || Ok(line("file/1")), |_| Ok(Some("draft")));
            assert!(offered.await.unwrap().is_err());
            let asked = judge.asked.lock().unwrap().clone();
            // Reasons for silence come first at every level.
            assert!(asked[0].contains("The person asked for quiet or distance"));
            prompts.push(asked);
        }
        assert_eq!(prompts[0], prompts[1]);
        assert!(prompts[0][0].contains("remain silent, however relevant and useful"));
        assert!(prompts[0][0].contains("a deadline of theirs"));
        assert!(prompts[1] != prompts[2] && prompts[2] != prompts[3]);
        assert!(prompts[3][0].contains("natural pause"));
        assert!(
            Policy::parse(r#"{"cap":1,"window_ms":1,"first_gap_ms":1,"proactivity":"loud"}"#)
                .is_none()
        );
    });
}

#[test]
fn a_promised_report_comes_when_due_even_without_a_judge_and_only_once() {
    block(async {
        let desk = Desk::new();
        let here = room(&desk, &Script::away(), policy(""));
        here.open().await.unwrap();
        here.promise("p1", NOON + HOUR, "Tests are green")
            .await
            .unwrap();
        let other_terms = here.promise("p1", NOON, "Tests are green").await;
        assert!(other_terms.unwrap_err().contains("other terms"));

        // Until then the agent is reminded beside each message.
        let input = HeardIn {
            owner: owner(),
            session: "talk".into(),
            words: "Hello".into(),
        };
        let cx = Cx {
            now: At(NOON),
            utc_offset_min: None,
            deadline: At(u64::MAX),
            cancel: Cancel::default(),
        };
        let owed = Commitments(here.clone());
        let notes = owed.at(&input, &cx).await.unwrap();
        assert!(texts(&notes)[0].contains("Tue 13:00"), "{notes:?}");
        assert!(texts(&notes)[0].contains("60 minutes from now): Tests are green"));

        let seen = shown(&desk, &here, NOON + 3 * HOUR).await;
        assert!(
            matches!(&*seen, [(at, Notice::Report(Promised { notify: true, .. }))] if *at >= NOON + HOUR),
            "{seen:?}"
        );
        // Nothing is owed any more, and the next message may answer the report.
        let notes = owed.at(&input, &cx).await.unwrap();
        assert!(notes.len() == 1 && notes[0].text.contains("may answer it: Tests are green"));
        assert_eq!(here.view().await.unwrap().reports.len(), 1);
    });
}

#[test]
fn a_draft_is_offered_once_per_version_and_an_empty_one_costs_nothing() {
    block(async {
        let desk = Desk::new();
        let here = room(&desk, &Script::always(1.0), policy(""));
        here.open().await.unwrap();
        let offer = |draft: Option<&'static str>| {
            here.offer("Offer", || Ok(line("file/1")), move |_| Ok(draft))
        };
        let held = |why: &str| Ok(Err(Held(why.into())));
        assert_eq!(offer(None).await, held("no_draft"));
        assert_eq!(offer(Some("draft")).await, Ok(Ok("draft")));
        assert_eq!(offer(Some("draft")).await, held("limit"));
        desk.clock.pass(2 * HOUR);
        assert_eq!(offer(Some("draft")).await, held("no_draft"));
        assert!(!desk.rows("pieria_contact").concat().contains("draft"));
        let unread: Result<Result<(), _>, _> = here
            .offer("Offer", || Ok(line("file/2")), |_| Err("unreadable"))
            .await;
        assert_eq!(unread, Err("unreadable"));
    });
}

/// What the agent reads beside the next message.
async fn beside(room: &Arc<Room>, session: &str) -> Vec<psys_types::Note> {
    let input = HeardIn {
        owner: owner(),
        session: session.into(),
        words: "Thanks".into(),
    };
    let cx = Cx {
        now: At(NOON),
        utc_offset_min: None,
        deadline: At(u64::MAX),
        cancel: Cancel::default(),
    };
    Commitments(room.clone()).at(&input, &cx).await.unwrap()
}

#[test]
fn a_report_is_recorded_only_once_the_person_has_it() {
    block(async {
        let desk = Desk::new();
        let here = room(&desk, &Script::away(), Policy::promises_only());
        here.open().await.unwrap();
        here.promise("p1", NOON + HOUR, "Tests are green")
            .await
            .unwrap();
        // The first reader leaves before it has shown anything.
        desk.clock.set(NOON + 2 * HOUR);
        here.run(&Cancel::default(), |_| Box::pin(async { Shown::Gone }))
            .await;
        let view = here.view().await.unwrap();
        assert_eq!((view.promised, view.reports.len()), (1, 0));

        // The next one cannot show it at once.
        let (tries, stop) = (Mutex::new(vec![]), Cancel::default());
        here.run(&stop, |notice| {
            assert!(matches!(notice, Notice::Report(_)));
            let mut tries = tries.lock().unwrap();
            tries.push(psys_behavior::host::Host::now(&*desk.clock).0);
            let last = tries.len() == 3;
            if last {
                stop.cancel();
            }
            Box::pin(async move {
                if last {
                    Shown::Yes
                } else {
                    Shown::Later(MINUTE)
                }
            })
        })
        .await;
        let tries = tries.into_inner().unwrap();
        assert!(
            tries.windows(2).all(|two| two[1] - two[0] >= MINUTE),
            "{tries:?}"
        );
        let view = here.view().await.unwrap();
        assert_eq!((view.promised, view.reports.len()), (0, 1));
    });
}

#[test]
fn the_agent_reads_once_what_became_of_a_report_in_this_conversation() {
    block(async {
        for (outcome, words) in [
            (Outcome::Arrived, "may answer it: Tea"),
            (Outcome::Unsure, "nobody can tell"),
            (Outcome::Failed, "has not seen it"),
        ] {
            let desk = Desk::new();
            let talk = Arc::new(Talk::default());
            let judges = Arc::new(Script::away());
            let here = Room::new(
                desk.store(),
                desk.host(),
                talk.clone(),
                judges,
                session("talk"),
                Policy::promises_only(),
            );
            let here = Arc::new(here.with_origin(Some("chat:5".into())));
            here.open().await.unwrap();
            here.promise("p1", NOON + HOUR, "Tea").await.unwrap();

            // The host delivers it without any conversation.
            let host = Promises::new(desk.store(), desk.host(), &owner());
            host.start().await.unwrap();
            let open = host.open().await.unwrap();
            assert_eq!(open[0].origin.as_deref(), Some("chat:5"));
            assert_eq!((open[0].due_ms, &*open[0].text), (NOON + HOUR, "Tea"));
            host.reported("p1", Some("talk"), outcome).await.unwrap();
            // A late second word changes nothing.
            host.reported("p1", Some("other"), Outcome::Arrived)
                .await
                .unwrap();
            assert!(host.open().await.unwrap().is_empty());

            let notes = beside(&here, "talk").await;
            assert!(
                notes.len() == 1 && notes[0].text.contains(words),
                "{notes:?}"
            );
            talk.notes
                .lock()
                .unwrap()
                .push((String::new(), notes[0].clone()));
            assert!(beside(&here, "talk").await.is_empty());
        }
    });
}

#[test]
fn promises_alone_let_no_agent_speak_first() {
    block(async {
        let desk = Desk::new();
        let here = room(&desk, &Script::away(), Policy::promises_only());
        here.open().await.unwrap();
        let held = here.check_in("Hello", None).await.unwrap();
        assert_eq!(held, Err(Held("check_ins_off".into())));
        assert_eq!(here.policy().draft_bytes(), 0);
    });
}

#[test]
fn the_judge_reads_what_is_open_behind_a_line_and_a_cancelled_promise_takes_the_line_along() {
    use psys_outlets::{
        Json,
        commit::{Claimed, Commit, Proposal, Step, StepKey},
    };
    block(async {
        let desk = Desk::new();
        let judge = Script::always(1.0);
        let here = room(&desk, &judge, policy(""));
        here.open().await.unwrap();
        here.promise("p1", NOON + 5 * HOUR, "Look at the tide table")
            .await
            .unwrap();
        let owed = here.obligations().await.unwrap();
        let [(promise, accepted)] = &*owed else {
            panic!("{owed:?}");
        };
        assert_eq!(promise.text, "Look at the tide table");
        // The core writes the line beside the room, from what is open.
        let stream = psys_types::Owner::new(owner().product(), owner().person(), "room").unwrap();
        let write = async |key: &str| {
            let step = Step {
                engine: "pieria".into(),
                owner: stream.clone(),
                key: StepKey(key.into()),
                basis: vec![],
                seen: None,
            };
            let claimed = desk.seat.claim(step, At(NOON), 1_000, 3).await.unwrap();
            let Claimed::Yours(claim) = claimed else {
                panic!("{claimed:?}");
            };
            let body = serde_json::json!({"agent":owner().agent(),"text":"The tide turns today.",
                "grounds":["Promised for Tue 17:00: Look at the tide table"]});
            let line = Proposal {
                kind: "pieria_check_in".into(),
                at: At(NOON),
                body: Json(body.to_string()),
                made_from: vec![accepted.clone()],
            };
            desk.seat.commit(claim, vec![line]).await.unwrap();
        };
        write("rhythm/morning/1").await;
        let seen = shown(&desk, &here, NOON + HOUR).await;
        assert!(
            matches!(&*seen, [(_, Notice::CheckIn { text, .. })] if text == "The tide turns today."),
            "{seen:?}"
        );
        assert!(judge.asked("What is open and led to it") > 0);
        assert!(judge.asked("Promised for Tue 17:00") > 0);

        write("rhythm/morning/2").await;
        assert_eq!(here.view().await.unwrap().waiting, 1);
        here.cancel("p1").await.unwrap();
        assert!(here.obligations().await.unwrap().is_empty());
        assert_eq!(here.view().await.unwrap().waiting, 0);
    });
}
