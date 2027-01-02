// SPDX-License-Identifier: AGPL-3.0-only
//! Compares what can order memories, on the same questions and candidates.
//! The questions were written before any model saw them.
use super::super::*;
use psys_cognition::mind::{
    claim::{Moment, Ref},
    ports::{Batch, Embed, Item, Mark, RankJudge, Said, Use, View},
    recall::{MemoryView, Status, Support, recall},
};
use psys_embed::{DEFAULT_EMBED, DEFAULT_JUDGE, LocalEmbed, LocalJudge, PREVIOUS_JUDGE};
use psys_mock_gateway::{MockGateway, Reply};
use psys_outlets::{Owner, budget, receipt::LaneReceipt};
use serde::Deserialize;
use std::{path::PathBuf, sync::Mutex, time::Instant};

#[derive(Deserialize)]
struct Set {
    memories: Vec<Memory>,
    questions: Vec<Asked>,
}

#[derive(Deserialize)]
struct Memory {
    id: String,
    speaker: String,
    text: String,
}

#[derive(Deserialize)]
struct Asked {
    kind: String,
    question: String,
    /// `None` if no memory has anything to do with it.
    answer: Option<String>,
}

/// One question and its vector.
struct Case {
    asked: Asked,
    vector: Vec<f32>,
    answer: Option<Item>,
}

/// The index of a conversation with every memory in it.
struct Bench {
    view: MemoryView,
    owner: Owner,
    floor: Option<f32>,
    cases: Vec<Case>,
}

/// What recall made of one question.
struct Outcome {
    /// The place of the answer, if there is one. Behind everything if it is gone.
    place: Option<usize>,
    /// The best score. `None` if the order of the search stood.
    top: Option<f32>,
    /// Memories that recall still takes for an answer.
    kept: usize,
    took: Duration,
}

/// The place of an answer that recall did not find at all.
const NOWHERE: usize = 100;

fn cache() -> PathBuf {
    std::env::var_os("PSYCHE_EMBED_CACHE").unwrap().into()
}

impl Bench {
    async fn open() -> Self {
        let set: Set = serde_json::from_str(include_str!("paired.json")).unwrap();
        let embed = LocalEmbed::open(&cache(), DEFAULT_EMBED).unwrap();
        let none = Cancel::default();
        let source = |id: &str| Ref {
            id: id.into(),
            revision: 1,
        };
        let texts: Vec<_> = set.memories.iter().map(|one| one.text.clone()).collect();
        let rows = embed.embed(&texts, Use::Stored, &none).await.unwrap();
        // Each was said in a conversation of its own, an hour after the last one.
        let said = (1..).zip(set.memories).map(|(n, memory)| Said {
            source: source(&memory.id),
            of: None,
            utc_offset_min: None,
            session: memory.id,
            place: 1,
            speaker: memory.speaker,
            person: false,
            other: false,
            at: Moment(n * 3_600_000),
            text: memory.text,
        });
        let batch = Batch {
            said: said.zip(rows).collect(),
            upto: Mark {
                record: 1,
                withdrawal: 0,
            },
            ..Batch::default()
        };
        let owner = Owner::new("p", "me", "agent").unwrap();
        let view = MemoryView::default();
        view.apply(&owner, &batch).await.unwrap();
        let most = std::env::var("PAIRED_QUESTIONS").ok();
        let most = most.map_or(usize::MAX, |most| most.parse().unwrap());
        let mut cases = Vec::new();
        for asked in set.questions.into_iter().take(most) {
            let question = [asked.question.clone()];
            let mut vector = embed.embed(&question, Use::Asked, &none).await.unwrap();
            cases.push(Case {
                answer: asked.answer.as_deref().map(|id| Item::Said(source(id))),
                vector: vector.remove(0),
                asked,
            });
        }
        let floor = embed.floor();
        Self {
            view,
            owner,
            floor,
            cases,
        }
    }

