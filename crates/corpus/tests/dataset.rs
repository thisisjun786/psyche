// SPDX-License-Identifier: AGPL-3.0-only
//! What is taken out for training, and what stays out of it.
use psys_corpus::{
    dataset::{Bundle, Format, Split},
    export::{Criteria, Export, Found, Originals, Reason, Seen, barred},
    hex, journal, replay, sha256,
};
use psys_outlets::{
    BoxFuture, Cancel, PortError,
    corpus::{Step, *},
    rerank::{Ranked, Rerank},
    usage::{self, Attempt},
    wire::{Dialect, encode},
};
use psys_types::*;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};

const ROUTE: &str = "pool";
const MODEL: &str = "deepseek-flash";

fn words(role: &'static str, text: &str) -> Reference {
    Reference {
        role: role.into(),
        target: Target::Text(text.into()),
    }
}

/// An episode that is filled step by step.
struct Talk {
    seen: Seen,
    turn: u64,
}

impl Talk {
    fn new(id: &str) -> Self {
        let episode = Episode {
            id: id.into(),
            owner: Owner::new("desk", "person", "mara").unwrap(),
            module: Module::Icarus,
            kind: EpisodeKind::Conversation,
            lineage: Lineage::top(id, Origin::Person),
            at: At(1_798_848_000_000),
        };
        Self {
            seen: Seen::alone(Observation {
                episode,
                steps: Vec::new(),
            }),
            turn: 0,
        }
    }

    fn replaying(mut self, first: &Talk) -> Self {
        let episode = &first.seen.observation.episode;
        self.seen.observation.episode.lineage = episode.lineage.replayed(&episode.id);
        self
    }

    fn step(&mut self, kind: StepKind, body: Value, refs: Vec<Reference>) -> &mut Step {
        let steps = &mut self.seen.observation.steps;
        let position = steps.len() as u64 + 1;
        steps.push(Step {
            address: Address {
                stream: self.seen.observation.episode.id.clone(),
                position,
                revision: 1,
            },
            module: Module::Icarus,
            kind,
            turn: (!kind.advises()).then_some(self.turn),
            call: kind
                .asks_a_model()
                .then(|| Called::new(Some(ROUTE), Some(MODEL))),
            outcome: Outcome::Done,
            body: Json(body.to_string()),
            refs,
            at: At(1_798_848_000_000 + position * 1_000),
        });
        steps.last_mut().unwrap()
    }

    /// One turn without tools over this connection and model.
    fn says(&mut self, asked: &str, answer: &str, (route, model): (&str, &str)) {
        self.turn += 1;
        let request = self.turn;
        self.step(StepKind::Words, json!({}), vec![words("words", asked)]);
        let call = self.step(
            StepKind::Model,
            json!({"request": request, "attempt": 1, "asked_model": model, "input": 10,
                "cache_read": 5, "output": 3, "sent_ms": 1_000, "first_piece_ms": 1_200,
                "ended_ms": 1_500, "cost_usd": "0.25"}),
            Vec::new(),
        );
        call.call = Some(Called::new(Some(route), Some(model)));
        self.step(
            StepKind::Answer,
            json!({"request": request, "attempt": 1, "calls": [], "call_ids": []}),
            vec![words("answer", answer)],
        );
    }

    fn rates(&mut self, good: bool) {
        let step = self.seen.observation.steps.last().unwrap();
        let (episode, at) = (&self.seen.observation.episode.id, step.at);
        let rating = Signal::feedback(episode, Some(step.address.clone()), good, None, at);
        self.seen.signals.push(rating);
    }

    fn ranks(&mut self, query: &str, documents: &[(&str, f64)]) -> &mut Step {
        let scores: Vec<_> = documents.iter().map(|(_, score)| score).collect();
        let mut refs = vec![words("query", query)];
        refs.extend(documents.iter().map(|(text, _)| words("candidate", text)));
        let step = self.step(StepKind::Ranking, json!({"scores": scores}), refs);
        step.module = Module::Rhea;
        step
    }
}

const USUAL: (&str, &str) = (ROUTE, MODEL);

#[derive(Default)]
struct Shelf {
    found: HashMap<String, Found>,
    /// What a model call was asked, by its position.
    prompts: HashMap<u64, Found>,
    /// Questions that nobody says any more.
    unsaid: Vec<&'static str>,
}

