// SPDX-License-Identifier: AGPL-3.0-only
//! News from real work: what the judge weighs, the rhythm that the person sets in words, what
//! is learned from their answers and what stays on record when nothing is said.
mod support;
use psys_behavior::{
    contacts::{Policy, Room},
    host::Host,
    initiative::Preference,
    notices::{Choice, Line, Manner, News, Notice, Notices, Port, Speaks, Untold, Why},
    voice::Voice,
};
use psys_outlets::{
    BoxFuture, Cancel,
    canon::Reality,
    judgment::*,
    outlets::{Cx, HeardIn, Plug},
    seat::SessionSeat,
    seat_test::block,
};
use std::sync::{Arc, Mutex};
use support::*;

const HOUR: u64 = 60 * MINUTE;
const DUE: &str = "That time has come.";

struct Plain;

impl Speaks for Plain {
    fn voice(&self) -> BoxFuture<'_, Result<Voice, String>> {
        Box::pin(async { Ok(Voice::default()) })
    }
}

/// Shows lines and remembers when. It writes none itself.
struct Shown<'a> {
    desk: &'a Desk,
    lines: Mutex<Vec<(u64, Line)>>,
}

impl Port for Shown<'_> {
    fn write<'a>(
        &'a self,
        _: &'a str,
        _: &'a [Notice],
        _: &'a Cancel,
    ) -> BoxFuture<'a, Option<String>> {
        Box::pin(async { None })
    }

    fn tell(&self, line: Line) -> BoxFuture<'_, bool> {
        let at = (self.desk.clock.now().0 - NOON) / MINUTE;
        self.lines.lock().unwrap().push((at, line));
        Box::pin(async { true })
    }
}

struct World {
    desk: Desk,
    talk: Arc<Talk>,
    room: Arc<Room>,
    notices: Arc<Notices>,
    judge: Script,
}

impl World {
    async fn new(judge: Script) -> Self {
        let (desk, talk) = (Desk::new(), Arc::new(Talk::default()));
        let policy =
            r#"{"cap":20,"window_ms":86400000,"first_gap_ms":1,"quiet":["22:00","08:00"]}"#;
        let (store, host, key) = (desk.store(), desk.host(), session("talk"));
        let judges = Arc::new(judge.clone());
        let room = Arc::new(Room::new(
            store.clone(),
            host.clone(),
            talk.clone(),
            judges.clone(),
            key.clone(),
            Policy::parse(policy).unwrap(),
        ));
        room.open().await.unwrap();
        let agent = owner();
        let notices = Notices::new(store, host, talk.clone(), judges, key, agent, room.clone());
        notices.open().await.unwrap();
        Self {
            desk,
            talk,
            room,
            notices: Arc::new(notices),
            judge,
        }
    }

    async fn news(&self, about: &str, text: &str) -> bool {
        self.version(about, 1, text).await
    }

    async fn version(&self, about: &str, version: u64, text: &str) -> bool {
        self.as_to(Manner::Weighed, about, version, text).await
    }

    async fn as_to(&self, manner: Manner, about: &str, version: u64, text: &str) -> bool {
        let news = News {
            manner,
            key: format!("{about}/{text}"),
            about: about.into(),
            version,
            title: about.into(),
            text: text.into(),
            address: format!("notes/{about}.md"),
            reality: Reality::Real,
            sources: vec![line(&format!("external/{about}"))],
        };
        self.notices.offer(&news).await.unwrap()
    }

    /// The core hands each message to both.
    async fn say(&self, id: &str, words: &str) {
        let source = self.talk.say(id, words);
        self.room.heard_from(&source, words).await;
        let cancel = Cancel::default();
        self.notices.heard(&source, words, &cancel).await.unwrap();
    }

    /// Runs until `minutes` after noon. Returns the minute and the text of each line.
    async fn until(&self, minutes: u64) -> Vec<(u64, String)> {
        let stop = Cancel::default();
        let port = Shown {
            desk: &self.desk,
            lines: Mutex::default(),
        };
        let mut looks = 0;
        {
            let wake = std::future::pending::<()>;
            let mut run = std::pin::pin!(self.notices.run(&Plain, &port, &stop, wake));
            std::future::poll_fn(|cx| {
                looks += 1;
                assert!(looks < 20_000, "it never rests");
                if self.desk.clock.now().0 > NOON + minutes * MINUTE {
                    stop.cancel();
                }
                run.as_mut().poll(cx)
            })
            .await;
        }
        let lines = port.lines.into_inner().unwrap();
        lines
            .into_iter()
            .map(|(at, line)| (at, line.text))
            .collect()
    }
}

