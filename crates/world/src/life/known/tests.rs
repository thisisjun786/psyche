// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::life::support::*;

fn teach(life: &mut Life, at: Ms, body: Body) {
    let n = life.seq + 1;
    apply(
        life,
        &setting(),
        &Entry {
            seq: n,
            now: at,
            at,
            key: &n.to_string(),
            body: &body,
        },
    );
    life.seq = n;
    life.now = at;
}

fn words(to: &[&str], at: Ms) -> Body {
    Body::In(In {
        source: "letter".into(),
        revision: 1,
        author: "visitor".into(),
        to: to.iter().map(|s| s.to_string()).collect(),
        text: "The ferry left.".into(),
        at,
    })
}

#[test]
fn only_witnesses_see_arrivals_and_only_the_actor_knows_a_miss_or_failure() {
    let mut life = Life::default();
    let mut verdict = Verdict {
        agent: "fern".into(),
        attempt: Attempt {
            at: 1,
            until: 2,
            place: "pier".into(),
            what: "Check the tide.".into(),
            with: vec!["reed".into()],
            plan: None,
        },
        result: Outcome::Went,
        missed: vec!["reed".into()],
    };
    let tick = |v| {
        Body::Tick(Tick {
            at: 1,
            verdicts: vec![v],
            sights: vec![Sight {
                place: "pier".into(),
                agents: vec!["fern".into(), "kite".into()],
            }],
            encounters: vec![],
        })
    };
    teach(&mut life, 1, tick(verdict.clone()));
    assert_eq!(life.known["kite"][0].how, How::Saw);
    assert_eq!(life.known["kite"][0].what, "", "it was meant for reed");
    let miss = &life.known["fern"][0];
    assert!(miss.what.starts_with("Did not find reed there."));
    assert_eq!(
        miss.with,
        ["kite"],
        "whoever was not there was not with them"
    );
    assert_eq!(seen(&life, "fern", "reed"), None);
    for (who, whom) in [("fern", "kite"), ("kite", "fern")] {
        assert_eq!(seen(&life, who, whom), Some((1, "pier".into())));
    }
    assert!(!knows(&life, "reed", 1));
    verdict.result = Outcome::Closed;
    verdict.missed.clear();
    teach(&mut life, 2, tick(verdict));
    assert!(knows(&life, "fern", 2));
    assert!(!knows(&life, "kite", 2));
}

#[test]
fn retelling_keeps_the_original_time_but_only_the_tellers_version() {
    let mut life = Life::default();
    teach(&mut life, 4, words(&["fern"], 2));
    assert!(!knows(&life, "kite", 1));
    assert_eq!(life.known["fern"][0].occurred, 2);
    assert_eq!(life.known["fern"][0].learned, 4);
    let side = |id: &str, heard| Side {
        agent: id.into(),
        spoke: None,
        took: None,
        heard,
        told: vec![],
        matters: vec![],
    };
    teach(
        &mut life,
        7,
        Body::Close(Close {
            meeting: "meet/7/fern+kite".into(),
            at: 7,
            until: 9,
            ending: Ending::Left,
            what: Some("They spoke.".into()),
            agreed: vec![],
            sides: vec![
                side("fern", vec![]),
                side(
                    "kite",
                    vec![Heard {
                        from: "fern".into(),
                        about: 1,
                        text: "It sank.".into(),
                    }],
                ),
            ],
            proposed: vec![],
            joined: vec![],
        }),
    );
    let items = &life.known["kite"];
    assert_eq!(items[0].how, How::Met);
    assert_eq!(life.meetings("kite").count(), 1);
    assert_eq!(items[0].what, life.known["fern"][1].what);
    let heard = &items[1];
    assert_eq!(
        (heard.event, heard.occurred, heard.seq, heard.learned),
        (1, 2, 2, 7)
    );
    assert_eq!(heard.what, "It sank.");
    assert_eq!(
        heard.how,
        How::Heard {
            from: "fern".into(),
            about: 1
        }
    );
    assert!(knows(&life, "kite", 1));
    assert!(!knows(&life, "reed", 2));
}

