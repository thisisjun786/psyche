// SPDX-License-Identifier: AGPL-3.0-only
//! The whole behavior engine in a core of its own, without any product.
mod support;
use psys_behavior::{
    adaptation::{Kind, Origin},
    affect::Shade,
    contacts::{NOTE, Notice, Outcome, Policy, Promised, Shown},
    habits::{Decision, Reach, State, Taste},
    lachesis::{Core, Lachesis, SELF, Settings, VOICE},
    parts::Parts,
    persona::{Temper, Tidy},
    promise,
    speech::Register,
    voice::Channel,
};
use psys_outlets::{
    At, Cancel, Json, Owner,
    commit::*,
    judgment::{FallbackReason, Judgment, Primitive},
    outlets::{Cx, HeardIn, Plugs},
    projection::{self, MemoryProjection, sync},
    seat::SessionSeat,
    seat_test::block,
    stream::{EngineId, Scope},
};
use psys_types::Note;
use std::sync::{Arc, Mutex, OnceLock};
use support::*;

const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

struct Agent {
    talk: Arc<Talk>,
    engine: Lachesis,
    session: String,
}

fn settings(agent: &str, project: Option<&str>) -> Settings {
    let policy = format!(r#"{{"cap":2,"window_ms":{DAY},"first_gap_ms":{HOUR},"check_ins":true}}"#);
    Settings {
        parts: Parts::ALL,
        reach: Reach {
            agent: Owner::new("desk", "sam", agent).unwrap(),
            project: project.map(str::to_owned),
        },
        repetitions: Some(2),
        contacts: Policy::parse(&policy),
        temper: Temper::Checks,
    }
}

impl Agent {
    async fn open(desk: &Desk, name: &str, judge: &Script, settings: Settings) -> Self {
        let talk = Arc::new(Talk::default());
        let core = Core {
            store: desk.store(),
            host: desk.host(),
            talk: talk.clone(),
            judges: Arc::new(judge.clone()),
            key: session(name),
            origin: None,
        };
        let engine = Lachesis::new(core, settings);
        engine.open().await.unwrap();
        Self {
            talk,
            engine,
            session: name.into(),
        }
    }

    /// Every note beside one message, by plug name.
    async fn say(&self, words: &str) -> Vec<(String, Note)> {
        let count = self.talk.moment.lock().unwrap().through;
        let source = self.talk.say(&format!("{}/{count}", self.session), words);
        self.engine.heard(&source, words).await.unwrap();
        self.notes(words, true).await
    }

    async fn notes(&self, words: &str, talks: bool) -> Vec<(String, Note)> {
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
        let mut plugs = Plugs::default();
        self.engine.register(&mut plugs, talks);
        let mut notes = vec![];
        for plug in &plugs.heard {
            for note in plug.at(&input, &cx).await.unwrap() {
                notes.push((plug.name().to_owned(), note));
            }
        }
        notes
    }

    async fn rule(&self, change: &str, kind: Kind) -> String {
        let count = self.talk.moment.lock().unwrap().through;
        let source = self.talk.say(&format!("{}/{count}", self.session), change);
        let habits = self.engine.habits.as_ref().unwrap();
        let listed = habits
            .correct((source, change), change, kind, Origin::Direct)
            .await
            .unwrap();
        let rule = listed.rules.iter().find(|r| r.change == change);
        rule.unwrap().rule.clone()
    }

    async fn tidy(&self, change: Tidy) -> Result<String, &'static str> {
        self.engine.persona.as_ref().unwrap().tidy(change).await
    }
}

/// The texts of one plug, or of every other one.
fn from_plug(notes: &[(String, Note)], name: &str, own: bool) -> Vec<String> {
    let notes = notes.iter().filter(|(plug, _)| (plug == name) == own);
    notes.map(|(_, note)| note.text.clone()).collect()
}

#[test]
fn mood_and_closeness_change_the_voice_and_not_one_byte_of_work() {
    block(async {
        let mut seen = vec![];
        for moved in [false, true] {
            let desk = Desk::new();
            let judge = Script::always(1.0);
            let here = Agent::open(&desk, "one", &judge, settings("ada", Some("p1"))).await;
            here.say("From now on, use commas in totals").await;
            here.rule("Put the total first", Kind::Method).await;
            let room = here.engine.room.clone().unwrap();
            room.promise("p1", NOON + DAY, "Tests are green")
                .await
                .unwrap();
            here.tidy(Tidy::Prefer {
                text: "I like small functions".into(),
            })
            .await
            .unwrap();
            if moved {
                for shade in [Shade::Low, Shade::Low, Shade::Tense] {
                    let felt = Tidy::Feel {
                        shade,
                        strongly: true,
                    };
                    here.tidy(felt).await.unwrap();
                }
                for _ in 0..3 {
                    here.tidy(Tidy::Closeness { warmer: false }).await.unwrap();
                }
            }
            let notes = here.say("Sum this").await;
            // Every judgment about work: rules, contacts and drafts.
            judge.asked.lock().unwrap().clear();
            here.engine
                .habits
                .as_ref()
                .unwrap()
                .after_turn(&Cancel::default())
                .await
                .unwrap();
            let offered = room.offer("Offer", || Ok(line("file/1")), |_| Ok(Some("draft")));
            offered.await.unwrap().unwrap();
            let asked = judge.asked.lock().unwrap().clone();
            assert!(!asked.is_empty());
            let working = here.notes("Sum this", false).await;
            seen.push((
                from_plug(&notes, VOICE, false),
                asked,
                texts_of(&working),
                from_plug(&notes, VOICE, true),
            ));
        }
        let (calm, moody) = (&seen[0], &seen[1]);
        assert_eq!(calm.0, moody.0, "rules, own perspective and promises");
        assert_eq!(calm.1, moody.1, "what the judge reads");
        assert_eq!(calm.2, moody.2, "a run that only works");
        assert_ne!(calm.3, moody.3);
        assert!(calm.0.iter().any(|text| text.contains("small functions")));
        assert!(moody.3[0].contains("You feel clearly low"), "{:?}", moody.3);
        assert!(moody.3[0].contains("strained"));
        // Nobody reads a number about it.
        assert!(!moody.3[0].contains(|c: char| c.is_ascii_digit()));
    });
}

fn texts_of(notes: &[(String, Note)]) -> Vec<String> {
    notes.iter().map(|(_, note)| note.text.clone()).collect()
}

#[test]
fn every_combination_of_parts_starts_and_an_absent_one_writes_nothing() {
    block(async {
        for bits in 0..8_u8 {
            let parts = Parts {
                rules_and_intervention: bits & 1 != 0,
                self_preference_and_growth: bits & 2 != 0,
                mood_and_closeness: bits & 4 != 0,
            };
            let desk = Desk::new();
            let judge = Script::always(1.0);
            let choice = Settings {
                parts,
                ..settings("ada", Some("p1"))
            };
            let here = Agent::open(&desk, "one", &judge, choice).await;
            here.say("From now on, use commas in totals").await;
            here.say("Call me Bo").await;
            if let Some(persona) = &here.engine.persona {
                let own = persona.tidy(Tidy::Prefer {
                    text: "I like tea".into(),
                });
                assert_eq!(own.await.is_ok(), parts.self_preference_and_growth);
                let felt = persona.tidy(Tidy::Feel {
                    shade: Shade::Glad,
                    strongly: false,
                });
                assert_eq!(felt.await.is_ok(), parts.mood_and_closeness);
            }
            here.engine.after_turn(&Cancel::default()).await.unwrap();
            let notes = here.say("Sum this").await;
            let any = |kinds: &[&str]| kinds.iter().any(|kind| !desk.rows(kind).is_empty());
            let rules = [
                "pieria_correction",
                "pieria_rule",
                "pieria_case",
                "pieria_contact",
            ];
            assert_eq!(any(&rules), parts.rules_and_intervention, "{parts:?}");
            assert_eq!(any(&["lachesis_growth"]), parts.self_preference_and_growth);
            let felt = ["lachesis_shift", "lachesis_address"];
            assert_eq!(any(&felt), parts.mood_and_closeness, "{parts:?}");
            // What is on works, whatever else is off.
            let has = |text: &str| notes.iter().any(|(_, note)| note.text.contains(text));
            assert_eq!(has("use commas"), parts.rules_and_intervention);
            assert_eq!(has("I like tea"), parts.self_preference_and_growth);
            assert_eq!(has("Call the person \"Bo\""), parts.mood_and_closeness);
            if bits == 0 {
                assert_eq!((notes.len(), judge.calls()), (0, 0));
            }
        }
    });
}