/// The room takes a message in its own way. Tests need only the preference.
trait Hears {
    async fn heard_from(&self, source: &psys_types::SourceRef, words: &str);
}

impl Hears for Room {
    async fn heard_from(&self, _: &psys_types::SourceRef, words: &str) {
        self.heard(words).await.unwrap();
    }
}

fn pick(options: &[String], start: &str) -> JudgmentOutcome {
    assert!(options.iter().any(|o| o.starts_with(start)), "{options:?}");
    let weight = |o: &String| if o.starts_with(start) { 1.0 } else { 0.0 };
    Ok(Judgment::Choice {
        probabilities: options.iter().map(weight).collect(),
    })
}

/// Decides on news with `judge` and understands the person's words with `meant`.
fn script(
    judge: impl Fn(&str) -> &'static str + Send + Sync + 'static,
    meant: impl Fn(&str) -> &'static str + Send + Sync + 'static,
) -> Script {
    Script::new(move |q| {
        let Primitive::Choice { options } = &q.primitive else {
            panic!("{q:?}")
        };
        if q.prompt.starts_with("What does the person's message") {
            pick(options, meant(&q.prompt))
        } else if options.len() == 3 {
            pick(options, judge(&q.prompt))
        } else {
            pick(options, "what the person said")
        }
    })
}

const TELL: &str = "tell it now";
const KEEP: &str = "keep it";
const HOLD: &str = "hold it back";

#[test]
fn the_same_kind_of_news_is_told_kept_or_held_as_the_judge_weighs_the_moment() {
    block(async {
        for (answer, choice) in [(KEEP, Choice::Bundle), (HOLD, Choice::Hold)] {
            let world = World::new(script(move |_| answer, |_| "none")).await;
            world.talk.say("m1", "Let us finish the release first");
            assert!(world.news("prices", "The fee rises to 3%.").await);
            // The same piece is never taken twice.
            assert!(!world.news("prices", "The fee rises to 3%.").await);
            assert_eq!(world.until(5).await, []);
            let waiting = world.notices.waiting().await.unwrap();
            assert_eq!(waiting.len(), 1);
            let (made, why, _) = waiting[0].weighed.unwrap();
            assert_eq!((made, why), (choice, Why::Rhythm));
            // It weighed the news, the moment and the wish together.
            let asked = world.judge.asked.lock().unwrap()[0].clone();
            for part in ["The fee rises to 3%.", "finish the release", "Tue 12:00"] {
                assert!(asked.contains(part), "{part}: {asked}");
            }
        }
        let world = World::new(script(|_| TELL, |_| "none")).await;
        world.news("prices", "The fee rises to 3%.").await;
        let told = world.until(5).await;
        let text = "prices: The fee rises to 3%. (notes/prices.md)".to_owned();
        assert_eq!(told, [(0, text)]);
        assert_eq!(world.notices.waiting().await.unwrap(), []);
    });
}

#[test]
fn a_rhythm_in_words_bundles_the_news_even_while_nobody_can_judge() {
    block(async {
        let with = script(
            |p| if p.contains(DUE) { TELL } else { KEEP },
            |_| "sets when",
        );
        for judge in [with, Script::away()] {
            let world = World::new(judge).await;
            world.say("m1", "30분마다 정리해서 알려줘").await;
            world.news("prices", "The fee rises.").await;
            world.news("rules", "The form changed.").await;
            let told = world.until(50).await;
            let both = "prices: The fee rises. (notes/prices.md)\n\
                        rules: The form changed. (notes/rules.md)";
            assert_eq!(told.len(), 1, "{told:?}");
            assert!((30..=31).contains(&told[0].0), "{told:?}");
            assert_eq!(told[0].1, both);
            // Without news the time passes in silence.
            assert_eq!(world.until(100).await, []);
            world.news("prices", "The fee falls.").await;
            assert_eq!(world.until(110).await.len(), 1);
            // Forgetting the message takes the wish along.
            world.desk.seat.withdraw_source("m1").await.unwrap();
            assert!(world.desk.rows("pieria_notice_rhythm").is_empty());
        }
    });
}