#[test]
fn a_day_keeps_its_own_verdicts_meetings_and_words_until_the_next_waking() {
    let mut life = Life::default();
    teach(&mut life, 7, wake(vec![], vec![]));
    let verdict = Verdict {
        agent: "fern".into(),
        attempt: Attempt {
            at: 8,
            until: 9,
            place: "cafe".into(),
            what: "Open the clock.".into(),
            with: vec![],
            plan: None,
        },
        result: Outcome::Went,
        missed: vec![],
    };
    teach(
        &mut life,
        8,
        Body::Tick(Tick {
            at: 8,
            verdicts: vec![verdict.clone()],
            sights: vec![Sight {
                place: "cafe".into(),
                agents: vec!["fern".into(), "kite".into()],
            }],
            encounters: vec![],
        }),
    );
    let side = |id: &str, told: &str| Side {
        agent: id.into(),
        spoke: None,
        took: None,
        told: vec![told.into()],
        heard: vec![],
        matters: vec![],
    };
    teach(
        &mut life,
        9,
        Body::Close(Close {
            meeting: "meet/9/fern+kite".into(),
            at: 9,
            until: 10,
            ending: Ending::Left,
            what: Some("They spoke.".into()),
            agreed: vec![],
            sides: vec![side("fern", "The spring broke."), side("kite", "I slept.")],
            proposed: vec![],
            joined: vec![],
        }),
    );
    let fern = &life.today["fern"];
    assert_eq!(fern.ticks, [(2, verdict)]);
    assert_eq!(fern.told, ["The spring broke."]);
    assert_eq!(fern.meetings.len(), 1);
    assert_eq!(fern.meetings[0].what, "They spoke.");
    assert!(
        life.today["kite"].ticks.is_empty(),
        "an onlooker did not do it"
    );
    let mut slept = life.clone();
    teach(&mut slept, 30, wake(vec![], vec![]));
    assert_eq!(slept.today["fern"], Today::default());
    assert_eq!(slept.today["kite"], life.today["kite"]);
    teach(&mut life, 30, Body::Gap(Gap { from: 10, to: 30 }));
    assert!(life.today.is_empty());
}

fn wake(plans: Vec<PlanMove>, read: Vec<Seq>) -> Body {
    Body::Wake(Wake {
        agent: "fern".into(),
        at: 7,
        day: 0,
        until: 20,
        tries: vec![],
        plans,
        read,
        comments: vec![],
        gave_up: false,
    })
}

#[test]
fn a_public_post_is_learned_only_on_reading() {
    let mut life = Life::default();
    teach(&mut life, 1, words(&[], 1));
    assert!(life.known.is_empty());
    life.posts.insert(
        1,
        Post {
            author: "visitor".into(),
            text: "The ferry left.".into(),
            at: 1,
            source: Some(("letter".into(), 1)),
            comments: vec![],
            read_by: Default::default(),
        },
    );
    teach(&mut life, 7, wake(vec![], vec![1]));
    let item = &life.known["fern"][0];
    assert_eq!(
        item.how,
        How::Read {
            author: "visitor".into()
        }
    );
    assert_eq!((item.event, item.occurred, item.learned), (1, 1, 7));
    assert!(knows(&life, "fern", 2) && knows(&life, "fern", 1));
    assert!(!knows(&life, "kite", 1));
}

fn rethink(plans: Vec<PlanMove>) -> Body {
    Body::Rethink(Rethink {
        agent: "fern".into(),
        at: 9,
        day: 0,
        about: vec![1],
        tries: vec![],
        plans,
        gave_up: false,
    })
}

#[test]
fn shared_changes_reach_only_the_other_partners() {
    let mut life = Life::default();
    life.plans.insert(
        "p".into(),
        Plan {
            agents: vec!["fern".into(), "kite".into(), "reed".into()],
            aim: "Fish".into(),
            written: None,
            worded: None,
            next: None,
            state: PlanState::Open,
            kept: vec![],
            unanswered: None,
            ended: None,
            trail: vec![],
            changed: 0,
            set: 0,
            by: None,
        },
    );
    teach(
        &mut life,
        7,
        wake(
            vec![PlanMove::Next {
                plan: "p".into(),
                next: Next {
                    at: 14,
                    place: "pier".into(),
                    what: "Cast nets".into(),
                },
            }],
            vec![],
        ),
    );
    teach(
        &mut life,
        9,
        rethink(vec![PlanMove::Drop {
            plan: "p".into(),
            why: "Storm".into(),
        }]),
    );
    assert_eq!(life.known.len(), 2);
    for id in ["kite", "reed"] {
        let items = &life.known[id];
        assert_eq!(items.len(), 2);
        for (item, seq, at, text) in [(&items[0], 1, 7, "pier"), (&items[1], 2, 9, "Storm")] {
            assert_eq!(
                item.how,
                How::Heard {
                    from: "fern".into(),
                    about: seq
                }
            );
            assert_eq!((item.event, item.learned), (seq, at));
            assert!(item.what.contains(text));
        }
    }
}