impl Originals for Shelf {
    fn find<'a>(&'a self, _: Original, source: &'a SourceRef) -> BoxFuture<'a, Found> {
        let found = self.found.get(&source.id).cloned().unwrap_or(Found::Gone);
        Box::pin(async { found })
    }

    fn prompt<'a>(&'a self, _: &'a Episode, call: &'a Step) -> BoxFuture<'a, Found> {
        let found = self.prompts.get(&call.address.position).cloned();
        Box::pin(async { found.unwrap_or(Found::Here) })
    }

    fn question<'a>(&'a self, _: &'a Episode, words: &'a str) -> BoxFuture<'a, Found> {
        let unsaid = self.unsaid.contains(&words);
        Box::pin(async move { if unsaid { Found::Gone } else { Found::Here } })
    }
}

async fn take(criteria: &Criteria, talks: Vec<Talk>, shelf: &Shelf) -> Export {
    let mut export = Export::default();
    for talk in talks {
        export.take(criteria, talk.seen, shelf).await;
    }
    export
}

async fn bundle(format: Format, talks: Vec<Talk>) -> Bundle {
    let export = take(&format.criteria(), talks, &Shelf::default()).await;
    Bundle::new(format, &export).unwrap()
}

fn lines(bundle: &Bundle) -> Vec<Value> {
    let all = Split::ALL.map(|split| bundle.file(split).text.clone());
    let lines = all.iter().flat_map(|text| text.lines());
    lines
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test]
async fn answers_that_may_not_teach_stay_out_and_the_others_do_not() {
    let mut talk = Talk::new("mixed");
    talk.says("one", "open answer", USUAL);
    // A gateway of one name can have models of anybody behind it.
    talk.says("two", "closed answer", (ROUTE, "anthropic/claude-opus-5-6"));
    talk.says("three", "after it", USUAL);
    let mut codex = Talk::new("codex");
    codex.says("one", "closed answer", ("codex", "some-model"));
    let mut nameless = Talk::new("nameless");
    nameless.says("one", "nobody knows whose", (ROUTE, ""));
    let all = || [talk.seen.clone(), codex.seen.clone(), nameless.seen.clone()];
    let talks = || all().map(|seen| Talk { seen, turn: 0 }).into();

    let whole = take(&Criteria::default(), talks(), &Shelf::default()).await;
    assert_eq!((whole.steps(), whole.left_out.len()), (15, 0));
    // No file for training can be made of that by mistake.
    for format in Format::ALL {
        assert!(Bundle::new(format, &whole).is_err());
        let text = lines(&bundle(format, talks()).await);
        let text = Value::from(text).to_string();
        assert!(
            !text.contains("closed") && !text.contains("nobody"),
            "{text}"
        );
    }
    let learnable = take(&Format::Sft.criteria(), talks(), &Shelf::default()).await;
    assert_eq!(learnable.steps(), 6);
    assert_eq!(learnable.left_out[&Reason::Route], 9);
    // The third turn was said with the second in mind.
    let sft = lines(&bundle(Format::Sft, talks()).await);
    assert_eq!(sft.len(), 1);
    assert_eq!(sft[0]["completion"][0]["content"], "open answer");
    assert_eq!(sft[0]["meta"]["model"], MODEL);
}

#[tokio::test]
async fn a_result_of_a_task_that_a_closed_model_did_is_an_answer_of_that_model() {
    let given = |a: &str, b: &str| (a.to_owned(), b.to_owned());
    let tree = [
        given("top", "task"),
        given("task", "deep"),
        given("other", "fine"),
    ];
    let out = barred(["deep".to_owned()].into(), &tree);
    assert_eq!(out, ["deep", "task", "top"].map(str::to_owned).into());

    let mut talk = Talk::new("top");
    talk.says("begin", "first", USUAL);
    talk.turn = 2;
    talk.step(
        StepKind::Stage,
        json!({"stage": "delegated", "episode": "task", "call": "c1"}),
        Vec::new(),
    );
    talk.says("wait", "in between", USUAL);
    // It came back in a later turn.
    talk.turn = 4;
    talk.step(
        StepKind::Tool,
        json!({"tool": "delegate", "call": "c1"}),
        vec![words("result", "closed words")],
    );
    talk.seen.barred = out;
    let export = take(&Format::Atif.criteria(), vec![talk], &Shelf::default()).await;
    let turns: BTreeSet<_> = export.examples[0]
        .steps
        .iter()
        .map(|t| t.step.turn)
        .collect();
    assert_eq!(turns, [Some(1), Some(3)].into());
}