#[test]
fn a_wish_ends_in_words_and_nobody_is_told_while_nobody_can_judge() {
    block(async {
        let world = World::new(Script::away()).await;
        world.say("m1", "Give me a digest every 30 minutes").await;
        world
            .say("m2", "No need to brief me every 30 minutes")
            .await;
        world.news("prices", "The fee rises.").await;
        assert_eq!(world.until(3 * 60).await, []);
        let waiting = world.notices.waiting().await.unwrap();
        assert_eq!(waiting[0].weighed.unwrap().1, Why::Unavailable);
        // It tried again only now and then.
        assert!(world.judge.calls() < 40, "{}", world.judge.calls());
    });
}

#[test]
fn quiet_holds_everything_and_a_later_wish_outlives_it() {
    block(async {
        let judge = script(
            |_| TELL,
            |p| match p.contains("30분마다") {
                true => "sets when",
                false => "none",
            },
        );
        let world = World::new(judge).await;
        world.say("m1", "30분마다 정리해서 알려줘").await;
        world.desk.clock.pass(MINUTE);
        world.say("m2", "조용히 해 줘").await;
        assert_ne!(
            world.room.view().await.unwrap().preference,
            Preference::Open
        );
        world.news("prices", "The fee rises.").await;
        let asked = world.judge.calls();
        assert_eq!(world.until(2 * 60).await, []);
        assert_eq!(world.judge.calls(), asked, "quiet costs no judgment");
        let waiting = world.notices.waiting().await.unwrap();
        let (choice, why, _) = waiting[0].weighed.unwrap();
        assert_eq!((choice, why), (Choice::Hold, Why::Quiet));
        // A newer wish for exactly this is stronger than the older one for quiet.
        world.say("m3", "30분마다 정리해서 알려줘").await;
        let told = world.until(3 * 60).await;
        assert_eq!(told.len(), 1);
        assert!(told[0].0 >= 150);
        // Nothing is stronger than a stop.
        world.room.prefer(Preference::Stopped).await.unwrap();
        world.news("prices", "The fee falls.").await;
        assert_eq!(world.until(5 * 60).await, []);
    });
}

#[test]
fn answers_to_earlier_news_change_the_next_decision() {
    block(async {
        let judge = script(
            |p| {
                if p.contains("wanted less of it") {
                    HOLD
                } else {
                    TELL
                }
            },
            |p| {
                if p.contains("Message: \"Not this again\"") {
                    "was bothered"
                } else {
                    "none"
                }
            },
        );
        let world = World::new(judge).await;
        world.news("prices", "The fee rises.").await;
        assert_eq!(world.until(1).await.len(), 1);
        // The words name no rhythm and no news. They follow what was just told.
        world.say("m1", "Not this again").await;
        assert_eq!(world.desk.rows("pieria_notice_feedback").len(), 1);
        world.news("prices", "The fee falls.").await;
        assert_eq!(world.until(60).await, []);
        // What was learned goes with the message.
        world.desk.seat.withdraw_source("m1").await.unwrap();
        world.news("prices", "The fee is gone.").await;
        assert_eq!(world.until(70).await.len(), 1);
    });
}

#[test]
fn nothing_is_said_over_an_answer_or_at_night() {
    block(async {
        let world = World::new(script(|_| TELL, |_| "none")).await;
        world.talk.moment.lock().unwrap().answering = true;
        world.news("prices", "The fee rises.").await;
        assert_eq!(world.until(10).await, []);
        world.talk.moment.lock().unwrap().answering = false;
        assert_eq!(world.until(12).await.len(), 1);
        world.desk.clock.set(NOON + 11 * HOUR);
        world.news("prices", "The fee falls.").await;
        let told = world.until(21 * 60).await;
        assert_eq!(told.len(), 1);
        assert!((20 * 60..20 * 60 + 2).contains(&told[0].0), "{told:?}");
    });
}

#[test]
fn a_long_queue_is_worked_off_without_spinning() {
    block(async {
        let world = World::new(script(|_| KEEP, |_| "none")).await;
        for n in 0..30 {
            world.news(&format!("topic{n}"), "It changed.").await;
        }
        assert_eq!(world.until(20).await, []);
        let waiting = world.notices.waiting().await.unwrap();
        assert!(waiting.iter().all(|one| one.weighed.is_some()));
        assert!(world.judge.calls() <= 2 * 3, "{}", world.judge.calls());
    });
}