#[test]
fn a_name_is_known_from_before_from_speech_or_from_words() {
    let mut s = setting();
    let mut life = Life::start(&s);
    let sees = |s: &Setting, life: &Life, a, b| super::knows_name(s, life, a, b);
    assert!(sees(&s, &life, "reed", "kite") && !sees(&s, &life, "reed", "fern"));
    // One tie is enough for both.
    s.ties.retain(|t| t.from == "reed");
    assert!(sees(&s, &life, "kite", "reed"));
    s.ties.clear();
    assert!(!sees(&s, &life, "kite", "reed"));
    life.met.insert(("kite".into(), "reed".into()));
    assert!(sees(&s, &life, "kite", "reed") && !sees(&s, &life, "reed", "kite"));
    for (how, knows) in [
        (How::Saw, false),
        (
            How::Read {
                author: "fern".into(),
            },
            true,
        ),
        (
            How::Heard {
                from: "fern".into(),
                about: 1,
            },
            true,
        ),
    ] {
        let item = Known {
            how,
            with: vec!["fern".into()],
            ..Known::direct(1, MIDNIGHT, "The tide is out.")
        };
        life.known.insert("moss".into(), vec![item]);
        assert_eq!(sees(&s, &life, "moss", "fern"), knows);
    }
}

#[test]
fn rethinking_alone_teaches_nothing() {
    let mut life = Life::default();
    teach(&mut life, 8, words(&["fern"], 8));
    let prior = life.known.clone();
    teach(
        &mut life,
        9,
        rethink(vec![PlanMove::New {
            aim: "Read".into(),
            next: None,
        }]),
    );
    assert_eq!(life.known, prior);
}

#[test]
fn forty_days_keep_two_in_detail_and_older_summaries() {
    let mut life = Life::default();
    for day in 0..40 {
        let start = at(day, 7, 0);
        for n in 0..4 {
            teach(&mut life, start + n, words(&["fern"], start + n));
        }
        teach(
            &mut life,
            start + 5,
            Body::Sleep(Sleep {
                agent: "fern".into(),
                day: day.try_into().unwrap(),
                at: start + 5,
                next_wake: at(day + 1, 7, 0),
                went: vec![],
                summary: Some(format!("Day {day}")),
                post: None,
                matters: vec![],
            }),
        );
    }
    let b = brief(&setting(), &life, "fern");
    assert_eq!(b["always"], json!(setting().person("fern").unwrap().knows));
    let recent = b["recent"].as_array().unwrap();
    assert!(recent.len() <= LIMIT);
    let ids: Vec<_> = recent.iter().map(|v| v["seq"].as_u64().unwrap()).collect();
    assert_eq!(
        ids,
        (5..=190).step_by(5).chain(191..=200).collect::<Vec<_>>()
    );
    assert!(knows(&life, "fern", 1));
}

#[test]
fn only_a_fact_that_says_so_or_holds_a_secret_is_kept_back() {
    let mut s = setting();
    let kept = [
        "Nobody knows that the skiff is gone.",
        "Hasn't told Kite about the letter.",
        "Is ASHAMED of the old boat.",
        "Once forged the tide records for the harbour.",
        // "Hides the fact of being ill" and "a secret from the family", in Korean.
        "\u{c544}\u{d508} \u{ac83}\u{c744} \u{c228}\u{ae30}\u{ace0} \u{c788}\u{b2e4}.",
        "\u{ac00}\u{c871}\u{c5d0}\u{ac8c}\u{b294} \u{be44}\u{bc00}\u{c774}\u{b2e4}.",
    ];
    let ordinary = [
        "Moss and Fern are friends.",
        "The secretary keeps the harbour keys.",
        "The ferry leaves at six.",
        "",
    ];
    let shared = "Nobody knows who built the pier.";
    s.cast.iter_mut().find(|p| p.id == "kite").unwrap().knows = vec![shared.into()];
    let reed = s.cast.iter_mut().find(|p| p.id == "reed").unwrap();
    reed.secrets = vec![
        "Reed forged the tide records for a whole winter.".into(),
        String::new(),
    ];
    reed.knows = [&kept[..], &ordinary, &[shared]]
        .concat()
        .into_iter()
        .map(String::from)
        .collect();
    let reed = s.person("reed").unwrap();
    assert_eq!(kept_back(&s, reed), kept);
    // A plan is seen by onlookers, so a day still learns of everything nobody else knows.
    assert_eq!(alone(&s, reed), [&kept[..], &ordinary].concat());
}