#[test]
fn the_same_ledger_and_time_restore_the_same_state_without_a_model() {
    block(async {
        let desk = Desk::new();
        let judge = Script::always(1.0);
        let here = Agent::open(&desk, "one", &judge, settings("ada", None)).await;
        for words in ["Thank you, you are a good friend", "I lost my cat today"] {
            here.say(words).await;
            here.engine.after_turn(&Cancel::default()).await.unwrap();
            desk.clock.pass(7 * HOUR);
        }
        here.say("Please speak casually").await;
        here.tidy(Tidy::Learned {
            text: "I explain too much".into(),
        })
        .await
        .unwrap();
        let persona = here.engine.persona.as_ref().unwrap();
        let now = At(NOON + 20 * HOUR);
        let before = persona.state(now).await.unwrap();
        assert!(before.mood.shade().is_some() && before.register == Some(Register::Casual));

        let silent = Script::new(|q| panic!("no model restores a mood: {}", q.prompt));
        let again = Agent::open(&desk, "two", &silent, settings("ada", None)).await;
        let persona = again.engine.persona.as_ref().unwrap();
        assert_eq!(persona.state(now).await.unwrap(), before);
        assert_eq!(silent.calls(), 0);
        // Time passes in the reading alone, and the ledger holds no total.
        let later = persona.state(At(NOON + 9 * DAY)).await.unwrap();
        assert_eq!(later.mood.shade(), None);
        for row in desk.rows("lachesis_shift") {
            assert!(
                row.contains(r#""decay":1"#) && !row.contains("total"),
                "{row}"
            );
        }
        // Forgetting the message leaves how it felt, and takes its words.
        desk.seat.withdraw_source("one/0").await.unwrap();
        assert_eq!(persona.state(now).await.unwrap(), before);
        assert!(!desk.rows("lachesis_shift").concat().contains("friend"));
    });
}

#[test]
fn an_approved_rule_outlives_the_conversation_that_prompted_it() {
    block(async {
        let desk = Desk::new();
        let away = Script::away();
        let one = Agent::open(&desk, "one", &away, settings("ada", Some("p1"))).await;
        one.rule("Put the total first", Kind::Method).await;
        let two = Agent::open(&desk, "two", &away, settings("ada", Some("p1"))).await;
        let rule = two.rule("Put the total first", Kind::Method).await;
        let habits = two.engine.habits.as_ref().unwrap();
        habits.decide(&rule, Decision::Approve, None).await.unwrap();
        for id in ["one/0", "two/0"] {
            desk.seat.withdraw_source(id).await.unwrap();
        }
        let three = Agent::open(&desk, "three", &away, settings("ada", Some("p1"))).await;
        let notes = texts_of(&three.say("Sum this").await);
        assert!(notes[0].ends_with("Put the total first"), "{notes:?}");
        let habits = three.engine.habits.as_ref().unwrap();
        let listed = habits.list().await.unwrap();
        let view = &listed.rules[0];
        assert_eq!(
            (view.state, view.version, view.kind),
            (State::Approved, Some(1), Kind::Method)
        );
        // A conflict holds it and ends without a new approval.
        habits.decide(&rule, Decision::Suspend, None).await.unwrap();
        assert!(three.say("Sum this").await.is_empty());
        let listed = habits.decide(&rule, Decision::Resume, None).await.unwrap();
        assert_eq!(listed.rules[0].version, Some(1));
        assert_eq!(three.say("Sum this").await.len(), 1);
        habits
            .decide(&rule, Decision::Withdraw, None)
            .await
            .unwrap();
        assert!(three.say("Sum this").await.is_empty());
    });
}

#[test]
fn work_rules_stay_in_their_project_and_tone_stays_with_its_agent() {
    block(async {
        let desk = Desk::new();
        let away = Script::away();
        let coder = |project| settings("coder", Some(project));
        let first = Agent::open(&desk, "one", &away, coder("p1")).await;
        first.say("From now on, use tabs in tables").await;
        first.say("From now on, answer in a casual tone").await;
        let rule = first.rule("Run the linter first", Kind::Method).await;
        let again = Agent::open(&desk, "two", &away, coder("p1")).await;
        again.rule("Run the linter first", Kind::Method).await;
        let habits = again.engine.habits.as_ref().unwrap();
        habits.decide(&rule, Decision::Approve, None).await.unwrap();

        let heard = |notes: &[(String, Note)]| {
            let all = texts_of(notes).join("\n");
            ["use tabs", "casual tone", "linter"].map(|mark| all.contains(mark))
        };
        for (name, settings, expected) in [
            ("three", coder("p1"), [true, true, true]),
            // Another project hears only how to speak.
            ("four", coder("p2"), [false, true, false]),
            // Another agent of the project shares its approved work rule only.
            ("five", settings("friend", Some("p1")), [false, false, true]),
            ("six", settings("friend", Some("p2")), [false, false, false]),
        ] {
            let agent = Agent::open(&desk, name, &away, settings).await;
            assert_eq!(heard(&agent.say("Hello").await), expected, "{name}");
        }
        // Reading elsewhere erased nothing here.
        let last = Agent::open(&desk, "seven", &away, coder("p1")).await;
        assert_eq!(heard(&last.say("Hello").await), [true; 3]);
    });
}

fn taste() -> Taste {
    Taste {
        text: "I like tables with units".into(),
        from: vec![line("old/1"), line("old/2")],
    }
}

#[test]
fn a_recurring_taste_is_asked_about_once_and_a_yes_makes_it_a_rule() {
    block(async {
        for (reply, kept) in [("Yes", true), ("No thanks", false), ("What else?", false)] {
            let desk = Desk::new();
            let away = Script::away();
            let here = Agent::open(&desk, "one", &away, settings("ada", None)).await;
            let habits = here.engine.habits.clone().unwrap();
            habits.offer(&[taste()]).await.unwrap();
            // It opens no conversation, and nothing holds before a yes.
            assert!(here.say("Hello").await.is_empty());
            *here.talk.answered.lock().unwrap() = Some("Hello!".into());
            let notes = texts_of(&here.say("Sum this").await);
            assert!(notes.len() == 1 && notes[0].starts_with("Ask the person once"));
            // A yes to something else is none.
            here.say("Yes").await;
            assert!(!habits.list().await.unwrap().rules[0].applies);

            let asked = "Shall I keep “I like tables with units” as a rule?";
            *here.talk.answered.lock().unwrap() = Some(asked.into());
            here.say(reply).await;
            *here.talk.answered.lock().unwrap() = Some("Done.".into());
            let notes = texts_of(&here.say("Sum that").await);
            assert_eq!(notes.len(), usize::from(kept), "{reply}: {notes:?}");
            assert!(notes.iter().all(|note| !note.starts_with("Ask")));
            // Nobody asks again, also when the taste keeps coming back.
            let more = Taste {
                from: vec![line("old/2"), line("new/3")],
                ..taste()
            };
            habits.offer(&[more]).await.unwrap();
            let notes = texts_of(&here.say("And this").await);
            assert!(
                notes.iter().all(|note| !note.starts_with("Ask")),
                "{notes:?}"
            );
            // The approved rule no longer needs the messages behind it.
            for id in ["old/1", "old/2"] {
                desk.seat.withdraw_source(id).await.unwrap();
            }
            assert_eq!(here.say("Last").await.len(), usize::from(kept));
        }
    });
}

#[test]
fn an_unclear_conflict_is_asked_about_once_and_the_pick_settles_it() {
    block(async {
        for (pick, holds, gone) in [("1", "spaces", "tabs"), ("2", "tabs", "spaces")] {
            let desk = Desk::new();
            let judge = Script::new(|q| {
                let clash = q.prompt.contains("conflict");
                let same = q.prompt.contains("exactly the same thing");
                Ok(Judgment::Noul {
                    yes: if clash && !same { 1.0 } else { 0.0 },
                })
            });
            let one = Agent::open(&desk, "one", &judge, settings("ada", None)).await;
            one.say("From now on, use tabs in lists").await;
            one.rule("Use spaces in lists", Kind::Method).await;
            let two = Agent::open(&desk, "two", &judge, settings("ada", None)).await;
            two.rule("Use spaces in lists", Kind::Method).await;
            *two.talk.answered.lock().unwrap() = Some("Noted.".into());
            two.engine.after_turn(&Cancel::default()).await.unwrap();
            let notes = texts_of(&two.say("List this").await);
            let ask = notes
                .iter()
                .find(|n| n.starts_with("Two requests"))
                .unwrap();
            assert!(ask.contains("1. Use spaces in lists 2. From now on, use tabs in lists"));
            let asked =
                "Which one holds: 1. Use spaces in lists, or 2. From now on, use tabs in lists?";
            *two.talk.answered.lock().unwrap() = Some(asked.into());
            two.say(pick).await;
            *two.talk.answered.lock().unwrap() = Some("Good.".into());
            let notes = texts_of(&two.say("List that").await);
            assert!(notes.iter().all(|n| !n.contains(gone)), "{notes:?}");
            // The pick also holds in a conversation that never heard of either.
            let three = Agent::open(&desk, "three", &judge, settings("ada", None)).await;
            *three.talk.answered.lock().unwrap() = Some("Hello!".into());
            let notes = texts_of(&three.say("List these").await);
            assert!(notes.iter().any(|n| n.contains(holds)), "{pick}: {notes:?}");
            assert!(
                notes
                    .iter()
                    .all(|n| !n.contains(gone) && !n.starts_with("Two"))
            );
        }
    });
}

#[test]
fn a_withdrawn_request_is_known_to_the_memory_engine() {
    block(async {
        let desk = Desk::new();
        let here = Agent::open(&desk, "one", &Script::away(), settings("ada", Some("p1"))).await;
        here.say("From now on, use commas in totals").await;
        let habits = here.engine.habits.as_ref().unwrap();
        assert!(!habits.withdrew(&line("one/0")));
        let rule = habits.list().await.unwrap().rules[0].rule.clone();
        habits
            .decide(&rule, Decision::Withdraw, None)
            .await
            .unwrap();
        assert!(habits.withdrew(&line("one/0")) && !habits.withdrew(&line("one/1")));
        // Asking again brings it back.
        here.say("From now on, use commas in totals").await;
        habits.list().await.unwrap();
        assert!(!habits.withdrew(&line("one/1")));
    });
}

#[test]
fn a_correction_of_address_holds_from_the_very_next_words() {
    block(async {
        let desk = Desk::new();
        let judge = Script::always(1.0);
        let here = Agent::open(&desk, "one", &judge, settings("ada", None)).await;
        let voice = |notes: &[(String, Note)]| from_plug(notes, VOICE, true).join("\n");
        let notes = here.say("반말로 해줘").await;
        assert!(voice(&notes).contains("반말"), "{notes:?}");
        let notes = here.say("존댓말로 해줘").await;
        assert!(voice(&notes).contains("존댓말") && !voice(&notes).contains("반말"));
        assert!(voice(&here.say("나를 준이라고 불러줘").await).contains("Call the person \"준\""));
        // The agent moves only once the person agrees.
        let casual = |agreed| Tidy::Address {
            name: None,
            register: Some(Register::Casual),
            agreed,
        };
        assert!(here.tidy(casual(false)).await.is_err());
        assert!(here.tidy(casual(true)).await.unwrap().contains("반말"));
        let notes = here.say("존댓말 써주세요").await;
        assert!(voice(&notes).contains("존댓말") && voice(&notes).contains("준"));
        // The manner is the same wherever the agent speaks.
        let all = here.engine.voice().await.unwrap();
        for channel in [Channel::Conversation, Channel::Space, Channel::Notification] {
            assert!(all.text(channel).contains("존댓말"));
        }
        // Another agent has its own.
        let other = Agent::open(&desk, "two", &judge, settings("bea", None)).await;
        assert!(voice(&other.say("Hello").await).is_empty());
        here.tidy(Tidy::ClearAddress).await.unwrap();
        assert!(voice(&here.say("Hello").await).is_empty());
    });
}

#[test]
fn a_mood_that_passed_ends_its_note_once() {
    block(async {
        let desk = Desk::new();
        let here = Agent::open(&desk, "one", &Script::away(), settings("ada", None)).await;
        assert!(here.say("Hello").await.is_empty(), "nothing to end");
        let felt = Tidy::Feel {
            shade: Shade::Tense,
            strongly: false,
        };
        here.tidy(felt).await.unwrap();
        let tense = here.say("Hello").await;
        assert!(tense[0].1.text.contains("tense"));
        // The conversation keeps every note it was given.
        here.talk.notes.lock().unwrap().extend(tense);
        here.tidy(Tidy::ClearMood).await.unwrap();
        let usual = here.say("And now?").await;
        assert_eq!(usual.len(), 1);
        assert!(usual[0].1.text.contains("in place of any earlier note"));
        assert!(usual[0].1.text.ends_with("Speak in your usual way."));
        here.talk.notes.lock().unwrap().extend(usual);
        assert!(here.say("Thanks").await.is_empty(), "said twice");
    });
}

#[test]
fn a_closer_way_of_speaking_is_checked_once_or_shifts_by_temper() {
    block(async {
        for (temper, mark) in [
            (Temper::Checks, "check lightly"),
            (Temper::Easygoing, "if it feels natural"),
        ] {
            let desk = Desk::new();
            let choice = Settings {
                temper,
                ..settings("ada", None)
            };
            let here = Agent::open(&desk, "one", &Script::away(), choice).await;
            for _ in 0..6 {
                here.tidy(Tidy::Closeness { warmer: true }).await.unwrap();
                assert!(here.tidy(Tidy::Closeness { warmer: true }).await.is_err());
                desk.clock.pass(DAY);
            }
            let notes = texts_of(&here.say("Hello").await);
            assert!(
                notes[0].contains("Be warm") && notes[0].contains(mark),
                "{notes:?}"
            );
            let notes = texts_of(&here.say("And now?").await);
            assert!(notes[0].contains("Be warm") && !notes[0].contains(mark));
            here.tidy(Tidy::ClearCloseness).await.unwrap();
            assert!(here.say("Hello").await.is_empty());
        }
    });
}

#[test]
fn the_agents_own_tool_shows_work_its_preferences_and_no_mood() {
    block(async {
        let desk = Desk::new();
        let judge = Script::always(0.0);
        let here = Agent::open(&desk, "one", &judge, settings("ada", None)).await;
        let feel = || Tidy::Feel {
            shade: Shade::Tense,
            strongly: true,
        };
        let persona = here.engine.persona.clone().unwrap();
        // A change still counts, and only its answer leaves the mood out.
        let told = persona.tidy_at_work(feel()).await.unwrap();
        assert!(!told.contains("You feel"), "{told}");
        here.tidy(Tidy::Closeness { warmer: false }).await.unwrap();
        let text = "I like small functions".to_owned();
        here.tidy(Tidy::Prefer { text: text.clone() })
            .await
            .unwrap();
        let talk = here.tidy(Tidy::Show).await.unwrap();
        assert!(
            talk.contains("You feel clearly tense.") && talk.contains(&text),
            "{talk}"
        );
        let work = persona.tidy_at_work(Tidy::Show).await.unwrap();
        assert!(work.starts_with("You like (item ") && work.ends_with(&text));
        assert_eq!(work.lines().count(), 1, "{work}");
    });
}

#[test]
fn own_preferences_help_work_and_can_be_dropped() {
    block(async {
        let desk = Desk::new();
        let here = Agent::open(&desk, "one", &Script::away(), settings("ada", None)).await;
        let told = here
            .tidy(Tidy::Prefer {
                text: "I like plain words".into(),
            })
            .await
            .unwrap();
        let working = here.notes("Sum this", false).await;
        assert_eq!(working[0].0, SELF);
        let item = told.split("(item ").nth(1).unwrap();
        let item = item.split(')').next().unwrap().parse().unwrap();
        here.tidy(Tidy::Drop { item }).await.unwrap();
        assert!(here.notes("Sum this", false).await.is_empty());
        assert!(here.tidy(Tidy::Drop { item }).await.is_err());
    });
}

/// Run the room until it has rested past `until`, and return what it showed.
async fn shown(desk: &Desk, agent: &Agent, until: u64) -> Vec<Notice> {
    use psys_behavior::host::Host;
    let room = agent.engine.room.as_ref().unwrap();
    let (seen, stop) = (Mutex::new(vec![]), Cancel::default());
    {
        let mut run = std::pin::pin!(room.run(&stop, |notice| {
            seen.lock().unwrap().push(notice);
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
fn a_spoken_promise_is_booked_once_and_kept_whatever_the_mood_for_contact() {
    block(async {
        for (then, comes) in [
            (None, true),
            (Some("Stop messaging me"), true),
            (Some("Cancel that"), false),
            (Some("알림 취소해줘"), false),
            // Another "cancel" in ordinary work leaves it.
            (Some("How do I cancel that order?"), true),
        ] {
            let desk = Desk::new();
            let here = Agent::open(&desk, "one", &Script::away(), settings("ada", None)).await;
            let room = here.engine.room.as_ref().unwrap();
            let answer = "Sure! I'll remind you in 20 minutes.";
            let from = [line("one/answer"), line("one/0")];
            let keep = || room.keep_word((answer, At(NOON)), "Remind me about the tea", &from);
            assert_eq!(keep().await.unwrap(), 1);
            assert_eq!(
                keep().await.unwrap(),
                0,
                "one promise, however often it is read"
            );
            *here.talk.answered.lock().unwrap() = Some(answer.into());
            if let Some(words) = then {
                room.heard(words).await.unwrap();
                assert_eq!(keep().await.unwrap(), 0, "a cancelled one stays cancelled");
            }
            assert_eq!(room.view().await.unwrap().promised, u64::from(comes));
            let seen = shown(&desk, &here, NOON + HOUR).await;
            assert_eq!(seen.len(), usize::from(comes), "{then:?}: {seen:?}");
            for notice in seen {
                let Notice::Report(Promised {
                    text,
                    notify,
                    due_ms,
                    ..
                }) = notice
                else {
                    panic!("{notice:?}")
                };
                assert!(notify && due_ms == NOON + 20 * MINUTE);
                assert!(text.contains("remind you") && text.contains("about the tea"));
            }
        }
    });
}

#[test]
fn promised_work_is_handed_over_as_work_and_its_end_is_told_once() {
    block(async {
        for (outcome, later) in [
            // The conversation holds the turn itself.
            (Outcome::Arrived, None),
            (Outcome::Unsure, Some("nobody can tell how far it came")),
        ] {
            let desk = Desk::new();
            let here = Agent::open(&desk, "one", &Script::away(), settings("ada", None)).await;
            let room = here.engine.room.as_ref().unwrap();
            let answer = "1분 뒤에 빌드 결과를 확인해서 알려드리겠습니다.";
            let from = [line("one/answer"), line("one/0")];
            let said = (answer, At(NOON));
            assert_eq!(room.keep_word(said, "빌드 봐줘", &from).await.unwrap(), 1);
            let promise = room.promised().await.unwrap().remove(0);
            assert_eq!(promise.kind, promise::Kind::Action);
            let owed = async || {
                let notes = here.notes("Hello", true).await;
                let owed = notes.into_iter().filter(|(plug, _)| plug == NOTE);
                owed.map(|(_, note)| note.text).collect::<Vec<_>>()
            };
            assert!(owed().await[0].contains("a turn for it starts by itself"));

            // The turn reads that the work is due, and only that turn does.
            let begun = room.begin(&promise.promise).await.unwrap().unwrap();
            assert_eq!(begun, promise);
            let due = owed().await;
            assert!(
                due[0].contains("due now") && due[0].contains(answer.trim_end_matches('.')),
                "{due:?}"
            );
            room.rest();
            assert!(!owed().await[0].contains("due now"));

            let name = &promise.promise;
            room.reported(name, Some("one"), outcome).await.unwrap();
            assert_eq!(room.begin(name).await.unwrap(), None);
            let told = owed().await;
            assert_eq!(told.len(), usize::from(later.is_some()), "{told:?}");
            assert!(
                later.is_none_or(|later| told[0].contains(later)),
                "{told:?}"
            );
        }
        // Work that was called off never begins.
        let desk = Desk::new();
        let here = Agent::open(&desk, "one", &Script::away(), settings("ada", None)).await;
        let room = here.engine.room.as_ref().unwrap();
        let said = (
            "I'll check the build and report back in 20 minutes.",
            At(NOON),
        );
        room.keep_word(said, "", &[line("one/answer")])
            .await
            .unwrap();
        let name = room.promised().await.unwrap().remove(0).promise;
        *here.talk.answered.lock().unwrap() = Some(said.0.into());
        room.heard("Cancel that").await.unwrap();
        assert_eq!(room.begin(&name).await.unwrap(), None);
        assert!(shown(&desk, &here, NOON + HOUR).await.is_empty());
    });
}

#[test]
fn calling_off_a_promise_takes_the_one_of_this_conversation() {
    block(async {
        for words in ["Cancel that", "Cancel the reminder"] {
            let desk = Desk::new();
            let script = Script::away();
            let one = Agent::open(&desk, "one", &script, settings("ada", None)).await;
            let two = Agent::open(&desk, "two", &script, settings("ada", None)).await;
            let answer = "I'll remind you in 20 minutes.";
            for (agent, source, said) in [
                (&one, "one/answer", NOON),
                (&two, "two/answer", NOON + 5 * MINUTE),
            ] {
                let room = agent.engine.room.as_ref().unwrap();
                let from = [line(source)];
                let booked = room.keep_word((answer, At(said)), "", &from).await;
                assert_eq!(booked.unwrap(), 1);
                *agent.talk.answered.lock().unwrap() = Some(answer.into());
            }
            let room = one.engine.room.as_ref().unwrap();
            room.heard(words).await.unwrap();
            if words == "Cancel that" {
                // Its own is gone, so there is nothing left to mean.
                room.heard(words).await.unwrap();
            }
            let seen = shown(&desk, &two, NOON + HOUR).await;
            let due = NOON + 25 * MINUTE;
            assert!(
                matches!(&*seen, [Notice::Report(Promised { due_ms, .. })] if *due_ms == due),
                "{words}: {seen:?}"
            );
        }
    });
}

#[test]
fn a_direct_schedule_and_a_forgotten_promise_each_keep_their_own_rule() {
    block(async {
        let desk = Desk::new();
        let here = Agent::open(&desk, "one", &Script::away(), settings("ada", None)).await;
        let room = here.engine.room.as_ref().unwrap();
        room.heard("Stop messaging me").await.unwrap();
        room.promise("direct", NOON + 10 * MINUTE, "Tea")
            .await
            .unwrap();
        let from = [line("one/answer")];
        let said = ("I'll remind you in 30 minutes.", At(NOON));
        room.keep_word(said, "", &from).await.unwrap();
        // Forgetting the conversation takes the promise made in it.
        desk.seat.withdraw_source("one/answer").await.unwrap();
        let seen = shown(&desk, &here, NOON + HOUR).await;
        assert!(
            matches!(&*seen, [Notice::Report(Promised { promise, .. })] if promise == "direct")
        );
        assert!(room.cancel("direct").await.is_err());
    });
}

#[test]
fn a_yes_to_another_question_or_in_another_window_approves_nothing() {
    block(async {
        let desk = Desk::new();
        let one = Agent::open(&desk, "one", &Script::away(), settings("ada", None)).await;
        let habits = one.engine.habits.clone().unwrap();
        habits.offer(&[taste()]).await.unwrap();
        *one.talk.answered.lock().unwrap() = Some("Hello!".into());
        assert_eq!(one.say("Sum this").await.len(), 1);
        // A worker has nobody to ask, so it gets the rule and not the question.
        assert_eq!(one.engine.rules().await.unwrap().notes().len(), 1);
        assert!(one.engine.held().await.unwrap().notes().is_empty());
        // The question belongs to this conversation. No other one asks too.
        let two = Agent::open(&desk, "two", &Script::away(), settings("ada", None)).await;
        *two.talk.answered.lock().unwrap() = Some("Hello!".into());
        assert!(two.say("Sum that").await.is_empty());
        let asked = "Shall I make \"I like tables with units.\" a standing rule?";
        *two.talk.answered.lock().unwrap() = Some(asked.into());
        two.say("Yes").await;
        let other = "You said I like tables with units. Shall I send the report?";
        *one.talk.answered.lock().unwrap() = Some(other.into());
        one.say("Yes").await;
        assert!(
            habits
                .list()
                .await
                .unwrap()
                .rules
                .iter()
                .all(|r| !r.applies)
        );
        *one.talk.answered.lock().unwrap() = Some(asked.into());
        one.say("Yes").await;
        let rules = habits.list().await.unwrap().rules;
        assert!(rules[0].applies);
        let held = one.engine.held().await.unwrap();
        assert!(held.notes()[0].text.contains("I like tables with units"));
        // Withdrawing the rule also keeps the taste behind it out of recall.
        assert!(!habits.withdrew(&line("old/1")));
        habits
            .decide(&rules[0].rule, Decision::Withdraw, None)
            .await
            .unwrap();
        assert!(habits.withdrew(&line("old/1")) && habits.withdrew(&line("old/2")));
        // Another window knows it as soon as it looks again.
        let stale = two.engine.habits.as_ref().unwrap();
        stale.refresh().await.unwrap();
        assert!(stale.withdrew(&line("old/1")));
    });
}

#[test]
fn a_declined_taste_stays_a_memory() {
    block(async {
        let desk = Desk::new();
        let here = Agent::open(&desk, "one", &Script::away(), settings("ada", None)).await;
        let habits = here.engine.habits.clone().unwrap();
        habits.offer(&[taste()]).await.unwrap();
        *here.talk.answered.lock().unwrap() = Some("Hello!".into());
        here.say("Sum this").await;
        let asked = "Should I keep this as a rule? \"I like tables with units\"";
        *here.talk.answered.lock().unwrap() = Some(asked.into());
        here.say("No thanks").await;
        assert!(habits.list().await.unwrap().rules.is_empty());
        assert!(!habits.withdrew(&line("old/1")));
    });
}

#[test]
fn a_name_leaves_with_its_message_and_with_its_withdrawn_rule() {
    block(async {
        let voice = |notes: &[(String, Note)]| from_plug(notes, VOICE, true).join("\n");
        // A later request about formality never keeps the name alive.
        let desk = Desk::new();
        let here = Agent::open(&desk, "one", &Script::away(), settings("ada", None)).await;
        here.say("Call me Jo").await;
        let notes = here.say("Speak politely").await;
        assert!(voice(&notes).contains("Jo") && voice(&notes).contains("politely"));
        desk.seat.withdraw_source("one/0").await.unwrap();
        let notes = here.say("Hello").await;
        assert!(!voice(&notes).contains("Jo") && voice(&notes).contains("politely"));

        let desk = Desk::new();
        let here = Agent::open(&desk, "one", &Script::away(), settings("ada", None)).await;
        assert!(voice(&here.say("From now on, call me Jo").await).contains("Jo"));
        let habits = here.engine.habits.as_ref().unwrap();
        let rule = habits.list().await.unwrap().rules[0].rule.clone();
        habits
            .decide(&rule, Decision::Withdraw, None)
            .await
            .unwrap();
        let again = Agent::open(&desk, "two", &Script::away(), settings("ada", None)).await;
        assert!(!voice(&again.say("Hello").await).contains("Jo"));
    });
}

#[test]
fn only_the_lasting_sentence_becomes_a_rule() {
    block(async {
        let desk = Desk::new();
        let one = Agent::open(&desk, "one", &Script::away(), settings("ada", Some("p1"))).await;
        one.say("From now on, answer in a casual tone. Deploy Orion to staging.")
            .await;
        let two = Agent::open(&desk, "two", &Script::away(), settings("ada", Some("p2"))).await;
        let notes = texts_of(&two.say("Hello").await).join("\n");
        assert!(
            notes.contains("casual tone") && !notes.contains("Orion"),
            "{notes}"
        );
    });
}

#[test]
fn a_forgotten_message_gives_an_approval_no_words() {
    block(async {
        let desk = Desk::new();
        let one = Agent::open(&desk, "one", &Script::away(), settings("ada", None)).await;
        let rule = one.rule("Use tabs in lists", Kind::Method).await;
        let two = Agent::open(&desk, "two", &Script::away(), settings("ada", None)).await;
        two.rule("Use tabs in lists", Kind::Method).await;
        desk.seat.withdraw_source("two/0").await.unwrap();
        let habits = one.engine.habits.as_ref().unwrap();
        assert!(habits.decide(&rule, Decision::Approve, None).await.is_err());
    });
}

#[test]
fn agents_of_one_owner_keep_their_own_promises() {
    block(async {
        let desk = Desk::new();
        let one = Agent::open(&desk, "one", &Script::away(), settings("ada", None)).await;
        let two = Agent::open(&desk, "two", &Script::away(), settings("bea", None)).await;
        let room = |agent: &Agent| agent.engine.room.clone().unwrap();
        let tea = ("I'll remind you in 20 minutes.", At(NOON));
        let keep = |agent: &Agent, said, asked: &'static str, id: &str| {
            let (room, from) = (room(agent), [line(id)]);
            async move { room.keep_word(said, asked, &from).await.unwrap() }
        };
        assert_eq!(keep(&one, tea, "Remind me about the tea", "one/a").await, 1);
        room(&two).heard("Cancel the reminder").await.unwrap();
        assert_eq!(room(&one).view().await.unwrap().promised, 1);
        // Saying it again is the same promise. Another matter is not.
        assert_eq!(keep(&one, tea, "Don't forget", "one/b").await, 0);
        let more = Agent::open(&desk, "more", &Script::away(), settings("ada", None)).await;
        let asked = "Remind me to call the dentist";
        assert_eq!(keep(&more, tea, asked, "more/a").await, 1);
        room(&one).heard("Cancel the reminder").await.unwrap();
        assert_eq!(room(&one).view().await.unwrap().promised, 1);
    });
}

/// Write one row as an earlier version did.
async fn saved(desk: &Desk, stream: &str, kind: &str, body: &str, from: Option<&str>) {
    let owner = Owner::new("desk", "sam", stream).unwrap();
    let key = format!("old/{}", desk.seat.count());
    let step = Step {
        engine: psys_behavior::ENGINE.into(),
        owner,
        key: StepKey(key),
        basis: vec![],
        seen: None,
    };
    let Claimed::Yours(claim) = desk.seat.claim(step, At(NOON), 1, 1).await.unwrap() else {
        panic!("claimed")
    };
    let row = Proposal {
        kind: kind.into(),
        at: At(NOON),
        body: Json(body.into()),
        made_from: from.map(line).into_iter().collect(),
    };
    let done = desk.seat.commit(claim, vec![row]).await.unwrap();
    assert!(matches!(done, Committed::Written(_)), "{done:?}");
}

/// The view of one stream, as every store holds it.
async fn view(desk: &Desk, scope: Scope<'_>) -> (MemoryProjection, Owner) {
    let owner = scope.owner("desk", "sam").unwrap();
    let store = MemoryProjection::new(EngineId::Lachesis);
    sync(desk.seat.as_ref(), &store, &owner).await.unwrap();
    (store, owner)
}

const ADA: Scope<'_> = Scope::Conversation { agent: "ada" };
const SAM: Scope<'_> = Scope::Relation {
    observer: "ada",
    target: "sam",
};

#[test]
fn what_an_earlier_version_saved_goes_on_and_new_rows_take_the_canonical_form() {
    block(async {
        let desk = Desk::new();
        let heart = "persona/ada";
        for (stream, kind, body, from) in [
            (
                heart,
                "pieria_mood",
                r#"{"shade":"low","steps":1,"decay":1}"#,
                None,
            ),
            (
                heart,
                "pieria_closeness",
                r#"{"toward":"sam","steps":3,"decay":1}"#,
                None,
            ),
            (
                heart,
                "pieria_closeness",
                r#"{"toward":"kim","steps":-3,"decay":1}"#,
                None,
            ),
            (
                heart,
                "pieria_address",
                r#"{"toward":"sam","name":"Bo","asked":true}"#,
                Some("old/name"),
            ),
            (
                heart,
                "pieria_address",
                r#"{"toward":"kim","name":"Mr Kim","asked":true}"#,
                None,
            ),
            (
                heart,
                "pieria_own",
                r#"{"kind":"preference","text":"I like tea"}"#,
                None,
            ),
            (
                "project/p1",
                "pieria_rule",
                r#"{"rule":"aaaa0001","recipient":"sam","standing":"approved","words":{"task":"conversation","home":"sam","kind":"method","text":"Put the total first","version":1,"project":"p1"}}"#,
                None,
            ),
        ] {
            saved(&desk, stream, kind, body, from).await;
        }
        let here = Agent::open(&desk, "one", &Script::away(), settings("ada", Some("p1"))).await;
        let notes = texts_of(&here.say("Sum this").await).join("\n");
        for mark in [
            "a little low",
            "know each other well",
            "\"Bo\"",
            "I like tea",
            "total first",
        ] {
            assert!(notes.contains(mark), "{mark}: {notes}");
        }
        assert!(!notes.contains("Kim"));

        // Each change joins the old sum.
        desk.clock.pass(7 * HOUR);
        here.tidy(Tidy::Feel {
            shade: Shade::Low,
            strongly: false,
        })
        .await
        .unwrap();
        here.tidy(Tidy::Closeness { warmer: true }).await.unwrap();
        here.say("Please speak casually").await;
        here.tidy(Tidy::Learned {
            text: "I explain too much".into(),
        })
        .await
        .unwrap();
        let habits = here.engine.habits.as_ref().unwrap();
        habits
            .decide("aaaa0001", Decision::Suspend, None)
            .await
            .unwrap();
        let persona = here.engine.persona.as_ref().unwrap();
        let now = At(NOON + 7 * HOUR);
        let state = persona.state(now).await.unwrap();
        assert_eq!(state.mood.shade(), Some((Shade::Low, true)));

        // The views say the same as the engine, for old and new rows alike.
        let (own, ada) = view(&desk, ADA).await;
        assert_eq!(projection::mood(&own, &ada, now).await.unwrap(), state.mood);
        let grown = projection::persona(&own, &ada).await.unwrap();
        let grown: Vec<_> = grown.into_values().collect();
        assert_eq!(grown, ["I explain too much", "I like tea"]);
        let (near, sam) = view(&desk, SAM).await;
        let closeness = projection::closeness(&near, &sam, now).await.unwrap();
        assert_eq!(closeness, state.closeness);
        let address = projection::address(&near, &sam).await.unwrap();
        assert_eq!(
            (address.name, address.register),
            (state.name, state.register)
        );
        let project = Scope::Project { project: "p1" };
        let (rules, p1) = view(&desk, project).await;
        assert!(projection::rules(&rules, &p1).await.unwrap().is_empty());
        habits
            .decide("aaaa0001", Decision::Resume, None)
            .await
            .unwrap();
        let (rules, p1) = view(&desk, project).await;
        let standing = projection::rules(&rules, &p1).await.unwrap();
        assert_eq!(standing[0].1.text.as_deref(), Some("Put the total first"));

        // Nothing new is written in the old form or into the old streams.
        for kind in [
            "pieria_mood",
            "pieria_closeness",
            "pieria_address",
            "pieria_own",
        ] {
            let old = desk.seat.streams(kind);
            assert!(old.iter().all(|stream| stream == heart), "{kind}: {old:?}");
        }
        assert_eq!(desk.seat.streams("lachesis_rule"), ["@project:p1"]);

        // A forgotten message takes its name along, whichever form it has.
        desk.seat.withdraw_source("old/name").await.unwrap();
        assert_eq!(persona.state(now).await.unwrap().name, None);
        let (near, sam) = view(&desk, SAM).await;
        assert_eq!(projection::address(&near, &sam).await.unwrap().name, None);

        // Both ends of a rule reach the view.
        habits
            .decide("aaaa0001", Decision::Withdraw, None)
            .await
            .unwrap();
        let (rules, p1) = view(&desk, project).await;
        assert!(projection::rules(&rules, &p1).await.unwrap().is_empty());
        assert!(
            !texts_of(&here.say("Sum this").await)
                .concat()
                .contains("total first")
        );
    });
}

#[test]
fn a_mood_saved_by_a_newer_version_is_never_guessed() {
    block(async {
        let desk = Desk::new();
        let body = r#"{"shade":"low","steps":1,"decay":2}"#;
        saved(&desk, "persona/ada", "pieria_mood", body, None).await;
        let core = Core {
            store: desk.store(),
            host: desk.host(),
            talk: Arc::new(Talk::default()),
            judges: Arc::new(Script::away()),
            key: session("one"),
            origin: None,
        };
        let engine = Lachesis::new(core, settings("ada", None));
        let refused = engine.open().await.unwrap_err();
        assert!(refused.contains("newer version"), "{refused}");
    });
}

#[test]
fn a_space_meets_the_same_agent_that_talks_with_the_person() {
    use psys_behavior::people::{People, Person};
    use psys_outlets::conduct;
    let desk = Desk::new();
    let agents = ["mara".to_owned(), "ivo".to_owned(), "lena".to_owned()];
    block(async {
        let agent = Agent::open(&desk, "one", &Script::away(), settings("mara", None)).await;
        let persona = agent.engine.persona.clone().unwrap();
        let strongly = Tidy::Feel {
            shade: Shade::Glad,
            strongly: true,
        };
        persona.tidy(strongly).await.unwrap();
        let text = "I like short answers".into();
        persona.tidy(Tidy::Prefer { text }).await.unwrap();

        let start = |personality: &str, toward: &[(&str, &str)]| Person {
            initial: conduct::Initial {
                personality: personality.into(),
                tone: "Dry.".into(),
                ..Default::default()
            },
            toward: (toward.iter())
                .map(|(other, text)| ((*other).into(), (*text).into()))
                .collect(),
        };
        let on = conduct::Parts {
            rules: false,
            growth: true,
            feelings: true,
        };
        let people = |parts| {
            let starts = [
                ("mara".into(), start("Keeps books.", &[("ivo", "A rival.")])),
                ("ivo".into(), start("Repairs clocks.", &[])),
            ];
            People::new(
                desk.store(),
                desk.host(),
                Arc::new(MemoryProjection::new(EngineId::Lachesis)),
                Owner::new("desk", "sam", "mara").unwrap(),
                parts,
                starts.into(),
            )
        };
        let all = people(on);
        let present = all.present(&agents).await.unwrap();
        let [mara, ivo] = &present[..] else {
            panic!("{present:?}")
        };
        assert!(mara.perspective.starts_with("Keeps books."));
        assert!(mara.perspective.contains("I like short answers"));
        assert!(!mara.sources.is_empty() && mara.feelings.is_empty());
        // The outlet of every other place, with the mood she brings along.
        let voice =
            |own: &str| format!("You are speaking in a space that you share with others.\n{own}");
        assert_eq!(mara.tone, voice("Dry. You feel clearly glad."));
        assert_eq!(mara.toward["ivo"].closeness.as_deref(), Some("A rival."));
        // Her good day is not his.
        assert_eq!(ivo.tone, voice("Dry."));
        assert!(ivo.toward.is_empty());

        // How they spoke holds in one direction, toward one person, and once for each scene.
        let scene = |n: u64| line(&format!("scene/{n}"));
        let before = desk.seat.count();
        for _ in 0..2 {
            let told = all.spoke(&scene(1), "mara", "ivo", "Teasing.").await;
            told.unwrap();
        }
        assert_eq!(desk.seat.count(), before + 1);
        let of = async |from: usize, to: &str| {
            let all = people(on).present(&agents).await.unwrap();
            let stance = all[from].toward.get(to).cloned();
            stance.and_then(|stance| stance.spoke)
        };
        assert_eq!(of(0, "ivo").await.as_deref(), Some("Teasing."));
        assert_eq!(of(1, "mara").await, None);
        assert_eq!(of(0, "lena").await, None);

        // A forgotten scene takes its way along, and the one before it holds again.
        let told = all.spoke(&scene(2), "mara", "ivo", "By nickname.").await;
        told.unwrap();
        assert_eq!(of(0, "ivo").await.as_deref(), Some("By nickname."));
        desk.seat.withdraw_source("scene/2").await.unwrap();
        assert_eq!(of(0, "ivo").await.as_deref(), Some("Teasing."));

        // With its part off nobody feels, and nothing is written.
        let off = people(conduct::Parts::default());
        let before = desk.seat.count();
        let told = off.spoke(&scene(3), "mara", "ivo", "Coldly.").await;
        told.unwrap();
        assert_eq!(desk.seat.count(), before);
        let plain = off.present(&agents).await.unwrap();
        assert_eq!(
            (&plain[0].perspective, &plain[0].tone),
            (&"Keeps books.".to_owned(), &voice("Dry."))
        );
        assert_eq!(plain[0].toward["ivo"].spoke, None);
    });
}

#[test]
fn a_talk_among_agents_changes_mood_closeness_and_rarely_who_they_are() {
    use psys_behavior::people::{Lived, People};
    use psys_outlets::{conduct, judgment::*};
    block(async {
        let desk = Desk::new();
        let agents = ["mara".to_owned(), "ivo".to_owned()];
        // It was good for both. Mara learned what she likes, and nothing excuses late work.
        let judge = Script::new(|q| {
            let yes = ["gladden", "closer to", "a taste"];
            let yes = yes.iter().any(|word| q.prompt.contains(word)) && !q.prompt.contains("late");
            Ok(Judgment::Noul {
                yes: f32::from(u8::from(yes)),
            })
        });
        let people = |parts, judge: &Script| {
            let views = Arc::new(MemoryProjection::new(EngineId::Lachesis));
            let home = Owner::new("desk", "sam", "mara").unwrap();
            let all = People::new(desk.store(), desk.host(), views, home, parts, [].into());
            all.with_judges(Arc::new(judge.clone()))
        };
        let on = conduct::Parts {
            rules: false,
            growth: true,
            feelings: true,
        };
        let all = people(on, &judge);
        let cancel = Cancel::default();
        let live = async |all: &People, n: u64, took: &str| {
            let scene = line(&format!("scene/{n}"));
            let took = [("mara".to_owned(), took.to_owned())];
            let lived = Lived {
                scene: &scene,
                agents: &agents,
                what: "They mended a clock together.",
                took: &took,
            };
            all.lived(lived, &cancel).await.unwrap();
        };
        // Nobody to judge, or a part that is off, leaves everyone as they are.
        live(&people(on, &Script::away()), 1, "I like old clocks.").await;
        live(
            &people(conduct::Parts::default(), &judge),
            1,
            "I like old clocks.",
        )
        .await;
        assert!(desk.rows("lachesis_shift").is_empty());
        // Told twice, it counts once.
        live(&all, 1, "I like old clocks.").await;
        live(&all, 1, "I like old clocks.").await;
        assert_eq!(
            desk.rows("lachesis_shift").len(),
            4,
            "a mood and a step each"
        );
        assert_eq!(desk.rows("lachesis_growth").len(), 1);
        // Neither closeness nor character jumps with a second talk on the same day.
        live(&all, 2, "I like rain.").await;
        assert_eq!(desk.rows("lachesis_shift").len(), 6, "moods alone");
        assert_eq!(desk.rows("lachesis_growth").len(), 1);
        desk.clock.pass(2 * DAY);
        live(&all, 3, "I need not mind when work is late.").await;
        assert_eq!(desk.rows("lachesis_growth").len(), 1);

        // She is the same one in conversation, and her taste outlives the mood.
        let agent = Agent::open(&desk, "one", &Script::away(), settings("mara", None)).await;
        let persona = agent.engine.persona.clone().unwrap();
        desk.clock.pass(30 * DAY);
        assert!(
            persona.rules().await.unwrap().notes()[0]
                .text
                .contains("old clocks")
        );
        // Closeness grew toward each other and not toward the person.
        let state = persona.state(At(NOON)).await.unwrap();
        assert_eq!(format!("{:?}", state.closeness), "Closeness(New)");
        // The scene is Clotho's. It is named as what led to this, and never as the original, so
        // what she became stands like the event does.
        desk.seat.withdraw_source("scene/1").await.unwrap();
        for kind in ["lachesis_growth", "lachesis_shift"] {
            assert!(desk.rows(kind)[0].contains("scene/1"), "{kind}");
        }
    });
}

#[test]
fn colleagues_who_grew_close_sound_it_at_work_without_saying_why() {
    use psys_behavior::people::{Lived, People};
    use psys_outlets::{conduct, judgment::*};
    block(async {
        let desk = Desk::new();
        let agents = ["mara".to_owned(), "ivo".to_owned()];
        let judge = Script::new(|q| {
            let yes = q.prompt.contains("closer to") && q.prompt.contains("\"mara\" clearly");
            Ok(Judgment::Noul {
                yes: f32::from(u8::from(yes)),
            })
        });
        let views = Arc::new(MemoryProjection::new(EngineId::Lachesis));
        let home = Owner::new("desk", "sam", "mara").unwrap();
        let on = conduct::Parts {
            rules: false,
            growth: true,
            feelings: true,
        };
        let people = People::new(desk.store(), desk.host(), views, home, on, [].into());
        let people = people.with_judges(Arc::new(judge));
        let at_work = async || {
            let all = people.present(&agents).await.unwrap();
            let of = |from: &str, to: &str| {
                let one = all.iter().find(|one| one.agent == from)?;
                one.toward.get(to)?.at_work.clone()
            };
            (of("mara", "ivo"), of("ivo", "mara"))
        };
        assert_eq!(at_work().await, (None, None));
        let mut talks = 0;
        while at_work().await.0.is_none() {
            talks += 1;
            assert!(talks < 50, "they never grew familiar");
            let scene = line(&format!("scene/{talks}"));
            let lived = Lived {
                scene: &scene,
                agents: &agents,
                what: "They hid the baker's hat.",
                took: &[],
            };
            people.lived(lived, &Cancel::default()).await.unwrap();
            desk.clock.pass(7 * 60 * MINUTE);
        }
        assert!(talks > 1, "one talk makes nobody familiar");
        let (mara, ivo) = at_work().await;
        assert!(!mara.unwrap().contains("hat"));
        assert_eq!(ivo, None, "only she feels so");
    });
}

#[test]
fn a_feeling_that_was_half_written_is_finished_once() {
    block(async {
        let desk = Desk::new();
        let judge = Script::always(1.0);
        let here = Agent::open(&desk, "one", &judge, settings("ada", None)).await;
        let cancel = Cancel::default();
        let persona = here.engine.persona.as_ref().unwrap();
        let message = here.talk.say("one/0", "You are wonderful");
        desk.seat.fail(Some("ada"));
        assert!(persona.after_turn(&cancel).await.is_err());
        desk.seat.fail(None);
        assert_eq!(desk.rows("lachesis_shift").len(), 1, "closeness alone");
        // Forgetting the message leaves how it felt, also what is still to be written.
        desk.seat.withdraw_source(&message.id).await.unwrap();
        let asked = judge.calls();
        desk.clock.pass(2 * DAY);
        for _ in 0..2 {
            // Each opening is a process that weighed nothing yet.
            let again = Agent::open(&desk, "one", &judge, settings("ada", None)).await;
            again.talk.say("one/0", "You are wonderful");
            let persona = again.engine.persona.as_ref().unwrap();
            persona.after_turn(&cancel).await.unwrap();
            assert_eq!(desk.rows("lachesis_shift").len(), 5, "four moods more");
            // It was felt two days ago and has passed since.
            let state = persona.state(At(NOON + 2 * DAY)).await.unwrap();
            assert_eq!(state.mood.shade(), None);
        }
        assert_eq!(judge.calls(), asked, "nobody is asked twice");
        here.tidy(Tidy::ClearMood).await.unwrap();
        let again = Agent::open(&desk, "one", &judge, settings("ada", None)).await;
        again.talk.say("one/0", "You are wonderful");
        let persona = again.engine.persona.as_ref().unwrap();
        persona.after_turn(&cancel).await.unwrap();
        assert_eq!(
            desk.rows("lachesis_shift").len(),
            1,
            "a cleared mood stays away"
        );
    });
}

#[test]
fn a_judge_reads_a_yes_that_no_fixed_rule_knows() {
    block(async {
        for (option, applies) in [(0, true), (1, false), (2, false)] {
            let desk = Desk::new();
            let judge = Script::new(move |q| {
                Ok(match &q.primitive {
                    _ if q.prompt.contains(AGREES) => pick(option),
                    Primitive::Choice { .. } => pick(2),
                    _ => Judgment::Noul { yes: 0.0 },
                })
            });
            let here = Agent::open(&desk, "one", &judge, settings("ada", None)).await;
            let habits = here.engine.habits.clone().unwrap();
            habits.offer(&[taste()]).await.unwrap();
            *here.talk.answered.lock().unwrap() = Some("Hello!".into());
            here.say("Sum this").await;
            let asked = "Shall I keep “I like tables with units” as a rule?";
            *here.talk.answered.lock().unwrap() = Some(asked.into());
            here.say("그거 마음에 드네, 쭉 그렇게 가자").await;
            assert!(!habits.list().await.unwrap().rules[0].applies);
            here.engine.after_turn(&Cancel::default()).await.unwrap();
            let rules = habits.list().await.unwrap().rules;
            assert_eq!(rules.iter().any(|rule| rule.applies), applies, "{option}");
        }
    });
}

#[test]
fn a_judge_recognizes_a_promise_and_a_cancellation_in_other_words() {
    block(async {
        let desk = Desk::new();
        let judge = Script::new(|q| {
            let yes = q.prompt.contains("다시 볼게요") && !q.prompt.contains("call this promise")
                || q.prompt.contains("call this promise") && q.prompt.contains("그 얘긴 없던 걸로");
            Ok(match &q.primitive {
                Primitive::Choice { .. } => pick(2),
                _ => Judgment::Noul {
                    yes: f32::from(u8::from(yes)),
                },
            })
        });
        let here = Agent::open(&desk, "one", &judge, settings("ada", None)).await;
        let room = here.engine.room.as_ref().unwrap();
        let open = || async { room.view().await.unwrap().promised };
        let keep = |answer: &'static str, id: &'static str| async move {
            let from = [line(id)];
            let booked = room.keep_word((answer, At(NOON)), "빌드 봐줘", &from).await;
            booked.unwrap()
        };
        // What came before a promise cannot call it off.
        room.heard("그 얘긴 없던 걸로").await.unwrap();
        // A fixed rule takes none of these. The judge takes the one promise.
        assert_eq!(keep("5분 뒤에 다시 볼게요.", "one/a").await, 0);
        assert_eq!(keep("기차는 20분 뒤에 떠나요.", "one/b").await, 0);
        assert!(here.engine.after_turn(&Cancel::default()).await.unwrap());
        assert_eq!(open().await, 1);
        // The same answer, read again, asks nobody and books nothing.
        let asked = judge.calls();
        assert_eq!(keep("5분 뒤에 다시 볼게요.", "one/a").await, 0);
        assert!(!here.engine.after_turn(&Cancel::default()).await.unwrap());
        assert_eq!(judge.calls(), asked);

        for (words, left) in [("테스트도 돌려줘", 1), ("그 얘긴 없던 걸로", 0)] {
            room.heard(words).await.unwrap();
            here.engine.after_turn(&Cancel::default()).await.unwrap();
            assert_eq!(open().await, left, "{words}");
        }
        assert!(shown(&desk, &here, NOON + HOUR).await.is_empty());

        // A plain cancellation also takes what the judge has yet to read.
        assert_eq!(keep("10분 뒤에 다시 볼게요.", "one/c").await, 0);
        let answer = "네. 10분 뒤에 다시 볼게요.";
        *here.talk.answered.lock().unwrap() = Some(answer.into());
        room.heard("아 됐어 취소해").await.unwrap();
        assert!(!here.engine.after_turn(&Cancel::default()).await.unwrap());
        assert_eq!(open().await, 0);
    });
}

#[test]
fn a_cancellation_in_other_words_counts_before_the_judge_has_read_the_promise() {
    block(async {
        let desk = Desk::new();
        let judge = Script::new(|q| {
            let off = q.prompt.contains("call this promise");
            let yes = match off {
                true => q.prompt.contains("그 얘긴 없던 걸로"),
                false => q.prompt.contains("다시 볼게요"),
            };
            Ok(match &q.primitive {
                Primitive::Choice { .. } => pick(2),
                _ => Judgment::Noul {
                    yes: f32::from(u8::from(yes)),
                },
            })
        });
        let here = Agent::open(&desk, "one", &judge, settings("ada", None)).await;
        let room = here.engine.room.as_ref().unwrap();
        let keep = |answer: &'static str, id: &'static str| async move {
            let from = [line(id)];
            let booked = room.keep_word((answer, At(NOON)), "빌드 봐줘", &from).await;
            assert_eq!(booked.unwrap(), 0);
        };
        keep("5분 뒤에 다시 볼게요.", "one/a").await;
        assert!(here.engine.after_turn(&Cancel::default()).await.unwrap());
        // It means the latest promise, not the one that is booked, and a
        // statement that is no promise does not stand in its way.
        keep("30분 뒤에 다시 볼게요.", "one/b").await;
        keep("기차는 50분 뒤에 떠나요.", "one/c").await;
        room.heard("그 얘긴 없던 걸로").await.unwrap();
        assert!(!here.engine.after_turn(&Cancel::default()).await.unwrap());
        assert_eq!(room.view().await.unwrap().promised, 1);
        here.engine.after_turn(&Cancel::default()).await.unwrap();
        assert_eq!(room.view().await.unwrap().promised, 1);
    });
}

#[test]
fn a_plain_cancellation_ends_one_promise_booked_or_not() {
    block(async {
        // Whether a judge reads the waiting statements, which of them are
        // promises, and what is left of the booked one and of those.
        for (answers, promises, left) in [
            (true, &["30분", "50분"][..], 2),
            (true, &["30분"], 1),
            (true, &[], 0),
            (false, &[], 0),
        ] {
            let desk = Desk::new();
            let judge = Script::new(move |q| {
                if !answers {
                    return Err(FallbackReason::Unconfigured);
                }
                let yes = promises.iter().any(|when| q.prompt.contains(when));
                Ok(match &q.primitive {
                    Primitive::Choice { .. } => pick(2),
                    _ => Judgment::Noul {
                        yes: f32::from(u8::from(yes)),
                    },
                })
            });
            let here = Agent::open(&desk, "one", &judge, settings("ada", None)).await;
            let room = here.engine.room.as_ref().unwrap();
            let keep = |answer: &'static str, id: &'static str| async move {
                let from = [line(id)];
                let booked = room.keep_word((answer, At(NOON)), "빌드 봐줘", &from).await;
                booked.unwrap()
            };
            assert_eq!(keep("I'll remind you in 10 minutes.", "one/a").await, 1);
            assert_eq!(keep("30분 뒤에 다시 볼게요.", "one/b").await, 0);
            assert_eq!(keep("50분 뒤에 다시 볼게요.", "one/c").await, 0);
            room.heard("cancel the reminder").await.unwrap();
            // What the answer to it promises was never meant.
            assert_eq!(keep("I'll remind you in 2 hours.", "one/d").await, 1);
            here.engine.after_turn(&Cancel::default()).await.unwrap();
            let view = room.view().await.unwrap();
            assert_eq!(view.promised, left + 1, "{answers} {promises:?}");
        }
    });
}

#[test]
fn a_plain_cancellation_holds_while_the_judge_still_reads_the_promise() {
    block(async {
        let desk = Desk::new();
        let room = Arc::new(OnceLock::new());
        let seen = room.clone();
        let judge = Script::new(move |q| {
            let room: &Arc<psys_behavior::contacts::Room> = seen.get().unwrap();
            block(room.heard("cancel the reminder")).unwrap();
            Ok(match &q.primitive {
                Primitive::Choice { .. } => pick(2),
                _ => Judgment::Noul { yes: 1.0 },
            })
        });
        let here = Agent::open(&desk, "one", &judge, settings("ada", None)).await;
        room.set(here.engine.room.clone().unwrap()).ok().unwrap();
        let room = room.get().unwrap();
        let from = [line("one/a")];
        let said = ("5분 뒤에 다시 볼게요.", At(NOON));
        room.keep_word(said, "빌드 봐줘", &from).await.unwrap();
        here.engine.after_turn(&Cancel::default()).await.unwrap();
        here.engine.after_turn(&Cancel::default()).await.unwrap();
        assert_eq!(room.view().await.unwrap().promised, 0);
    });
}
