// SPDX-License-Identifier: AGPL-3.0-only
//! Needs a disposable PostgreSQL 18 in `PSYCHE_RECOVERY_TEST_URL`.
use psys_corpus::{
    Batch, Fault, Store,
    dataset::{Format, Split},
    export::{Criteria, Export, Found, Originals, Reason},
    hex, replay, sha256,
};
use psys_corpus_pg::{Archive, PgCorpus};
use psys_outlets::{
    At, BoxFuture, Cancel, Owner, PortError,
    corpus::*,
    outlets::SourceRef,
    rerank::{Ranked, Rerank},
};
use psys_storage::{
    large_files::LargeFiles,
    recovery::{Ledger, Plan},
    schema,
};
use psys_types::Json;
use std::{
    collections::HashMap,
    sync::atomic::{AtomicU32, Ordering},
    time::SystemTime,
};
use tokio_postgres::{Client, Config, NoTls};

static NEXT: AtomicU32 = AtomicU32::new(0);

async fn connect(config: &Config) -> Client {
    let (client, driver) = config.connect(NoTls).await.unwrap();
    tokio::spawn(driver);
    client
}

/// Runs in a database of its own, with a login of the same name that owns nothing.
async fn database<F: Future<Output = ()> + Send + 'static>(test: impl FnOnce(Config, String) -> F) {
    let url = std::env::var("PSYCHE_RECOVERY_TEST_URL").expect("disposable PostgreSQL 18");
    let mut config: Config = url.parse().unwrap();
    let admin = connect(&config).await;
    let stamp = SystemTime::UNIX_EPOCH.elapsed().unwrap().as_nanos();
    let name = format!("corpus_{stamp}_{}", NEXT.fetch_add(1, Ordering::Relaxed));
    for sql in [
        format!("CREATE DATABASE {name}"),
        format!("CREATE ROLE {name} LOGIN"),
    ] {
        admin.batch_execute(&sql).await.unwrap();
    }
    config.dbname(&name);
    let result = tokio::spawn(test(config, name.clone())).await;
    for sql in [
        format!("DROP DATABASE {name} WITH (FORCE)"),
        format!("DROP ROLE {name}"),
    ] {
        admin.batch_execute(&sql).await.unwrap();
    }
    result.unwrap();
}

fn owner(person: &str) -> Owner {
    Owner::new("desk", person, "agent").unwrap()
}