#[test]
fn a_plain_negation_or_two_secrets_side_by_side_keep_nothing_back() {
    let mut s = setting();
    let kept = [
        "Has not told Kite about the letter.",
        "Hasn\u{2019}t told Moss either.",
        "Must never tell the crew.",
        "Won't tell who broke the lamp.",
    ];
    let ordinary = [
        "Can't tell the twins apart.",
        "The sign doesn't tell when the ferry leaves.",
        "Was not told about the new timetable.",
        "Wasn't told either.",
        "Could never tell port from starboard.",
        // The end of one secret and the start of the other, but neither of them.
        "At the old mill Reed owes nobody a favour.",
    ];
    let reed = s.cast.iter_mut().find(|p| p.id == "reed").unwrap();
    reed.secrets = vec![
        "Slept in the old mill.".into(),
        "Reed owes Moss money.".into(),
    ];
    reed.knows = kept
        .iter()
        .chain(&ordinary)
        .map(|k| k.to_string())
        .collect();
    assert_eq!(kept_back(&s, s.person("reed").unwrap()), kept);
}

#[test]
fn a_talk_stays_known_for_as_long_as_what_it_left_is_open() {
    let s = setting();
    let night = |life: &mut Life, day: u64| {
        let sleep = Sleep {
            agent: "fern".into(),
            day: day.try_into().unwrap(),
            at: at(day, 23, 0),
            next_wake: at(day + 1, 7, 0),
            went: vec![],
            summary: Some("Swept the shop.".into()),
            post: None,
            matters: vec![],
        };
        teach(life, at(day, 23, 0), Body::Sleep(sleep));
    };
    let talk = |life: &mut Life, hour: u64, what: &str| {
        let item = Known {
            how: How::Met,
            with: vec!["kite".into()],
            ..Known::direct(life.seq + 1, at(0, hour, 0), what)
        };
        life.known.entry("fern".into()).or_default().push(item);
        life.seq += 1;
        life.seq
    };
    let mut life = Life::default();
    let promised = talk(&mut life, 9, "Kite will write by five tomorrow.");
    let owed = talk(&mut life, 10, "Fern asked for the ladder back.");
    let idle = talk(&mut life, 11, "They spoke of the fog.");
    let agreement = Plan {
        agents: vec!["fern".into(), "kite".into()],
        by: None,
        aim: "Kite writes to Fern.".into(),
        written: Some(at(0, 9, 0)),
        worded: None,
        next: None,
        state: PlanState::Open,
        kept: vec![],
        unanswered: None,
        ended: None,
        trail: vec![promised],
        changed: 0,
        set: 0,
    };
    life.plans.insert("p".into(), agreement);
    let matter = Matter {
        of: "fern".into(),
        toward: "kite".into(),
        text: "The ladder is still out.".into(),
        opened: owed,
        settled: None,
    };
    life.matters.insert("m".into(), matter);
    let shown = |life: &Life| -> Vec<Seq> {
        let all = recent(life, "fern").into_iter();
        all.filter(|k| k.how == How::Met).map(|k| k.seq).collect()
    };
    for day in 0..2 {
        night(&mut life, day);
        assert_eq!(shown(&life), [promised, owed, idle]);
    }
    // From the third day on only what binds someone is left, however many days go by.
    for day in 2..200 {
        night(&mut life, day);
        assert_eq!(shown(&life), [promised, owed], "day {day}");
        assert!(recent(&life, "fern").len() <= LIMIT);
    }
    let all = brief(&s, &life, "fern")["recent"].clone();
    assert_eq!(all[0]["what"], "Kite will write by five tomorrow.");
    // Kept, let go or settled, it fades like any other talk.
    for state in [
        PlanState::Done,
        PlanState::Dropped,
        PlanState::Failed,
        PlanState::Proposed,
    ] {
        let mut over = life.clone();
        over.plans.get_mut("p").unwrap().state = state;
        assert_eq!(shown(&over), [owed]);
        over.matters.get_mut("m").unwrap().settled = Some(99);
        assert!(shown(&over).is_empty());
    }
}
