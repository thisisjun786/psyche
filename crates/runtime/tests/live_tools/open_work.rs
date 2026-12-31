// SPDX-License-Identifier: AGPL-3.0-only
//! A finished answer while the host still lists open work. Each run is a script
//! where `read` and `read_limited` call that tool, `!refuse` declines and any
//! other step is the text of a finished answer.
use super::*;
use psys_outlets::outlets::{Cx, Heard, HeardIn, Plug, PlugError, Plugs};
use psys_runtime::{Live, advice::Unfinished, host::dispatch::Dispatcher};

use std::sync::Mutex;

const HELD: &str = "The work listed as still open is not finished.";
const TASK: &str = "Migrate the second table";

struct Steps {
    steps: Vec<&'static str>,
    sent: Mutex<Vec<Wire>>,
}

impl Model for Steps {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        common::render(request)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let mut sent = self.sent.lock().unwrap();
            let step = *self.steps.get(sent.len()).expect("one request too many");
            let pieces = match step {
                "read" | "read_limited" => vec![
                    Piece::Block(Block::Call {
                        item_id: None,
                        id: format!("call_{}", sent.len()),
                        tool: step.into(),
                        args: Json(ARGS.into()),
                    }),
                    Piece::End(Stop::Calls),
                ],
                "!refuse" => vec![Piece::End(Stop::Refused)],
                text => vec![Piece::Text(text.into()), Piece::End(Stop::Done)],
            };
            sent.push(wire.clone());
            Ok(Box::new(Batch(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

struct Batch(std::vec::IntoIter<Piece>);

impl Answering for Batch {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

fn task() -> Unfinished {
    Unfinished {
        obligation: TASK.into(),
        evidence: "Only the first is done".into(),
        from: vec![],
        hold: true,
    }
}

struct Play {
    dir: tempfile::TempDir,
    live: Live,
    model: Arc<Steps>,
}

impl Play {
    async fn start(steps: &[&'static str], ask: bool, set: impl FnOnce(&mut Parts)) -> Self {
        Self::limited(steps, ask, 30, set).await
    }

    async fn limited(
        steps: &[&'static str],
        ask: bool,
        turns: u64,
        set: impl FnOnce(&mut Parts),
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let script = Steps {
            steps: steps.to_vec(),
            sent: Mutex::default(),
        };
        let (mut parts, model, _) = fixture(&dir.path().join("chat"), script, ask);
        parts.unfinished = Some(Arc::new(|_| (1_000, vec![task()])));
        set(&mut parts);
        let mut settings = opening("read");
        settings.grant.limits.turns = turns;
        settings.tools.extend(opening("read_limited").tools);
        settings.grant.tools.push("read_limited".into());
        let words = Some(("go".into(), Delivery::Immediate));
        let live = Icarus::new(parts)
            .open(key(), settings, How::Create, words)
            .await
            .unwrap();
        Self { dir, live, model }
    }

    /// Waits for the end and returns its reason, its answer, the reminders in
    /// the last request and the recorded reasons to rest.
    async fn end(self) -> (String, Option<String>, usize, Vec<String>) {
        let (why, answer) = timeout(Duration::from_secs(5), async {
            let mut events = self.live.events_after(0);
            loop {
                match next_action(&mut events).await {
                    EventKind::Ended { why, answer } => break (why, answer),
                    EventKind::Failure(error) if error != "provider refused answer" => {
                        panic!("{error}")
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("the run must end");
        self.live.close().await.unwrap();
        let sent = self.model.sent.lock().unwrap();
        assert_eq!(sent.len(), self.model.steps.len(), "every step was used");
        for pair in sent.windows(2) {
            assert!(pair[0].is_continued_by(&pair[1]));
        }
        let last = String::from_utf8_lossy(&sent.last().unwrap().plain);
        let held = last.matches(HELD).count();
        assert_eq!(last.matches(TASK).count(), held);
        let journal = fs::read_to_string(self.dir.path().join("chat")).unwrap();
        // One append can hold several lines.
        let rests = journal
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .flat_map(|line| match line["lines"].as_array() {
                Some(lines) => lines
                    .iter()
                    .map(|line| serde_json::from_str(line.as_str().unwrap()).unwrap())
                    .collect(),
                None => vec![line],
            })
            .filter_map(|line| Some(line["note"].as_str()?.strip_prefix("rest ")?.to_owned()))
            .collect();
        (why, answer, held, rests)
    }
}

async fn play(steps: &[&'static str]) -> (Option<String>, usize, Vec<String>) {
    let (why, answer, held, rests) = Play::start(steps, false, |_| {}).await.end().await;
    assert_eq!(why, "Answer");
    (answer, held, rests)
}

#[tokio::test]
async fn open_work_holds_an_answer_at_most_twice() {
    let done = |text: &str| Some(text.to_owned());
    let steps = ["One.", "read", "Two.", "read", "Three."];
    assert_eq!(
        play(&steps).await,
        (done("Three."), 2, vec!["limit".into()])
    );
    // Words without work are no progress, so the second answer stands.
    let steps = ["One.", "Two."];
    let expected = (done("Two."), 1, vec!["no-progress".into()]);
    assert_eq!(play(&steps).await, expected);
}

#[tokio::test]
async fn finished_work_and_a_host_without_a_list_end_at_once() {
    let ends = |set: fn(&mut Parts)| async move {
        let (_, answer, held, rests) = Play::start(&["Done."], false, set).await.end().await;
        assert_eq!((answer.as_deref(), held), (Some("Done."), 0));
        assert!(rests.is_empty());
    };
    ends(|parts| parts.unfinished = None).await;
    ends(|parts| parts.unfinished = Some(Arc::new(|_| (1_000, vec![])))).await;
    // Work of an earlier message only stays beside a summary.
    ends(|parts| {
        parts.unfinished = Some(Arc::new(|_| {
            let hold = false;
            (1_000, vec![Unfinished { hold, ..task() }])
        }));
    })
    .await;
    // The work is settled while the run goes on.
    let asked = Arc::new(AtomicUsize::new(0));
    let (_, answer, held, rests) = Play::start(&["One.", "read", "Two."], false, |parts| {
        parts.unfinished = Some(Arc::new(move |_| {
            let first = asked.fetch_add(1, SeqCst) == 0;
            (1_000, first.then(task).into_iter().collect())
        }));
    })
    .await
    .end()
    .await;
    assert_eq!((answer.as_deref(), held), (Some("Two."), 1));
    assert!(rests.is_empty());
}

#[tokio::test]
async fn words_to_the_person_and_repeated_failure_are_never_held() {
    for (steps, rest) in [
        (vec!["Two tables differ. Which one is right?"], "question"),
        (vec!["The key is missing. Please provide it."], "waiting"),
        (vec!["비밀번호가 필요합니다. 알려 주세요."], "waiting"),
        (
            vec!["read_limited", "read_limited", "read_limited", "It fails."],
            "repeated-failure",
        ),
    ] {
        let last = steps.last().unwrap().to_string();
        assert_eq!(play(&steps).await, (Some(last), 0, vec![rest.into()]));
    }
}

#[tokio::test]
async fn a_run_short_of_turns_or_refused_by_the_provider_is_not_held() {
    let short = Play::limited(&["Done."], false, 4, |_| {}).await;
    let (why, _, held, rests) = short.end().await;
    assert_eq!((why.as_str(), held), ("Answer", 0));
    assert_eq!(rests, ["limit"]);
    let refused = Play::start(&["!refuse"], false, |_| {}).await;
    let (why, _, held, rests) = refused.end().await;
    assert_eq!((why.as_str(), held), ("ModelFailed", 0));
    assert_eq!(rests, ["refusal"]);
}

#[tokio::test]
async fn waiting_for_approval_a_refusal_and_a_stop_come_first() {
    // Asking parks the run. The person's no lets the next answer stand.
    let play = Play::start(&["read", "I left it alone."], true, |_| {}).await;
    let mut events = play.live.events();
    let EventKind::Question { id, .. } = next_action(&mut events).await else {
        panic!("expected a question");
    };
    assert_eq!(play.model.sent.lock().unwrap().len(), 1);
    assert_eq!(play.live.answer(id, Decision::No).await, Ok(Status::Taken));
    let (why, answer, held, rests) = play.end().await;
    assert_eq!((why.as_str(), held), ("Answer", 0));
    assert_eq!(answer.as_deref(), Some("I left it alone."));
    assert_eq!(rests, ["approval", "refusal"]);

    let play = Play::start(&["read"], true, |_| {}).await;
    let mut events = play.live.events();
    let EventKind::Question { .. } = next_action(&mut events).await else {
        panic!("expected a question");
    };
    play.live.stop().await.unwrap();
    let (why, _, held, rests) = play.end().await;
    assert_eq!((why.as_str(), held), ("Stopped", 0));
    assert_eq!(rests, ["approval", "interrupted"]);
}

/// News that differs beside every message, like a world or a memory gives.
struct News(AtomicUsize);

impl Plug<Heard> for News {
    fn name(&self) -> &str {
        "news"
    }
    fn at<'a>(&'a self, _: &'a HeardIn, _: &'a Cx) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async {
            let n = self.0.fetch_add(1, SeqCst);
            Ok(vec![Note {
                text: format!("news {n}"),
                from: vec![],
                seen: Seen::ModelOnly,
            }])
        })
    }
}

#[tokio::test]
async fn background_news_only_extends_the_bytes_already_sent() {
    let steps = ["One.", "read", "Two.", "Three.", "read", "Four.", "Five?"];
    let play = Play::start(&steps, false, |parts| {
        parts.plugs = Dispatcher::new(Plugs {
            heard: vec![Box::new(News(AtomicUsize::new(0)))],
            ..Default::default()
        })
        .unwrap();
        let asked = AtomicUsize::new(0);
        parts.unfinished = Some(Arc::new(move |_| {
            let hold = asked.fetch_add(1, SeqCst).is_multiple_of(2);
            (1_000, hold.then(task).into_iter().collect())
        }));
    })
    .await;
    let mut events = play.live.events();
    for turn in 1..=3 {
        while !matches!(next_action(&mut events).await, EventKind::Ended { .. }) {}
        if turn < 3 {
            play.live.say("next", Delivery::Immediate).await.unwrap();
        }
    }
    play.live.close().await.unwrap();
    let sent = play.model.sent.lock().unwrap();
    let parts: Vec<serde_json::Value> = sent
        .iter()
        .map(|wire| serde_json::from_slice(&wire.plain).unwrap())
        .collect();
    let messages = |body: &serde_json::Value| -> Vec<String> {
        let messages = body["messages"].as_array().unwrap().iter();
        messages.map(ToString::to_string).collect()
    };
    for pair in parts.windows(2) {
        let (old, new) = (messages(&pair[0]), messages(&pair[1]));
        assert_eq!(new[..old.len()], old);
        assert!(new.len() > old.len());
        for fixed in ["system", "tools"] {
            assert_eq!(pair[0][fixed], pair[1][fixed]);
        }
    }
    let last = parts.last().unwrap().to_string();
    for n in 0..3 {
        assert_eq!(last.matches(&format!("news {n}")).count(), 1);
    }
}