    /// Every question through recall as a session asks it, with its time limit.
    /// Without `meaning`, only words and links find anything.
    async fn run(&self, judge: Option<&dyn Judge>, meaning: bool) -> Vec<Outcome> {
        let mut outcomes = Vec::new();
        for case in &self.cases {
            let now = Moment(1_000 * 3_600_000);
            let mut query = Query::new(&self.owner, &case.asked.question, now);
            if meaning {
                query.vector = &case.vector;
                query.floor = self.floor;
            }
            query.judge = judge;
            let started = Instant::now();
            let found = recall(&self.view, &query).await.unwrap().ranking;
            let took = started.elapsed();
            let place = |answer: &Item| found.hits.iter().position(|hit| hit.item == *answer);
            outcomes.push(Outcome {
                place: (case.answer.as_ref())
                    .map(|answer| place(answer).map_or(NOWHERE, |place| place + 1)),
                top: (found.judge == Some(Status::Complete)).then(|| {
                    let scores = found.hits.iter().filter_map(|hit| hit.judged);
                    scores.fold(f32::NEG_INFINITY, f32::max)
                }),
                kept: found.hits.len(),
                took,
            });
        }
        outcomes
    }
}

/// The mean of one divided by the place of the answer.
fn quality<'a>(outcomes: impl Iterator<Item = &'a Outcome>) -> f64 {
    let places: Vec<_> = outcomes.filter_map(|outcome| outcome.place).collect();
    places.iter().map(|place| 1.0 / *place as f64).sum::<f64>() / places.len() as f64
}

fn report(name: &str, cases: &[Case], outcomes: &[Outcome]) {
    let places: Vec<_> = outcomes.iter().filter_map(|one| one.place).collect();
    let within = |most| places.iter().filter(|place| **place <= most).count();
    let mut times: Vec<_> = outcomes.iter().map(|one| one.took.as_millis()).collect();
    times.sort_unstable();
    // Recall asks no judge then.
    let empty = outcomes.iter().filter(|one| one.kept == 0).count();
    let scored = outcomes.iter().filter(|one| one.top.is_some()).count();
    println!(
        "{name}: first {}/{all}, in three {}/{all}, mean reciprocal place {:.3}, scored {scored}/{} and found nothing for {empty}, {} ms half, {} ms most",
        within(1),
        within(3),
        quality(outcomes.iter()),
        outcomes.len(),
        times[times.len() / 2],
        times[times.len() - 1],
        all = places.len(),
    );
    for kind in ["synonym", "particle", "speaker", "english", "mixed"] {
        let of = cases.iter().zip(outcomes);
        let of = of.filter(|(case, _)| case.asked.kind == kind);
        print!("  {kind} {:.3}", quality(of.map(|(_, outcome)| outcome)));
    }
    // How often a question with an answer has a better best score than one without.
    let tops = |has: bool| -> Vec<f32> {
        let of = outcomes.iter().filter(|one| one.place.is_some() == has);
        of.filter_map(|one| one.top).collect()
    };
    let (with, without) = (tops(true), tops(false));
    let wins = with
        .iter()
        .flat_map(|a| without.iter().map(move |b| (a, b)));
    let wins: f64 = wins
        .map(|(a, b)| {
            if a == b {
                0.5
            } else {
                f64::from(u8::from(a > b))
            }
        })
        .sum();
    let none: Vec<_> = outcomes.iter().filter(|one| one.place.is_none()).collect();
    println!(
        "\n  nothing fits: tells it apart {:.3}, keeps {:.1} memories",
        wins / (with.len() * without.len()) as f64,
        none.iter().map(|one| one.kept).sum::<usize>() as f64 / none.len() as f64,
    );
}

/// In how many questions the first is better, the same and worse.
fn against(a: &[Outcome], b: &[Outcome]) -> [usize; 3] {
    let mut counts = [0; 3];
    for (a, b) in a.iter().zip(b) {
        if let (Some(a), Some(b)) = (a.place, b.place) {
            counts[match a.cmp(&b) {
                std::cmp::Ordering::Less => 0,
                std::cmp::Ordering::Equal => 1,
                std::cmp::Ordering::Greater => 2,
            }] += 1;
        }
    }
    counts
}