#[tokio::test]
async fn a_request_that_is_not_the_one_sent_takes_its_turn_along() {
    let sent = r#"{"model":"m","input":["hello"#;
    let talks = || {
        let mut talk = Talk::new("front");
        for asked in ["one", "two", "three", "four"] {
            talk.says(asked, "fine", USUAL);
        }
        for step in &mut talk.seen.observation.steps {
            if step.kind == StepKind::Model && step.turn != Some(4) {
                let mut body: Value = serde_json::from_str(&step.body.0).unwrap();
                body["front_len"] = sent.len().into();
                body["front"] = hex(&sha256(sent.as_bytes())).into();
                step.body = Json(body.to_string());
            }
        }
        vec![talk]
    };
    let shelf = Shelf {
        prompts: HashMap::from([
            // More than the front is no change of it.
            (2, Found::Text(format!("{sent}\"]}}"))),
            (5, Found::Text(sent.replace("hello", "hullo"))),
            (8, Found::Gone),
        ]),
        ..Shelf::default()
    };
    let export = take(&Format::Sft.criteria(), talks(), &shelf).await;
    assert_eq!(export.left_out[&Reason::Front], 3);
    assert_eq!(export.left_out[&Reason::Gone], 1);
    // The last one has no hash, and nobody claims to have compared it.
    assert_eq!((export.fronts.checked, export.fronts.unchecked), (1, 1));
    // A shorter text cannot have that front.
    let short = Shelf {
        prompts: HashMap::from([(2, Found::Text("{".into()))]),
        ..Shelf::default()
    };
    let export = take(&Format::Sft.criteria(), talks(), &short).await;
    assert_eq!(export.left_out[&Reason::Front], 3);
}

#[tokio::test]
async fn a_deleted_original_is_skipped_and_ends_what_was_said_after_it() {
    let mut talk = Talk::new("holes");
    for asked in ["one", "two", "three"] {
        talk.says(asked, "fine", USUAL);
    }
    talk.seen.observation.steps[3].refs[0].target = Target::Original(
        Original::Session,
        SourceRef {
            id: "deleted".into(),
            revision: 1,
        },
    );
    for format in Format::ALL {
        let again = Talk {
            seen: talk.seen.clone(),
            turn: 0,
        };
        let made = bundle(format, vec![again]).await;
        let made = Value::from(lines(&made)).to_string();
        assert!(!made.contains("two"), "{made}");
        if format == Format::Sft {
            assert!(made.contains("one") && !made.contains("three"), "{made}");
        }
    }
}

#[test]
fn a_lineage_is_never_on_both_sides() {
    let side = |root: &str| Split::of(root);
    let held = (0..20_000).filter(|n| side(&format!("session/{n}")) == Split::Holdout);
    let held = held.count();
    assert!((900..1_100).contains(&held), "{held} of 20000");
    // It is the same on every computer and in every version.
    let first: Vec<_> = (0..200)
        .filter(|n| side(&n.to_string()) == Split::Holdout)
        .collect();
    assert_eq!(first, FIXED);
}

const FIXED: [i32; 8] = [19, 21, 37, 62, 67, 77, 86, 131];

#[tokio::test]
async fn replays_follow_their_conversation_into_one_file() {
    let (mut talks, mut roots) = (Vec::new(), HashMap::new());
    for n in 0..120 {
        let root = format!("talk-{n}");
        let mut first = Talk::new(&root);
        first.says("question", "right", USUAL);
        first.rates(true);
        first.ranks("question", &[("kept", 2.0), ("dropped", 1.0)]);
        let mut again = Talk::new(&format!("again-{n}")).replaying(&first);
        again.says("question", "wrong", USUAL);
        again.rates(false);
        let mut third = Talk::new(&format!("third-{n}")).replaying(&again);
        third.says("question", "also right", USUAL);
        for talk in [&first, &again, &third] {
            let episode = &talk.seen.observation.episode;
            assert_eq!(episode.lineage.root, root);
            roots.insert(episode.id.clone(), root.clone());
        }
        talks.extend([first, again, third]);
    }
    for format in Format::ALL {
        let mut criteria = format.criteria();
        criteria.origins.insert(Origin::Replay);
        criteria.generation = 9;
        let again = talks.iter().map(|talk| Talk {
            seen: talk.seen.clone(),
            turn: 0,
        });
        let export = take(&criteria, again.collect(), &Shelf::default()).await;
        let made = Bundle::new(format, &export).unwrap();
        let sides = Split::ALL.map(|split| -> HashSet<String> {
            let text = &made.file(split).text;
            // Every name of an episode that stands anywhere in the file.
            let names = roots
                .iter()
                .filter(|(id, _)| text.contains(&format!("\"{id}\"")));
            names.map(|(_, root)| root.clone()).collect()
        });
        assert!(sides[0].is_disjoint(&sides[1]), "{format:?}");
        assert_eq!(sides[0].len() + sides[1].len(), 120, "{format:?}");
        assert!(!sides[1].is_empty(), "{format:?}");
        assert!(
            sides[1]
                .iter()
                .all(|root| Split::of(root) == Split::Holdout)
        );
        // The same export has the same checksums.
        assert_eq!(Bundle::new(format, &export).unwrap(), made);
    }
}