#[test]
fn only_real_standing_and_permitted_news_gets_in() {
    block(async {
        let world = World::new(script(|_| TELL, |_| "none")).await;
        let news = News {
            manner: Manner::Weighed,
            key: "tale".into(),
            about: "tale".into(),
            version: 1,
            title: "A tale".into(),
            text: "The dragon woke.".into(),
            address: "village".into(),
            reality: Reality::Fiction,
            sources: vec![],
        };
        assert!(!world.notices.offer(&news).await.unwrap());
        // A newer version takes the place of the older, and forgetting takes the rest.
        world.version("prices", 1, "The fee rises.").await;
        world.version("prices", 3, "The fee falls.").await;
        // Another conversation was behind.
        assert!(!world.version("prices", 2, "The fee stays.").await);
        world.news("secret", "Sam moves.").await;
        world.news("rules", "The form changed.").await;
        world.desk.clock.excluded.lock().unwrap().push("Sam".into());
        world
            .desk
            .seat
            .withdraw_source("external/rules")
            .await
            .unwrap();
        let waiting = world.notices.waiting().await.unwrap();
        let texts: Vec<_> = waiting.iter().map(|one| &*one.text).collect();
        assert_eq!(texts, ["The fee falls."]);
        assert!(!world.news("other", "Sam stays.").await);
    });
}

#[test]
fn a_supposition_says_so_and_what_was_stopped_is_no_news() {
    block(async {
        let world = World::new(script(|_| TELL, |_| "none")).await;
        let news = |key: &str, version| News {
            manner: Manner::Weighed,
            key: format!("{key}/{version}"),
            about: key.into(),
            version,
            title: "The lab".into(),
            text: "The port would close.".into(),
            address: "lab".into(),
            reality: Reality::Hypothetical,
            sources: vec![],
        };
        for key in ["move", "cut"] {
            assert!(world.notices.offer(&news(key, 1)).await.unwrap());
        }
        let waiting = world.notices.waiting().await.unwrap();
        assert!(
            waiting
                .iter()
                .all(|one| one.title == "Only supposed, not real: The lab")
        );
        // Its branch was stopped.
        assert!(world.notices.retract("cut").await.unwrap());
        assert!(!world.notices.retract("cut").await.unwrap());
        let waiting = world.notices.waiting().await.unwrap();
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].about, "move");
        // It goes on. Nobody was told, so the same is news once more, and only once.
        assert!(world.notices.offer(&news("cut", 1)).await.unwrap());
        assert!(!world.notices.offer(&news("cut", 1)).await.unwrap());
        assert_eq!(world.notices.waiting().await.unwrap().len(), 2);
    });
}

#[test]
fn news_that_was_held_back_is_there_when_the_person_asks() {
    block(async {
        let world = World::new(script(|_| HOLD, |_| "none")).await;
        world.news("prices", "The fee rises.").await;
        assert_eq!(world.until(5).await, []);
        let plug = Untold(world.notices.clone());
        let cx = Cx {
            now: world.desk.clock.now(),
            utc_offset_min: None,
            deadline: psys_outlets::At(u64::MAX),
            cancel: Cancel::default(),
        };
        let input = |words: &str| HeardIn {
            owner: owner(),
            session: "talk".into(),
            words: words.into(),
        };
        let notes = plug.at(&input("새 소식 있어?"), &cx).await.unwrap();
        assert_eq!(notes.len(), 1);
        assert!(notes[0].text.contains("notes/prices.md"));
        assert!(notes[0].from.contains(&line("external/prices")));
        let other = plug.at(&input("Fix the test"), &cx).await.unwrap();
        assert!(other.is_empty());
        let wish = plug
            .at(&input("30분마다 정리해서 알려줘"), &cx)
            .await
            .unwrap();
        assert!(wish[0].text.contains("followed from now on"), "{wish:?}");
    });
}

#[test]
fn a_promised_report_comes_on_time_whatever_becomes_of_the_news() {
    use psys_behavior::contacts::Shown as Seen;
    block(async {
        let world = World::new(script(|_| HOLD, |_| "none")).await;
        let said = ("I will report back in 20 minutes.", psys_outlets::At(NOON));
        let from = [line("answer")];
        assert_eq!(world.room.keep_word(said, "", &from).await.unwrap(), 1);
        world.news("prices", "The fee rises.").await;
        // The judge holds everything back, and the report is not for it to weigh.
        assert_eq!(world.until(5).await, []);
        assert!(world.judge.calls() > 0);
        let stop = Cancel::default();
        let shown = Mutex::new(vec![]);
        let run = world.room.run(&stop, |_| {
            shown.lock().unwrap().push(world.desk.clock.now().0);
            stop.cancel();
            Box::pin(async { Seen::Yes })
        });
        run.await;
        assert_eq!(*shown.lock().unwrap(), [NOON + 20 * MINUTE]);
        assert_eq!(world.notices.waiting().await.unwrap().len(), 1);
    });
}