fn step(episode: &str, position: u64, kind: StepKind, route: Option<&str>) -> Step {
    let line = SourceRef {
        id: format!("line/{episode}/{position}/0"),
        revision: 1,
    };
    Step {
        address: Address {
            stream: episode.into(),
            position,
            revision: 1,
        },
        module: Module::Icarus,
        kind,
        turn: Some(position / 10),
        call: route.map(|route| Called::new(Some(route), Some("some-model"))),
        outcome: Outcome::Done,
        body: Json(r#"{"chars":3}"#.into()),
        refs: vec![Reference {
            role: "words".into(),
            target: Target::Original(Original::Session, line),
        }],
        at: At(1_000 + position),
    }
}

fn seen(id: &str, person: &str, lineage: Lineage, steps: Vec<Step>) -> Observation {
    Observation {
        episode: Episode {
            id: id.into(),
            owner: owner(person),
            module: Module::Icarus,
            kind: EpisodeKind::Conversation,
            lineage,
            at: At(1_000),
        },
        steps,
    }
}

fn talk(id: &str, route: &str) -> Observation {
    let steps = vec![
        step(id, 1, StepKind::Words, None),
        step(id, 2, StepKind::Model, Some(route)),
        step(id, 3, StepKind::Answer, None),
    ];
    seen(id, "person", Lineage::top(id, Origin::Person), steps)
}

fn batch(observations: Vec<Observation>) -> Batch {
    Batch {
        observations,
        signals: Vec::new(),
    }
}

/// Every address has words, apart from what is said here.
#[derive(Default)]
struct Shelf(HashMap<String, Found>);

impl Originals for Shelf {
    fn find<'a>(&'a self, _: Original, source: &'a SourceRef) -> BoxFuture<'a, Found> {
        let other = || Found::Text(format!("words at {}", source.id));
        let found = self.0.get(&source.id).cloned().unwrap_or_else(other);
        Box::pin(async { found })
    }
}

async fn count(db: &Client, table: &str) -> i64 {
    let sql = format!("SELECT count(*) FROM psyche_corpus.{table}");
    db.query_one(&*sql, &[]).await.unwrap().get(0)
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn the_same_step_goes_in_once_and_a_changed_one_is_noticed() {
    database(|config, _| async move {
        let corpus = PgCorpus::new(config.clone());
        let mut first = talk("a", "codex");
        first.steps[0].refs.push(Reference {
            role: "prompt".into(),
            target: Target::Text("long \0 text".into()),
        });
        let mut again = first.clone();
        again.steps[2].body = Json(r#"{"chars":4, "nul":"\u0000"}"#.into());
        let kept = corpus.keep(&batch(vec![first.clone()])).await.unwrap();
        assert_eq!((kept.added, kept.known, kept.differs), (3, 0, 0));
        let kept = corpus
            .keep(&batch(vec![first.clone(), again]))
            .await
            .unwrap();
        assert_eq!((kept.added, kept.known, kept.differs), (0, 6, 1));
        assert_eq!(corpus.reached("a").await.unwrap().unwrap().position, 3);
        assert_eq!(corpus.reached("b").await.unwrap(), None);
        // The text of a second step is there already.
        let mut other = talk("b", "codex");
        other.steps[0].refs.clone_from(&first.steps[0].refs);
        corpus.keep(&batch(vec![other])).await.unwrap();
        let db = connect(&config).await;
        assert_eq!(count(&db, "blobs").await, 1);
        let mut archive = Archive::open(&config).await.unwrap();
        let export = archive
            .export(&Criteria::default(), &Shelf::default())
            .await;
        let words = &export.unwrap().examples[0].steps[0].words;
        assert_eq!(words[1].as_deref(), Some("long \0 text"));
    })
    .await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_row_that_can_never_go_in_says_so() {
    database(|config, _| async move {
        let corpus = PgCorpus::new(config.clone());
        // The port asks for a route, and so does the table.
        let bad = step("a", 1, StepKind::Model, None);
        let bad = seen("a", "person", Lineage::top("a", Origin::Person), vec![bad]);
        let refused = corpus.keep(&batch(vec![bad])).await;
        assert!(matches!(refused, Err(Fault::Refused(_))), "{refused:?}");
        corpus.keep(&batch(vec![talk("a", "codex")])).await.unwrap();
        let mut nowhere = config;
        nowhere.dbname("no_such_database");
        let gone = PgCorpus::new(nowhere).reached("a").await;
        assert!(matches!(gone, Err(Fault::Unavailable(_))), "{gone:?}");
    })
    .await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_login_of_an_agent_adds_and_reads_nothing() {
    database(|config, name| async move {
        let mut archive = Archive::open(&config).await.unwrap();
        let mut own = config.clone();
        own.user(&name);
        let agent = connect(&own).await;
        let tables = [
            "scopes",
            "blobs",
            "episodes",
            "steps",
            "refs",
            "signals",
            "datasets",
            "migrations",
        ];
        let blind = async |when: &str| {
            for table in tables {
                let sql = format!("SELECT * FROM psyche_corpus.{table}");
                let read = agent.query(&*sql, &[]).await;
                assert!(read.is_err(), "{table} can be read {when}");
            }
        };
        blind("before the grant").await;
        archive.grant(&name).await.unwrap();
        let corpus = PgCorpus::granted(own);
        let mut told = batch(vec![talk("a", "codex")]);
        told.signals
            .push(Signal::feedback("a", None, true, None, At(5)));
        told.observations[0].steps[0].refs.push(Reference {
            role: "prompt".into(),
            target: Target::Text("text".into()),
        });
        assert_eq!(corpus.keep(&told).await.unwrap().added, 4);
        assert_eq!(corpus.keep(&told).await.unwrap().known, 4);
        assert_eq!(corpus.reached("a").await.unwrap().unwrap().position, 3);
        blind("after the grant").await;
        for sql in [
            "UPDATE psyche_corpus.signals SET good=false",
            "DELETE FROM psyche_corpus.steps",
            "INSERT INTO psyche_corpus.scopes VALUES ('\\x00','a','b','c') RETURNING *",
        ] {
            assert!(agent.batch_execute(sql).await.is_err(), "{sql}");
        }
        // Row security holds nobody who is above it.
        let above = config.get_user().unwrap();
        assert!(archive.grant(above).await.is_err());
    })
    .await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn one_collection_gives_each_set_of_criteria_its_own_result() {
    database(|config, _| async move {
        let corpus = PgCorpus::new(config.clone());
        let mut mixed = talk("b", "codex");
        mixed
            .steps
            .push(step("b", 11, StepKind::Model, Some("stencil")));
        mixed.steps.push(step("b", 12, StepKind::Answer, None));
        let all = batch(vec![talk("a", "stencil"), mixed]);
        corpus.keep(&all).await.unwrap();
        let mut archive = Archive::open(&config).await.unwrap();
        let originals = Shelf::default();
        let every = Criteria::default();
        let only = Criteria {
            routes: Some(["codex".to_owned()].into()),
            ..Criteria::default()
        };
        let whole = archive.export(&every, &originals).await.unwrap();
        let part = archive.export(&only, &originals).await.unwrap();
        assert_eq!((whole.examples.len(), whole.steps()), (2, 8));
        // The whole turn stays out if the route of its call is not allowed.
        assert_eq!((part.examples.len(), part.steps()), (1, 3));
        assert_eq!(part.left_out[&Reason::Route], 5);
        assert_eq!(archive.export(&every, &originals).await.unwrap(), whole);
        let first = archive.freeze("set", &every, &whole).await.unwrap();
        let second = archive.freeze("set", &only, &part).await.unwrap();
        assert_eq!((first.version, second.version), (1, 2));
        assert_ne!(first.fingerprint, second.fingerprint);
        let db = connect(&config).await;
        assert_eq!(count(&db, "steps").await, 8);
        let mut lines = Vec::new();
        part.write(&mut lines).unwrap();
        let line: serde_json::Value = serde_json::from_slice(&lines).unwrap();
        assert_eq!(line["steps"][1]["route"], "codex");
        assert_eq!(line["steps"][0]["refs"][0]["words"], "words at line/b/1/0");
    })
    .await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_deleted_original_leaves_the_record_and_an_empty_address() {
    database(|config, _| async move {
        let corpus = PgCorpus::new(config.clone());
        corpus.keep(&batch(vec![talk("a", "codex")])).await.unwrap();
        let mut archive = Archive::open(&config).await.unwrap();
        let originals = Shelf(HashMap::from([
            ("line/a/1/0".to_owned(), Found::Gone),
            ("line/a/3/0".to_owned(), Found::Changed),
        ]));
        let export = archive.export(&Criteria::default(), &originals).await;
        let export = export.unwrap();
        assert_eq!(export.steps(), 1);
        assert_eq!(export.left_out[&Reason::Gone], 1);
        assert_eq!(export.left_out[&Reason::Changed], 1);
        let db = connect(&config).await;
        assert_eq!(count(&db, "steps").await, 3);
        assert_eq!(count(&db, "refs").await, 3);
    })
    .await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_replay_links_to_the_work_of_a_person_and_stays_apart_from_it() {
    database(|config, _| async move {
        let corpus = PgCorpus::new(config.clone());
        let first = talk("a", "codex");
        let mut again = talk("b", "codex");
        again.episode.lineage = first.episode.lineage.replayed("a");
        let mut child = talk("c", "codex");
        child.episode.lineage = Lineage {
            origin: Origin::Agent,
            ..first.episode.lineage.clone()
        };
        let apart = talk("d", "codex");
        corpus
            .keep(&batch(vec![first, again, child, apart]))
            .await
            .unwrap();
        let mut archive = Archive::open(&config).await.unwrap();
        let originals = Shelf::default();
        let ids = |export: &psys_corpus::export::Export| -> Vec<_> {
            let examples = export.examples.iter();
            examples.map(|one| one.episode.id.clone()).collect()
        };
        let people = archive.export(&Criteria::default(), &originals).await;
        assert_eq!(ids(&people.unwrap()), ["a", "c", "d"]);
        let replays = Criteria {
            origins: [Origin::Replay].into(),
            generation: 1,
            ..Criteria::default()
        };
        let replays = archive.export(&replays, &originals).await.unwrap();
        assert_eq!(ids(&replays), ["b"]);
        let lineage = &replays.examples[0].episode.lineage;
        assert_eq!(lineage.replay_of.as_deref(), Some("a"));
        // The whole lineage goes at once, and nothing else does.
        let gone = archive.forget_root("a").await.unwrap();
        assert_eq!((gone.episodes, gone.steps), (3, 9));
        let left = archive.export(&Criteria::default(), &originals).await;
        assert_eq!(ids(&left.unwrap()), ["d"]);
    })
    .await;
}

/// What each module has to tell, with the kind of step that is usual for it.
const TOLD: [(Module, StepKind); 12] = [
    (Module::Product, StepKind::Stage),
    (Module::Icarus, StepKind::Tool),
    (Module::Daedalus, StepKind::Stage),
    (Module::Clotho, StepKind::Decision),
    (Module::Lachesis, StepKind::Judgment),
    (Module::Atropos, StepKind::Decision),
    (Module::Mnemosyne, StepKind::Stage),
    (Module::Themis, StepKind::Judgment),
    (Module::Rhea, StepKind::Embedding),
    (Module::Theia, StepKind::Screen),
    (Module::Phoebe, StepKind::Stage),
    (Module::Tethys, StepKind::Message),
];

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn all_twelve_modules_come_back_as_they_were_told() {
    database(|config, _| async move {
        let modules: std::collections::BTreeSet<_> = TOLD.iter().map(|told| told.0).collect();
        assert_eq!(modules, Module::ALL.iter().copied().collect());
        let told = TOLD.iter().map(|(module, kind)| {
            let id = module.name();
            let mut one = step(id, 1, *kind, kind.asks_a_model().then_some("local"));
            one.module = *module;
            let mut seen = seen(id, "person", Lineage::top(id, Origin::Person), vec![one]);
            seen.episode.module = *module;
            seen
        });
        let told: Vec<_> = told.collect();
        let corpus = PgCorpus::new(config.clone());
        let kept = corpus.keep(&batch(told.clone())).await.unwrap();
        assert_eq!((kept.added, kept.differs), (12, 0));
        let mut archive = Archive::open(&config).await.unwrap();
        let all = everything(&mut archive).await;
        assert_eq!(all.examples.len(), 12);
        for seen in &told {
            let back = all.examples.iter().find(|one| one.episode == seen.episode);
            assert_eq!(back.unwrap().steps[0].step, seen.steps[0]);
            // One module alone can be taken out as well.
            let criteria = Criteria {
                modules: [seen.episode.module].into(),
                ..Criteria::default()
            };
            let one = archive.export(&criteria, &Shelf::default()).await.unwrap();
            assert_eq!(one.steps(), 1);
        }
        // The table asks an embedding and a ranking for who answered as well.
        let db = connect(&config).await;
        let nameless = "UPDATE psyche_corpus.steps SET model=NULL WHERE kind='embedding'";
        assert!(db.batch_execute(nameless).await.is_err());
    })
    .await;
}

fn text(role: &'static str, text: &str) -> Reference {
    Reference {
        role: role.into(),
        target: Target::Text(text.into()),
    }
}

/// The documents of a ranking with their scores.
fn ranking(episode: &str, position: u64, documents: &[(&str, f64)]) -> Step {
    let mut step = step(episode, position, StepKind::Ranking, Some("local"));
    step.module = Module::Rhea;
    step.turn = None;
    let scores: Vec<_> = documents.iter().map(|(_, score)| score).collect();
    step.body = Json(serde_json::json!({"scores": scores, "asked_by": "atropos"}).to_string());
    step.refs = vec![text("query", "where are the keys")];
    step.refs
        .extend(documents.iter().map(|(words, _)| text("candidate", words)));
    step
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_file_for_training_is_written_down_with_what_is_in_it() {
    database(|config, _| async move {
        let corpus = PgCorpus::new(config.clone());
        let mut all = Vec::new();
        for n in 0..60 {
            let id = format!("talk-{n}");
            let mut told = talk(&id, "deepseek");
            let drop = [("in the hall", 2.0), ("on the moon", -1.0)];
            told.steps.push(ranking(&id, 4, &drop));
            all.push(told);
        }
        // Their answers may teach nobody else. They are collected like any other.
        all.push(talk("closed", "codex"));
        let mut hidden = talk("hidden", "pool");
        hidden.steps[1].call = Some(Called::new(Some("pool"), Some("openai/gpt-6.2-sol")));
        all.push(hidden);
        // This one gave its work to the closed one.
        let mut gave = talk("gave", "deepseek");
        gave.steps[2].kind = StepKind::Stage;
        gave.steps[2].body = Json(r#"{"stage":"delegated","episode":"closed"}"#.into());
        all.push(gave);
        // And the request of this one is not the one in its receipt.
        let mut forged = talk("forged", "deepseek");
        let front = hex(&sha256(b"the request"));
        forged.steps[1].body = Json(format!(r#"{{"front_len":11,"front":"{front}"}}"#));
        forged.steps[1].refs = vec![text("prompt", "the Request")];
        all.push(forged);
        corpus.keep(&batch(all)).await.unwrap();
        let mut shelf = Shelf::default();
        shelf.0.insert("line/talk-7/1/0".into(), Found::Gone);

        let db = connect(&config).await;
        let before = count(&db, "steps").await;
        let mut archive = Archive::open(&config).await.unwrap();
        let folder = tempfile::tempdir().unwrap();
        for format in Format::ALL {
            // Somebody who asks for everything gets no closed answer either.
            let criteria = Criteria {
                learnable: false,
                ..format.criteria()
            };
            let first = archive.bundle("set", format, &criteria, &shelf, folder.path());
            let (note, files) = first.await.unwrap();
            let other = tempfile::tempdir().unwrap();
            let (again, same) = archive
                .bundle("set", format, &criteria, &shelf, other.path())
                .await
                .unwrap();
            assert_eq!(files, same);
            assert_eq!(again.version, note.version + 1);
            let row = db
                .query_one(
                    "SELECT format, contents, criteria, fingerprint, steps
                     FROM psyche_corpus.datasets WHERE name='set' AND version=$1",
                    &[&note.version],
                )
                .await
                .unwrap();
            assert_eq!(row.get::<_, &str>(0), format.name());
            let contents: serde_json::Value = row.get(1);
            let noted: serde_json::Value = row.get(2);
            assert_eq!(noted["learnable"], true);
            assert_eq!(row.get::<_, Vec<u8>>(3), files.fingerprint());
            assert_eq!(row.get::<_, i64>(4), i64::try_from(note.steps).unwrap());
            for (split, said) in Split::ALL.iter().zip(contents["files"].as_array().unwrap()) {
                let name = said["name"].as_str().unwrap();
                assert_eq!(name, files.file_name(*split));
                let bytes = std::fs::read(folder.path().join(name)).unwrap();
                assert_eq!(said["sha256"], hex(&sha256(&bytes)));
                assert_eq!(said["records"], files.file(*split).records);
                let text = String::from_utf8(bytes).unwrap();
                for out in ["closed", "hidden", "gave", "forged"] {
                    assert!(!text.contains(&format!("\"{out}\"")), "{format:?} {out}");
                }
                assert!(!text.contains("line/talk-7/1/0"));
            }
            // Nothing is ever written over, and no version is without its files.
            std::fs::remove_file(folder.path().join(files.file_name(Split::Train))).unwrap();
            let versions = count(&db, "datasets").await;
            let refused = archive.bundle("set", format, &criteria, &shelf, folder.path());
            assert!(refused.await.is_err());
            assert_eq!(count(&db, "datasets").await, versions);
            let left = |split| folder.path().join(files.file_name(split)).exists();
            assert_eq!(Split::ALL.map(left), [false, true]);
            if format == Format::Atif {
                assert_eq!(note.left_out["route"], 9);
                assert_eq!(note.left_out["front"], 3);
                assert_eq!(note.left_out["gone"], 1);
            }
            if format == Format::Reranker {
                let records: u64 = Split::ALL.iter().map(|s| files.file(*s).records).sum();
                assert_eq!(records, 60);
                assert!(files.file(Split::Holdout).records > 0);
            }
        }
        // The collection is what it was.
        assert_eq!(count(&db, "steps").await, before);
    })
    .await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn a_kept_text_that_was_changed_by_hand_stays_out() {
    database(|config, _| async move {
        let corpus = PgCorpus::new(config.clone());
        let documents = [("in the hall", 2.0), ("on the moon", -1.0)];
        let steps = vec![ranking("a", 1, &documents)];
        let a = seen("a", "person", Lineage::top("a", Origin::Person), steps);
        corpus.keep(&batch(vec![a])).await.unwrap();
        let db = connect(&config).await;
        db.batch_execute(
            "UPDATE psyche_corpus.blobs SET content='in the sea' WHERE content='in the hall'",
        )
        .await
        .unwrap();
        let mut archive = Archive::open(&config).await.unwrap();
        let export = everything(&mut archive).await;
        assert!(export.examples.is_empty());
        assert_eq!(export.left_out[&Reason::Altered], 1);
    })
    .await;
}

/// A model of this computer that always gives the same order and asks nobody.
struct Longest;

impl Rerank for Longest {
    fn name(&self) -> &str {
        "longest"
    }
    fn cap(&self) -> usize {
        32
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
        let places = documents.iter().enumerate();
        let ranked = places.map(|(index, text)| Ranked {
            index,
            score: text.len() as f32,
        });
        let ranked = ranked.collect();
        Box::pin(async { Ok(ranked) })
    }
}

/// Every row of the ledger and the bytes it takes, table by table.
async fn ledger(db: &Client) -> Vec<(String, i64, String)> {
    let sql = "SELECT tablename::text FROM pg_tables WHERE schemaname='psyche_seat' ORDER BY 1";
    let mut all = Vec::new();
    for row in db.query(sql, &[]).await.unwrap() {
        let table: String = row.get(0);
        let sql = format!(
            "SELECT pg_total_relation_size('psyche_seat.{table}'),
                coalesce(md5(string_agg(t::text || xmin || ctid, ',' ORDER BY ctid)), '')
             FROM psyche_seat.{table} t"
        );
        let row = db.query_one(&*sql, &[]).await.unwrap();
        all.push((table, row.get(0), row.get(1)));
    }
    all
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn rankings_run_again_become_replays_and_the_ledger_stays_as_it_is() {
    database(|config, _| async move {
        let mut db = connect(&config).await;
        let tx = db.transaction().await.unwrap();
        schema::install(&tx).await.unwrap();
        tx.commit().await.unwrap();
        db.batch_execute(
            "INSERT INTO psyche_seat.seats (name, last_record) VALUES ('pilot', 1);
             INSERT INTO psyche_seat.records
                (seat,seq,engine,owner,key,kind,at_ms,body,parents,revisions)
             SELECT id,1,'moirai','{desk,person,agent}','a','mind_claim',5,'{}','{}','{}'
             FROM psyche_seat.seats",
        )
        .await
        .unwrap();
        let corpus = PgCorpus::new(config.clone());
        // Five conversations in which recall dropped something.
        let told = (0..5).map(|n| {
            let id = format!("talk-{n}");
            let long = if n % 2 == 0 { 3.0 } else { -3.0 };
            let documents = [("in the hall", 0.5), ("under the red flower pot", long)];
            let steps = vec![ranking(&id, 1, &documents)];
            seen(&id, "person", Lineage::top(&id, Origin::Person), steps)
        });
        corpus.keep(&batch(told.collect())).await.unwrap();
        let before = ledger(&db).await;
        assert!(before.len() > 3 && before.iter().any(|(_, size, _)| *size > 0));

        let mut archive = Archive::open(&config).await.unwrap();
        let export = everything(&mut archive).await;
        let run = replay::Rerun {
            name: "pilot",
            model: &Longest,
            route: "local",
            now: At(9_000),
        };
        // A run that was cut short begins again and adds nothing twice.
        for added in [1, 0] {
            for example in &export.examples {
                let again = run.rank(example, &Cancel::default()).await.unwrap();
                assert_eq!(corpus.keep(&again).await.unwrap().added, 2 * added);
            }
        }
        assert_eq!(ledger(&db).await, before);

        let rows = db
            .query(
                "SELECT e.origin, e.replay_of, e.generation, e.root, s.kind, s.route, s.model,
                        g.kind, e.id
                 FROM psyche_corpus.episodes e
                 JOIN psyche_corpus.steps s ON s.episode=e.id
                 JOIN psyche_corpus.signals g ON g.step=s.id
                 WHERE e.replay_of IS NOT NULL ORDER BY e.replay_of",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 5);
        for (n, row) in rows.iter().enumerate() {
            let text = |at: usize| row.get::<_, String>(at);
            let id = format!("talk-{n}");
            assert_eq!((text(0), text(1)), ("replay".into(), id.clone()));
            assert_eq!((row.get::<_, i32>(2), text(3)), (1, id.clone()));
            assert_eq!(text(4), "ranking");
            assert_eq!((text(5), text(6)), ("local".into(), "longest".into()));
            let same = if n % 2 == 0 { "verified" } else { "rejected" };
            assert_eq!(text(7), same);
            assert_ne!(text(8), id);
        }
        // No text was kept a second time, and real use alone is what it was.
        assert_eq!(count(&db, "blobs").await, 3);
        let mut same = export;
        same.left_out.insert(Reason::Origin, 5);
        assert_eq!(everything(&mut archive).await, same);
    })
    .await;
}

async fn everything(archive: &mut Archive) -> Export {
    let (criteria, shelf) = (Criteria::default(), Shelf::default());
    archive.export(&criteria, &shelf).await.unwrap()
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn deleting_one_person_leaves_the_others_and_their_texts() {
    database(|config, _| async move {
        let corpus = PgCorpus::new(config.clone());
        let text = |text: &str| Reference {
            role: "prompt".into(),
            target: Target::Text(text.into()),
        };
        let mut mine = talk("a", "codex");
        mine.steps[0].refs.extend([text("shared"), text("mine")]);
        let mut yours = talk("b", "codex");
        yours.episode.owner = owner("other");
        yours.steps[0].refs.push(text("shared"));
        let mut both = batch(vec![mine, yours]);
        both.signals = ["a", "b"]
            .map(|id| Signal::feedback(id, None, true, None, At(1)))
            .into();
        corpus.keep(&both).await.unwrap();
        let mut archive = Archive::open(&config).await.unwrap();
        let gone = archive.forget_owner(&owner("person")).await.unwrap();
        assert_eq!((gone.episodes, gone.steps, gone.signals), (1, 3, 1));
        let db = connect(&config).await;
        for (table, left) in [
            ("scopes", 1),
            ("episodes", 1),
            ("steps", 3),
            ("refs", 4),
            ("blobs", 1),
            ("signals", 1),
        ] {
            assert_eq!(count(&db, table).await, left, "{table}");
        }
    })
    .await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn the_last_rating_counts_and_one_can_come_before_its_episode() {
    database(|config, _| async move {
        let corpus = PgCorpus::new(config.clone());
        let about = talk("a", "codex").steps[2].address.clone();
        let rate =
            |good, reason, at| Signal::feedback("a", Some(about.clone()), good, reason, At(at));
        let early = Batch {
            signals: vec![rate(true, None, 1), rate(false, Some("too long"), 2)],
            ..Batch::default()
        };
        corpus.keep(&early).await.unwrap();
        corpus.keep(&batch(vec![talk("a", "codex")])).await.unwrap();
        let mut archive = Archive::open(&config).await.unwrap();
        let export = archive
            .export(&Criteria::default(), &Shelf::default())
            .await;
        let example = export.unwrap().examples.remove(0);
        assert_eq!(example.signals, [rate(false, Some("too long"), 2)]);
        assert_eq!(example.json()["signals"][0]["step"], 2);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires PostgreSQL"]
async fn deleting_and_collecting_at_once_never_wait_in_a_ring() {
    database(|config, _| async move {
        let store = PgCorpus::new(config.clone());
        let sent = batch(vec![talk("1", "direct")]);
        store.keep(&sent).await.unwrap();
        let mut archive = Archive::open(&config).await.unwrap();
        let collect = async {
            for _ in 0..100 {
                store.keep(&sent).await.unwrap();
            }
        };
        let delete = async {
            for _ in 0..100 {
                archive.forget_owner(&owner("person")).await.unwrap();
            }
        };
        tokio::join!(collect, delete);
    })
    .await;
}

async fn held_back(source: Config, trial: Config, installed: bool) {
    let dir = tempfile::tempdir().unwrap();
    let (mut db, mut clean) = (connect(&source).await, connect(&trial).await);
    for seat in [&mut db, &mut clean] {
        let tx = seat.transaction().await.unwrap();
        schema::install(&tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    let store = PgCorpus::new(source);
    if installed {
        assert_eq!(store.reached("session/1").await, Ok(None));
    }
    let log = Ledger::create(dir.path()).unwrap();
    log.enroll(&mut db).await.unwrap();
    let files = LargeFiles::built_in(dir.path().to_owned());
    let (set, sent) = (dir.path().join("set"), batch(vec![talk("1", "direct")]));
    Plan::new(&[])
        .unwrap()
        .upgrade(&mut db, &mut clean, &files, &set, &log, async |_| {
            let wait = std::time::Duration::from_millis(300);
            let early = tokio::time::timeout(wait, store.keep(&sent)).await;
            assert!(early.is_err(), "{early:?}");
            Ok(())
        })
        .await
        .unwrap();
    assert!(store.keep(&sent).await.unwrap().added > 0);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires PostgreSQL"]
async fn an_upgrade_holds_the_collection_back_until_it_is_done() {
    // With tables that are still empty, and with none at all.
    for installed in [true, false] {
        database(move |source, _| {
            database(move |trial, _| async move {
                let here = tokio::runtime::Handle::current();
                // What runs inside an upgrade cannot move between threads.
                tokio::task::block_in_place(|| {
                    here.block_on(held_back(source, trial, installed));
                });
            })
        })
        .await;
    }
}