fn local(id: &str) -> Arc<dyn Judge> {
    Arc::new(RankJudge(Arc::new(LocalJudge::open(&cache(), id).unwrap())))
}

/// No usual judge, because nothing here asks one.
struct Free;

impl JudgmentProvider for Free {
    fn model_path(&self) -> &str {
        "none"
    }
    fn batch_cap(&self) -> std::num::NonZeroUsize {
        std::num::NonZeroUsize::MIN
    }
    fn send<'a>(
        &'a self,
        _: &'a [psys_outlets::judgment::JudgmentQuestion],
        _: &'a Cancel,
    ) -> BoxFuture<'a, psys_outlets::judgment::JudgmentResponse> {
        panic!("a slow model never orders memories")
    }
}

/// Each question is capped as a whole, see [`Capped`].
impl Allowance for Free {
    fn admit(
        self: Arc<Self>,
        _: budget::Task,
    ) -> Result<Box<dyn budget::Settle>, budget::Deferred> {
        struct Done;
        impl budget::Settle for Done {
            fn settle(self: Box<Self>, _: budget::Charge, _: budget::Completion) {}
        }
        Ok(Box::new(Done))
    }
}

/// The most sends that one question leads to, retries among them.
const TRIES: usize = 3;

/// Every send of all runs, and how many there may be.
struct Book {
    most: usize,
    sends: Mutex<Vec<LaneReceipt>>,
}

impl Book {
    fn new(most: usize) -> Arc<Self> {
        let sends = Mutex::default();
        Arc::new(Self { most, sends })
    }

    /// Two runs with one send for each question, and a quarter more for retries.
    fn of(cases: &[Case]) -> Arc<Self> {
        Self::new(cases.len() * 5 / 2 + TRIES)
    }
}

/// Ends the whole comparison before a question that could pass the cap. The
/// pass stops asking its allowance once a reply says that nobody is billed, and
/// its receipts name no cost, so this counts every send instead.
struct Capped {
    judge: Arc<dyn Judge>,
    book: Arc<Book>,
}

impl Judge for Capped {
    fn score<'a>(
        &'a self,
        _: &'a str,
        _: &'a [String],
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<f32>, PortError>> {
        panic!("recall always sends its context")
    }

    fn candidate_limit(&self) -> usize {
        self.judge.candidate_limit()
    }

    fn reads(&self, question: &str, passages: &[Passage]) -> bool {
        self.judge.reads(question, passages)
    }

    fn score_recall<'a>(
        &'a self,
        query: &'a Query<'_>,
        passages: &'a [Passage],
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<RecallScore>, PortError>> {
        let sent = self.book.sends.lock().unwrap().len();
        assert!(sent + TRIES <= self.book.most, "the cap ended the run");
        self.judge.score_recall(query, passages, sources)
    }
}

/// As a session puts it together. A pass of its own knows no earlier answer.
fn behind(pass: &Pass, local: Option<Arc<dyn Judge>>, book: &Arc<Book>) -> Arc<dyn Judge> {
    let sends = book.clone();
    let receipts = Arc::new(move |receipt| sends.sends.lock().unwrap().push(receipt));
    let judge = pass
        .judge(
            Arc::new(Free),
            Arc::new(Free),
            receipts,
            &psys_model::stencil::Notice::new(|_| {}),
        )
        .unwrap();
    let models = RecallModels {
        judge: local,
        ..RecallModels::default()
    };
    Arc::new(Capped {
        judge: pass.rerank(models, judge, None).judge.unwrap(),
        book: book.clone(),
    })
}