#[test]
fn a_greeting_may_mention_what_waits_but_nothing_held_back_or_asked_for_at_a_time() {
    block(async {
        for (answer, mentioned) in [(KEEP, 1), (HOLD, 0)] {
            let world = World::new(script(move |_| answer, |_| "none")).await;
            world.news("prices", "The fee rises.").await;
            assert_eq!(world.until(5).await, []);
            let open = world.notices.mentionable().await.unwrap();
            assert_eq!(open.len(), mentioned, "{answer}");
            for (_, sources) in open {
                assert!(sources.contains(&line("external/prices")));
            }
        }
        let world = World::new(Script::away()).await;
        world.say("m1", "30분마다 정리해서 알려줘").await;
        world.news("prices", "The fee rises.").await;
        assert!(world.notices.mentionable().await.unwrap().is_empty());
        assert_eq!(world.notices.waiting().await.unwrap().len(), 1);
    });
}

#[test]
fn a_long_piece_of_news_is_told_to_its_end() {
    block(async {
        let world = World::new(script(|_| TELL, |_| "none")).await;
        let text = format!(
            "{} Only once the contract has ended.",
            "We leave. ".repeat(200)
        );
        world.news("prices", &text).await;
        assert_eq!(world.notices.waiting().await.unwrap()[0].text, text);
        let told = world.until(5).await;
        assert!(told[0].1.contains("Only once the contract has ended."));
    });
}

#[test]
fn a_result_that_was_asked_for_comes_at_once_and_without_a_judge() {
    block(async {
        let world = World::new(Script::away()).await;
        world.news("prices", "The fee rises.").await;
        world.talk.say("m1", "Open a room on the move");
        world.as_to(Manner::Asked, "move", 1, "Wait a week.").await;
        let told = world.until(5).await;
        let text = "move: Wait a week. (notes/move.md)".to_owned();
        assert_eq!(told, [(0, text)], "and it takes nothing else along");
        // Once the person wants to hear of nothing, that holds here too.
        let off = Preference::NotificationsOff;
        world.room.prefer(off).await.unwrap();
        world.as_to(Manner::Asked, "fee", 1, "Pay it.").await;
        assert_eq!(world.until(10).await, []);
    });
}

#[test]
fn the_talk_goes_on_after_a_result_that_was_asked_for() {
    block(async {
        let world = World::new(script(|_| TELL, |_| "was bothered")).await;
        // What came by itself before does not make the next words an answer to it.
        world.news("prices", "The fee rises.").await;
        assert_eq!(world.until(1).await.len(), 1);
        world.judge.asked.lock().unwrap().clear();
        world.talk.say("m1", "Open a room on the move");
        world.as_to(Manner::Asked, "move", 1, "Wait a week.").await;
        assert_eq!(world.until(5).await.len(), 1);
        world.say("m2", "Fix the build").await;
        assert!(world.judge.asked.lock().unwrap().is_empty());
        assert!(world.desk.rows("pieria_notice_feedback").is_empty());
        // Words about the news themselves still count.
        world.say("m3", "Stop sending me news").await;
        assert_eq!(world.judge.asked.lock().unwrap().len(), 1);
    });
}

#[test]
fn a_quiet_change_waits_for_a_question_or_for_somebody_who_comes_back() {
    block(async {
        let world = World::new(script(|_| TELL, |_| "none")).await;
        let arrival = world.notices.arrival().unwrap();
        let quiet = |about: &'static str, text| world.as_to(Manner::Quiet, about, 1, text);
        quiet("prices", "The fee rises.").await;
        quiet("rules", "The form\nchanged.").await;
        quiet("old", "Long known.").await;
        assert_eq!(world.until(5).await, [], "it never speaks up");
        assert!(world.judge.asked.lock().unwrap().is_empty());
        let about = ["prices", "rules"].map(String::from).into();
        let line = world.notices.returned(&arrival, &about).await.unwrap();
        assert_eq!(
            line.unwrap().text,
            "Since you were last here: rules: The form changed. (notes/rules.md) \
             One more document changed."
        );
        // What was not named is still there for whoever asks.
        let waiting = world.notices.waiting().await.unwrap();
        assert_eq!(waiting.len(), 2);
        // Whoever has begun to work is not interrupted.
        world.talk.say("m1", "Fix the build");
        let line = world.notices.returned(&arrival, &about).await.unwrap();
        assert_eq!(line, None);
    });
}