#[tokio::test]
async fn a_turn_becomes_a_prompt_with_everything_before_it() {
    let mut talk = Talk::new("tools");
    talk.turn = 1;
    talk.step(
        StepKind::Stage,
        json!({"stage": "opened", "model": MODEL, "effort": "high", "tools": ["shell"]}),
        vec![words("instructions", "be brief")],
    );
    talk.step(StepKind::Words, json!({}), vec![words("words", "list")]);
    talk.step(
        StepKind::Answer,
        json!({"request": 1, "attempt": 1, "calls": ["shell"], "call_ids": ["c1"]}),
        vec![words("answer", "looking"), words("call", r#"{"cmd":"ls"}"#)],
    );
    talk.step(
        StepKind::Tool,
        json!({"tool": "shell", "call": "c1"}),
        vec![words("result", "a.txt")],
    );
    talk.step(
        StepKind::Answer,
        json!({"request": 2, "attempt": 1, "calls": [], "call_ids": []}),
        vec![words("answer", "one file")],
    );
    talk.turn = 1;
    talk.says("more", "bad answer", USUAL);
    talk.rates(false);
    talk.says("thanks", "welcome", USUAL);
    let made = lines(&bundle(Format::Sft, vec![talk]).await);
    // What was turned down is no example, and still stands before the next one.
    assert_eq!(made.len(), 2);
    assert_eq!(
        made[0]["prompt"],
        json!([{"role": "system", "content": "be brief"}, {"role": "user", "content": "list"}])
    );
    assert_eq!(
        made[0]["completion"],
        json!([
            {"role": "assistant", "content": "looking", "tool_calls": [{"id": "c1",
                "type": "function", "function": {"name": "shell", "arguments": "{\"cmd\":\"ls\"}"}}]},
            {"role": "tool", "tool_call_id": "c1", "name": "shell", "content": "a.txt"},
            {"role": "assistant", "content": "one file"},
        ])
    );
    let prompt = made[1]["prompt"].as_array().unwrap();
    assert_eq!(prompt.len(), 8);
    assert_eq!(prompt[6]["content"], "bad answer");
}

#[tokio::test]
async fn a_summary_takes_the_place_of_what_it_covers() {
    let mut talk = Talk::new("long");
    talk.says("one", "first", USUAL);
    talk.says("two", "second", USUAL);
    talk.turn = 3;
    talk.step(
        StepKind::Compaction,
        json!({"through": 3}),
        vec![words("summary", "they began")],
    );
    talk.turn = 2;
    talk.says("three", "third", USUAL);
    let made = lines(&bundle(Format::Sft, vec![talk]).await);
    let said = |line: &Value| -> Vec<String> {
        let prompt = line["prompt"].as_array().unwrap().iter();
        prompt
            .map(|m| m["content"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(said(&made[2]), ["they began", "two", "second", "three"]);
}

/// What each message of a prompt and its completion says.
fn said(line: &Value) -> Vec<&str> {
    let both = ["prompt", "completion"].map(|part| line[part].as_array().unwrap());
    let all = both.into_iter().flatten();
    all.map(|m| m["content"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn queued_words_stand_where_the_model_got_them() {
    let mut talk = Talk::new("queue");
    let asks = |talk: &mut Talk, message: u64, text: &str| {
        talk.step(
            StepKind::Words,
            json!({"message": message}),
            vec![words("words", text)],
        );
    };
    let placed = |talk: &mut Talk, message: u64| {
        talk.step(
            StepKind::Stage,
            json!({"stage": "placed", "message": message}),
            vec![],
        );
    };
    let answers = |talk: &mut Talk, text: &str| {
        talk.step(
            StepKind::Answer,
            json!({"calls": [], "call_ids": []}),
            vec![words("answer", text)],
        );
    };
    talk.turn = 1;
    asks(&mut talk, 1, "one");
    placed(&mut talk, 1);
    asks(&mut talk, 2, "two");
    asks(&mut talk, 3, "never read");
    answers(&mut talk, "first");
    talk.turn = 2;
    placed(&mut talk, 2);
    answers(&mut talk, "second");
    let made = lines(&bundle(Format::Sft, vec![talk]).await);
    assert_eq!(said(&made[0]), ["one", "first"]);
    assert_eq!(said(&made[1]), ["one", "first", "two", "second"]);
}

#[tokio::test]
async fn a_summary_leaves_open_work_and_a_late_result_follows_its_request() {
    let mut talk = Talk::new("open");
    talk.says("one", "first", USUAL);
    talk.turn = 2;
    talk.step(StepKind::Words, json!({}), vec![words("words", "start it")]);
    let call = json!({"calls": ["build"], "call_ids": ["c1"]});
    talk.step(StepKind::Answer, call, vec![words("call", "{}")]);
    talk.step(
        StepKind::Stage,
        json!({"stage": "pending", "tool": "build", "call": "c1"}),
        vec![],
    );
    talk.step(
        StepKind::Compaction,
        json!({"through": 6, "kept": [5, 6]}),
        vec![words("summary", "they began")],
    );
    // It comes while the model writes the next answer.
    talk.step(
        StepKind::Tool,
        json!({"tool": "build", "call": "c1"}),
        vec![words("result", "built")],
    );
    talk.step(
        StepKind::Answer,
        json!({"calls": [], "call_ids": []}),
        vec![words("answer", "wait")],
    );
    talk.turn = 3;
    talk.step(
        StepKind::Words,
        json!({"brought": [8]}),
        vec![words("words", "and now")],
    );
    talk.step(
        StepKind::Answer,
        json!({"calls": [], "call_ids": []}),
        vec![words("answer", "done")],
    );
    let made = lines(&bundle(Format::Sft, vec![talk]).await);
    let pending = psys_types::PENDING_RESULT;
    assert_eq!(said(&made[1]), ["they began", "", pending, "wait"]);
    let late = "build (c1) Done\nbuilt";
    assert_eq!(
        said(&made[2]),
        ["they began", "", pending, "wait", late, "and now", "done"]
    );
}

#[tokio::test]
async fn a_summary_shortens_results_and_a_cut_answer_ends_nothing() {
    let mut talk = Talk::new("less");
    let calls = |id: &str| json!({"calls": ["read"], "call_ids": [id]});
    talk.turn = 1;
    talk.step(StepKind::Words, json!({}), vec![words("words", "read it")]);
    talk.step(StepKind::Answer, calls("c1"), vec![words("call", "{}")]);
    talk.step(
        StepKind::Tool,
        json!({"tool": "read", "call": "c1"}),
        vec![words("result", "a long page")],
    );
    talk.step(
        StepKind::Compaction,
        json!({"through": 1, "narrowed": [3]}),
        vec![words("summary", "asked to read"), words("narrowed", "a lo")],
    );
    let cut = json!({"calls": [], "call_ids": []});
    let cut = talk.step(StepKind::Answer, cut, vec![words("answer", "It sa")]);
    cut.outcome = Outcome::Cut;
    talk.says("go on", "It says more", USUAL);
    let made = lines(&bundle(Format::Sft, vec![talk]).await);
    assert_eq!(made.len(), 1);
    assert_eq!(
        said(&made[0]),
        ["asked to read", "", "a lo", "go on", "It says more"]
    );
}

#[tokio::test]
async fn a_fork_without_the_words_before_it_is_no_example() {
    let mut fork = Talk::new("fork");
    fork.turn = 1;
    fork.step(StepKind::Words, json!({}), vec![words("words", "and then")]);
    let facts = json!({"calls": [], "call_ids": [], "inherited": 6});
    fork.step(StepKind::Answer, facts, vec![words("answer", "this")]);
    assert!(lines(&bundle(Format::Sft, vec![fork]).await).is_empty());
}

#[tokio::test]
async fn two_answers_to_one_prompt_become_a_pair() {
    let mut first = Talk::new("first");
    first.says("question", "right", USUAL);
    first.rates(true);
    let mut again = Talk::new("again").replaying(&first);
    again.says("question", "wrong", USUAL);
    again.rates(false);
    let mut other = Talk::new("elsewhere");
    // The same words of another lineage are another question.
    other.says("question", "also wrong", USUAL);
    other.rates(false);
    let mut differs = Talk::new("differs").replaying(&first);
    differs.says("another question", "no", USUAL);
    differs.rates(false);
    let made = lines(&bundle(Format::Dpo, vec![first, again, other, differs]).await);
    assert_eq!(made.len(), 1);
    assert_eq!(made[0]["prompt"][0]["content"], "question");
    assert_eq!(made[0]["chosen"][0]["content"], "right");
    assert_eq!(made[0]["rejected"][0]["content"], "wrong");
}

#[tokio::test]
async fn a_ranking_gives_what_was_right_and_what_was_dropped() {
    let mut talk = Talk::new("ranks");
    talk.ranks(
        "where",
        &[("far", -4.0), ("here", 7.5), ("near", 1.0), ("here", 1.0)],
    );
    let used = talk.ranks("who", &[("a", 3.0), ("b", 2.0)]);
    // What the asker used counts for more than a score.
    used.body = Json(json!({"scores": [3.0, 2.0], "chosen": [1]}).to_string());
    talk.ranks("all the same", &[("a", 1.0), ("b", 1.0)]);
    talk.ranks("short", &[("a", 1.0), ("b", 0.0)]).body = Json(r#"{"scores":[1]}"#.into());
    let made = lines(&bundle(Format::Reranker, vec![talk]).await);
    assert_eq!(made.len(), 2);
    assert_eq!(made[0]["query"], "where");
    assert_eq!(made[0]["positive"], json!(["here"]));
    assert_eq!(made[0]["negative"], json!(["far", "near"]));
    assert_eq!(made[1]["positive"], json!(["b"]));
}

#[tokio::test]
async fn a_ranking_goes_with_the_question_that_somebody_deleted() {
    let key = SessionKey {
        owner: Owner::new("desk", "a/person", "mara").unwrap(),
        name: "a/talk".into(),
    };
    let named = |words: &str| {
        let source = journal::question(&key, words);
        let (of, hash) = journal::asked_in(&source.id).unwrap();
        assert_eq!((of, hash), (key.clone(), &*hex(&sha256(words.as_bytes()))));
        assert!(!source.id.contains(words));
        journal::original(&source, "folder")
    };
    let drop = [("here", 2.0), ("far", 1.0)];
    let mut talk = Talk::new("asks");
    for words in ["where are they", "what is my locker number"] {
        // An older collection copied the question, and this one names it.
        talk.ranks(words, &drop);
        talk.ranks(words, &drop).refs[0].target = named(words);
    }
    let mut shelf = Shelf::default();
    let Target::Original(Original::Session, source) = named("where are they") else {
        panic!("a question stands in its session");
    };
    shelf
        .found
        .insert(source.id, Found::Text("where are they".into()));
    shelf.unsaid.push("what is my locker number");
    let criteria = Format::Reranker.criteria();
    let export = take(&criteria, vec![talk], &shelf).await;
    assert_eq!(export.left_out.get(&Reason::Gone), Some(&2));
    let made = lines(&Bundle::new(Format::Reranker, &export).unwrap());
    let asked: Vec<_> = made.iter().map(|line| &line["query"]).collect();
    assert_eq!(asked, ["where are they", "where are they"]);
}

#[tokio::test]
async fn a_trajectory_keeps_the_rules_of_its_format() {
    let mut talk = Talk::new("walk");
    talk.turn = 1;
    talk.step(
        StepKind::Stage,
        json!({"stage": "opened", "model": MODEL, "effort": "", "tools": ["shell"]}),
        vec![words("instructions", "be brief")],
    );
    talk.step(StepKind::Words, json!({}), vec![words("words", "go")]);
    for request in 1..3 {
        // The provider gives both calls one name.
        talk.step(
            StepKind::Answer,
            json!({"request": request, "attempt": 1, "calls": ["shell"], "call_ids": ["c1"]}),
            vec![words("call", "[1]")],
        );
        talk.step(
            StepKind::Tool,
            json!({"tool": "shell", "call": "c1"}),
            vec![words("result", &format!("result {request}"))],
        )
        .outcome = Outcome::Failed;
    }
    talk.step(
        StepKind::Tool,
        json!({"tool": null, "call": "lost"}),
        vec![words("result", "x")],
    );
    talk.step(
        StepKind::Compaction,
        json!({"through": 1, "reason": "limit"}),
        vec![words("summary", "short")],
    );
    talk.step(StepKind::Retry, json!({"reason": "busy"}), Vec::new());
    talk.says("more", "done", USUAL);
    talk.rates(true);
    talk.ranks("q", &[("a", 1.0), ("b", 0.5)]);
    talk.step(StepKind::Screen, json!({}), Vec::new());
    let made = bundle(Format::Atif, vec![talk]).await;
    if let Some(folder) = std::env::var_os("ATIF_OUT") {
        made.save(std::path::Path::new(&folder)).unwrap();
    }
    for split in Split::ALL {
        let first = made.file(split).text.lines().next().unwrap();
        let first: Value = serde_json::from_str(first).unwrap();
        assert_eq!(first["meta"]["schema_version"], "ATIF-v2.0");
    }
    let lines = lines(&made);
    let head = lines
        .iter()
        .find(|line| line["type"] == "trajectory")
        .unwrap();
    assert_eq!(head["trajectory"]["agent"]["name"], "mara");
    assert_eq!(
        head["trajectory"]["agent"]["system_instructions"],
        "be brief"
    );
    let steps: Vec<_> = lines.iter().filter(|line| line["type"] == "step").collect();
    assert_eq!(head["trajectory"]["step_count"], steps.len());
    for (number, step) in (1..).zip(&steps) {
        assert_eq!(step["step"]["step_id"], number);
    }
    let actions = steps
        .iter()
        .flat_map(|step| step["step"]["actions"].as_array());
    let actions: Vec<_> = actions.flatten().collect();
    let names: HashSet<_> = actions
        .iter()
        .map(|one| one["action_id"].to_string())
        .collect();
    assert_eq!((actions.len(), names.len()), (3, 3));
    assert_eq!(actions[0]["output"][0]["text"], "result 1");
    assert_eq!(actions[1]["output"][0]["text"], "result 2");
    assert_eq!(actions[1]["errored"], true);
    let answer = steps
        .iter()
        .find(|step| step["step"]["metrics"].is_object())
        .unwrap();
    let metrics = &answer["step"]["metrics"];
    assert_eq!(
        (&metrics["input_tokens"], &metrics["cache_read_tokens"]),
        (&json!(15), &json!(5))
    );
    assert_eq!(metrics["duration_ms"], 500);
    assert_eq!(answer["step"]["model"]["provider"], ROUTE);
}

struct Shortest;

impl Rerank for Shortest {
    fn name(&self) -> &str {
        "shortest"
    }
    fn cap(&self) -> usize {
        9
    }
    fn reads(&self, _: &str, _: &[String]) -> bool {
        true
    }
    fn rerank<'a>(
        &'a self,
        _: &'a str,
        documents: &'a [String],
        _: Option<usize>,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Ranked>, PortError>> {
        let score = |text: &String| -(text.len() as f32);
        let ranked = documents.iter().enumerate();
        let ranked = ranked.map(|(index, text)| Ranked {
            index,
            score: score(text),
        });
        let ranked = ranked.collect();
        Box::pin(async { Ok(ranked) })
    }
}

#[tokio::test]
async fn running_a_ranking_again_gives_another_episode_of_its_lineage() {
    let mut talk = Talk::new("first");
    talk.says("hello", "hi", USUAL);
    talk.ranks("q", &[("short", 2.0), ("much longer", 1.0)]);
    talk.ranks("q", &[("short", 1.0), ("much longer", 2.0)]);
    let export = take(&Criteria::default(), vec![talk], &Shelf::default()).await;
    let run = replay::Rerun {
        name: "pilot",
        model: &Shortest,
        route: "local",
        now: At(9),
    };
    let cancel = Cancel::default();
    let batch = run.rank(&export.examples[0], &cancel).await.unwrap();
    assert_eq!(run.rank(&export.examples[0], &cancel).await.unwrap(), batch);
    let seen = &batch.observations[0];
    let lineage = &seen.episode.lineage;
    assert_eq!((lineage.origin, lineage.generation), (Origin::Replay, 1));
    assert_eq!(lineage.replay_of.as_deref(), Some("first"));
    assert_eq!(lineage.root, "first");
    assert_ne!(seen.episode.id, "first");
    assert!(seen.steps.iter().all(Step::complete));
    let said: Vec<_> = batch.signals.iter().map(|one| &one.reaction).collect();
    assert_eq!(said, [&Reaction::Verified, &Reaction::Rejected]);
    // A ranking keeps its step when another one is gone at the next try.
    let mut fewer = export.examples[0].clone();
    let first = fewer
        .steps
        .iter()
        .position(|told| told.step.kind == StepKind::Ranking);
    fewer.steps.remove(first.unwrap());
    let later = run.rank(&fewer, &cancel).await.unwrap();
    assert_eq!(later.observations[0].steps, seen.steps[1..]);
    assert_eq!(later.signals, batch.signals[1..]);
}

/// A conversation as the runtime writes it, with the hash of each request.
fn journal_of(format: psys_types::Format) -> (SessionKey, Vec<Item>) {
    let key = SessionKey {
        owner: Owner::new("desk", "person", "mara").unwrap(),
        name: "talk".into(),
    };
    let mut items: Vec<Item> = Vec::new();
    let push = |items: &mut Vec<Item>, run: u64, event: Entry| {
        let seq = items.len() as u64 + 1;
        items.push(Item {
            seq,
            revision: 1,
            at: At(seq),
            run: RunId(run),
            event,
        });
    };
    let opening = Opening {
        affinity: key.clone(),
        format,
        model: MODEL.into(),
        effort: "low".into(),
        thinking: None,
        max_output: 10,
        lane: Lane("lane".into()),
        fixed: "be brief".into(),
        tail: String::new(),
        tools: vec![],
        shape: None,
        grant: ChildGrant {
            tools: Vec::new(),
            folder: "/work".into(),
            limits: Limits {
                turns: 1,
                retries: 1,
                deaths: 1,
                all_deaths: 1,
                ms: 1,
            },
        },
        parent: None,
    };
    push(&mut items, 1, Entry::Opened(Box::new(opening)));
    for (turn, text) in [(1, "one"), (2, "two")] {
        let message = Message {
            id: MessageId(turn),
            delivery: Delivery::Immediate,
            text: text.into(),
            files: Vec::new(),
            speaker: None,
        };
        push(&mut items, turn, Entry::Words(message));
        push(&mut items, turn, Entry::Placed(MessageId(turn)));
        let (format, request, reset) = psys_outlets::replay::replay(&key, &items).unwrap();
        let wire = encode(&request, format, "who", None, Dialect::Direct).unwrap();
        let attempt = Attempt {
            rejected: false,
            request: turn,
            attempt: 1,
            model: MODEL,
            format,
            sent_ms: turn,
            first_piece_ms: Some(turn),
            ended_ms: turn + 1,
            reset,
        };
        let receipt = usage::receipt_after(attempt, &wire, Usage::default(), None);
        push(&mut items, turn, Entry::Used(Box::new(receipt)));
        let answer = Answer {
            blocks: vec![Block::Text(format!("answer {turn}"))],
            end: Some(Stop::Done),
            native_stop: None,
        };
        let answer = Entry::Answer {
            request: turn,
            attempt: 1,
            answer,
        };
        push(&mut items, turn, answer);
    }
    (key, items)
}

#[test]
fn a_journal_tells_the_request_that_its_receipt_is_about() {
    for format in [psys_types::Format::Responses, psys_types::Format::Messages] {
        let (key, mut items) = journal_of(format);
        let receipt = |items: &[Item], seq: u64| {
            let Entry::Used(receipt) = &items[seq as usize - 1].event else {
                panic!("no receipt");
            };
            receipt.front
        };
        let dialects = [Dialect::Client, Dialect::Direct];
        let front = |items: &[Item], seq| {
            let sender = journal::Sender {
                affinity: "who",
                dialects: &dialects,
                guide: &|_| {},
            };
            journal::front(&key, items, seq, &sender)
        };
        for seq in [4, 8] {
            let Found::Text(text) = front(&items, seq) else {
                panic!("no request");
            };
            assert_eq!(sha256(text.as_bytes()), receipt(&items, seq), "{format:?}");
        }
        assert_eq!(front(&items, 2), Found::Here);
        // Somebody wrote other words into the first message.
        let Entry::Words(message) = &mut items[1].event else {
            panic!("no words");
        };
        message.text = "forged".into();
        for seq in [4, 8] {
            let Found::Text(text) = front(&items, seq) else {
                panic!("no request");
            };
            assert!(text.contains("forged"));
            assert_ne!(sha256(text.as_bytes()), receipt(&items, seq));
        }
    }
}