/// Retries count too, and another run shares what is left.
#[tokio::test]
async fn the_cap_ends_every_run_before_it_is_passed() {
    let server = MockGateway::answering(|_| Reply::Status(503, "{}".into()));
    let pass = || {
        let url = server.base_url();
        let set = [(KEYS[1], super::VALUE), ("STENCIL_CLOUD_URL", &*url)];
        super::read(&set).ok().unwrap().unwrap()
    };
    let book = Book::new(TRIES);
    let ask = |judge: Arc<dyn Judge>| {
        tokio::spawn(async move {
            let owner = Owner::new("a", "b", "c").unwrap();
            let passages = [Passage {
                text: "The cat sleeps.".into(),
                support: Support::Itself,
            }];
            let mut query = Query::new(&owner, "Who sleeps?", Moment(1));
            query.score_by = Some(Instant::now() + std::time::Duration::from_secs(5));
            judge.score_recall(&query, &passages, &[]).await.is_ok()
        })
    };
    assert!(!ask(behind(&pass(), None, &book)).await.unwrap());
    let sent = server.requests().len();
    assert!((2..=TRIES).contains(&sent), "{sent}");
    assert_eq!(book.sends.lock().unwrap().len(), sent);
    for _ in 0..2 {
        assert!(
            ask(behind(&pass(), None, &book))
                .await
                .unwrap_err()
                .is_panic()
        );
    }
    assert_eq!(server.requests().len(), sent);
}

/// `PAIRED_QUESTIONS` asks only the first few, for a trial. With a key the real
/// pass gets two requests for each question, and [`Capped`] bounds the retries.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the local models and the previous reranker in PSYCHE_EMBED_CACHE, and asks the OMP Pass if it has a key"]
async fn the_pass_and_the_local_model_order_the_same_memories() {
    let bench = Bench::open().await;
    let cases = &bench.cases;
    let words = bench.run(None, false).await;
    report("search without a model", cases, &words);
    let search = bench.run(None, true).await;
    report("search without a judge", cases, &search);
    let previous = bench.run(Some(&*local(PREVIOUS_JUDGE)), true).await;
    report(PREVIOUS_JUDGE, cases, &previous);
    let own = local(DEFAULT_JUDGE);
    let alone = bench.run(Some(&*own), true).await;
    report(DEFAULT_JUDGE, cases, &alone);
    println!("  against search alone {:?}", against(&alone, &search));
    println!(
        "  against the previous one {:?}",
        against(&alone, &previous)
    );

    // Nobody listens there, as on a computer without a network.
    let away = super::read(&[
        (KEYS[1], super::VALUE),
        ("STENCIL_CLOUD_URL", "http://127.0.0.1:1"),
    ]);
    let away = behind(
        &away.ok().unwrap().unwrap(),
        Some(own.clone()),
        &Book::of(cases),
    );
    let offline = bench.run(Some(&*away), true).await;
    report(
        "the pass without a network, then the local model",
        cases,
        &offline,
    );
    for (offline, alone) in offline.iter().zip(&alone) {
        assert_eq!(offline.top, alone.top);
        assert_eq!(offline.place, alone.place);
    }

    let real = || {
        let keychain = || accessory::in_keychain(ACCOUNT);
        Pass::read(|name| std::env::var_os(name), &keychain).unwrap()
    };
    let Some(pass) = real() else {
        println!("the real pass was not asked, because there is no key");
        return;
    };
    let book = Book::of(cases);
    let cloud = bench.run(Some(&*behind(&pass, None, &book)), true).await;
    report("the pass alone", cases, &cloud);
    println!("  against the local model {:?}", against(&cloud, &alone));
    let pass = real().unwrap();
    let both = bench
        .run(Some(&*behind(&pass, Some(own), &book)), true)
        .await;
    report("the pass, then the local model", cases, &both);
    println!("  against the local model {:?}", against(&both, &alone));
    let book = book.sends.lock().unwrap();
    let costs: Vec<f64> = (book.iter())
        .filter_map(|one| one.cost_usd.as_ref()?.parse().ok())
        .collect();
    println!(
        "{} requests, {} receipts with a cost, {:.4} dollars in those",
        book.len(),
        costs.len(),
        costs.iter().sum::<f64>().abs(),
    );
}
