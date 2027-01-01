// SPDX-License-Identifier: AGPL-3.0-only
//! Korean embeddings behind OpenGateway against a local server that refuses what
//! the service refuses. Whatever goes wrong there, memory search goes on.
#[allow(dead_code)]
mod support;

use psys_cognition::mind::{
    claim::{Moment, Ref},
    ports::{Batch, EmbeddingSpace, Said, Scope, View},
    recall::MemoryView,
};
use psys_mock_gateway::{MockGateway, Reply, Request, lanes as mock};
use psys_model::{
    Clock,
    lanes::{OpenGateway, OpenGatewaySettings},
};
use psys_outlets::{
    At, Cancel, Embed, Owner, Use,
    receipt::{LaneReceipt, Outcome},
};
use serde_json::{Value, json};
use std::{
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use support::Gateway;

const KEY: &str = "opengateway-secret-0001";
const MODEL: &str = "sionic-ai/comsat-embed-ko-8b-preview";
const QUESTION: &str = "부엌을 깨끗하게 유지하는 요령이 있을까?";
const MEMORY: &str = "We installed a granite countertop near the sink.";
const UNRELATED: &str = "The train to Leeds leaves at noon.";

struct Still;
impl Clock for Still {
    fn now(&self) -> At {
        At(7)
    }
}

type Book = Arc<Mutex<Vec<LaneReceipt>>>;

fn service(server: &MockGateway, dims: Option<usize>) -> (OpenGateway, Book) {
    let book = Book::default();
    let receipts = book.clone();
    let settings = OpenGatewaySettings {
        key: KEY.into(),
        url: Some(server.base_url()),
        model: None,
        dims,
    };
    let receipts = Arc::new(move |receipt| receipts.lock().unwrap().push(receipt));
    let service = OpenGateway::open(settings, Arc::new(Still), receipts);
    (service.ok().unwrap(), book)
}

fn server(answer: impl Fn(&Request) -> Reply + Send + Sync + 'static) -> MockGateway {
    let server = MockGateway::answering(|_| Reply::Status(404, String::new()));
    server.embeddings_answered(answer);
    server
}

fn lines(texts: &[&str]) -> Vec<String> {
    texts.iter().map(|text| (*text).to_owned()).collect()
}

/// Points a text at its number.
fn counted(text: &str) -> [f32; 2] {
    let n: f32 = text.trim_start_matches('#').parse().unwrap_or(0.0);
    [n.cos(), n.sin()]
}

#[tokio::test]
async fn both_sizes_arrive_in_order_and_only_a_question_has_the_prefix() {
    for (set, dims) in [(None, 2048), (Some(2048), 2048), (Some(4096), 4096)] {
        let server = server(|request| mock::opengateway(request, counted));
        let (service, book) = service(&server, set);
        assert_eq!(service.dims(), dims);
        assert!(service.name().contains(MODEL));
        let texts: Vec<_> = (0..150).map(|n| format!("#{n}")).collect();
        let none = Cancel::default();
        let vectors = service.embed(&texts, Use::Stored, &none).await.unwrap();
        assert_eq!(vectors.len(), texts.len());
        for (vector, text) in vectors.iter().zip(&texts) {
            let [x, y] = counted(text);
            assert_eq!(vector.len(), dims);
            assert!((vector[0] - x).abs() < 1e-5 && (vector[1] - y).abs() < 1e-5);
        }
        let asked = service.embed(&lines(&[QUESTION]), Use::Asked, &none).await;
        assert_eq!(asked.unwrap()[0].len(), dims);
        let sent = server.embedding_requests();
        let counts: Vec<_> = sent
            .iter()
            .map(|r| r.body["input"].as_array().unwrap().len())
            .collect();
        assert_eq!(counts, [64, 64, 22, 1]);
        for request in &sent {
            assert_eq!(request.path, "/v1/embeddings");
            assert_eq!(request.body["model"], MODEL);
            assert_eq!(request.body["dimensions"], dims);
            assert_eq!(request.headers["authorization"], format!("Bearer {KEY}"));
            assert_eq!(request.headers["content-type"], "application/json");
        }
        assert_eq!(sent[0].body["input"][0], "#0");
        let question = sent[3].body["input"][0].as_str().unwrap();
        assert!(question.starts_with("Instruct: ") && question.ends_with(QUESTION));
        let book = book.lock().unwrap();
        assert!(book.iter().all(|r| r.outcome == Outcome::Completed));
        assert_eq!((book.len(), book[0].input_tokens), (4, Some(3)));
    }
}

#[tokio::test]
async fn a_long_text_is_cut_at_a_letter_and_a_heavy_batch_is_split() {
    let server = server(|request| mock::opengateway(request, |_| [1.0, 0.0]));
    let (service, _) = service(&server, None);
    let texts = vec!["가".repeat(20_000); 40];
    let none = Cancel::default();
    let vectors = service.embed(&texts, Use::Stored, &none).await.unwrap();
    assert_eq!(vectors.len(), 40);
    let sent = server.embedding_requests();
    assert!(sent.len() > 1);
    for request in &sent {
        let texts = request.body["input"].as_array().unwrap();
        let sizes = texts.iter().map(|text| text.as_str().unwrap().len());
        assert!(sizes.clone().all(|size| (7_990..=8_000).contains(&size)));
        assert!(sizes.sum::<usize>() <= 128 << 10);
    }
}

#[tokio::test]
async fn every_failure_ends_at_once_and_leaves_the_service_alone() {
    type Answer = fn(&Request) -> Reply;
    let cases: [(&str, Answer); 11] = [
        ("401", |_| Reply::Status(401, format!("{KEY} is wrong"))),
        ("403", |_| Reply::Status(403, format!("{KEY} is wrong"))),
        ("404", |_| Reply::Status(404, String::new())),
        ("429", |_| Reply::Limited(30)),
        ("500", |_| Reply::Status(500, "<html>".into())),
        ("gone", |_| Reply::Gone),
        ("broken", |_| Reply::Status(200, "{\"data\":[".into())),
        ("another model", |_| {
            let row = json!({"index":0,"embedding":vec![1.0; 2048]});
            Reply::Status(200, json!({"model":"other","data":[row]}).to_string())
        }),
        ("another size", |_| {
            let row = json!({"index":0,"embedding":vec![1.0; 384]});
            Reply::Status(200, json!({"model":MODEL,"data":[row]}).to_string())
        }),
        ("no row", |_| {
            Reply::Status(200, json!({"model":MODEL,"data":[]}).to_string())
        }),
        ("slow", |request| {
            std::thread::sleep(Duration::from_secs(2));
            mock::opengateway(request, |_| [1.0, 0.0])
        }),
    ];
    for (name, answer) in cases {
        let server = server(answer);
        let (service, book) = service(&server, None);
        let none = Cancel::default();
        let start = Instant::now();
        let error = service
            .embed(&lines(&[QUESTION]), Use::Asked, &none)
            .await
            .unwrap_err();
        assert!(!error.0.contains(KEY), "{name}: {error}");
        // Nothing more is sent, by a clone or to ask whether it is back.
        let clone = service.clone();
        let stored = lines(&[MEMORY]);
        assert!(clone.embed(&stored, Use::Stored, &none).await.is_err());
        assert!(service.ready().await.is_err());
        assert_eq!(server.embedding_requests().len(), 1, "{name}");
        assert!(start.elapsed() < Duration::from_millis(1500), "{name}");
        let book = book.lock().unwrap();
        assert_eq!(book.len(), 1);
        assert_ne!(book[0].outcome, Outcome::Completed, "{name}");
    }
}

#[tokio::test]
async fn it_is_asked_again_after_the_pause_and_a_bad_request_pauses_nothing() {
    let count = Arc::new(Mutex::new(0));
    let server = server(move |request| {
        let mut count = count.lock().unwrap();
        *count += 1;
        match *count {
            1 => Reply::Status(400, String::new()),
            2 => Reply::Limited(1),
            _ => mock::opengateway(request, |_| [1.0, 0.0]),
        }
    });
    let (service, _) = service(&server, None);
    let (texts, none) = (lines(&[MEMORY]), Cancel::default());
    for _ in 0..3 {
        assert!(service.embed(&texts, Use::Stored, &none).await.is_err());
    }
    assert_eq!(server.embedding_requests().len(), 2);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    service.ready().await.unwrap();
    service.embed(&texts, Use::Stored, &none).await.unwrap();
    assert_eq!(server.embedding_requests().len(), 4);
    // An answer already told that it is there.
    service.ready().await.unwrap();
    assert_eq!(server.embedding_requests().len(), 4);
    let gone = Cancel::default();
    gone.cancel();
    assert!(service.embed(&texts, Use::Stored, &gone).await.is_err());
    assert_eq!(server.embedding_requests().len(), 4);
}

#[test]
fn a_setting_that_cannot_be_used_is_named_without_its_value() {
    let open = |key: &str, url: &str, model: &str, dims| {
        let settings = OpenGatewaySettings {
            key: key.into(),
            url: Some(url.into()),
            model: Some(model.into()),
            dims: Some(dims),
        };
        OpenGateway::open(settings, Arc::new(Still), Arc::new(|_| {})).map(|_| ())
    };
    let url = "https://gateway.example/v1";
    assert_eq!(open(KEY, url, MODEL, 2048), Ok(()));
    for (key, url, model, dims, word) in [
        ("two words", url, MODEL, 2048, "key"),
        ("RIYA_FILE:/missing", url, MODEL, 2048, "key"),
        (KEY, "http://gateway.example", MODEL, 2048, "address"),
        (
            KEY,
            "https://user:word@gateway.example",
            MODEL,
            2048,
            "address",
        ),
        (KEY, url, "two words", 2048, "model"),
        (KEY, url, MODEL, 1024, "2048"),
        (KEY, url, MODEL, 384, "2048"),
    ] {
        let error = open(key, url, model, dims).unwrap_err().0;
        assert!(error.contains(word), "{error}");
        for value in [key, url, model] {
            assert!(!error.contains(value), "{error}");
        }
    }
}

/// The index in memory, which a file seat uses.
#[tokio::test]
async fn an_index_in_memory_never_mixes_local_and_remote_vectors() {
    let server = server(|request| mock::opengateway(request, |_| [1.0, 0.0]));
    let sizes = [
        service(&server, Some(2048)).0,
        service(&server, Some(4096)).0,
    ];
    let owner = Owner::new("p", "o", "a").unwrap();
    let local = ("sentence-transformers/all-MiniLM-L6-v2", 384);
    let spaces = [
        local,
        (sizes[0].name(), sizes[0].dims()),
        (sizes[1].name(), sizes[1].dims()),
    ];
    for (name, dims) in spaces {
        let view = MemoryView::default();
        let bound = view.bind_embedding(&owner, name, dims).await.unwrap();
        assert_eq!(bound, EmbeddingSpace::Compatible);
        for (other, width) in spaces {
            let bound = view.bind_embedding(&owner, other, width).await.unwrap();
            let same = (other, width) == (name, dims);
            assert_eq!(bound == EmbeddingSpace::Compatible, same);
        }
        let mut vector = vec![0.0; dims];
        vector[0] = 1.0;
        let line = Said {
            of: None,
            utc_offset_min: None,
            source: Ref {
                id: "one".into(),
                revision: 1,
            },
            session: "s".into(),
            place: 1,
            speaker: "A".into(),
            person: true,
            at: Moment(1),
            text: MEMORY.into(),
        };
        let mut batch = Batch::default();
        batch.upto.record = 1;
        batch.said.push((line, vector.clone()));
        view.apply(&owner, &batch).await.unwrap();
        for (_, width) in spaces {
            let mut asked = vec![0.0; width];
            asked[0] = 1.0;
            let hits = view.by_meaning(&owner, &asked, Scope::default(), 9).await;
            let found = hits.map_or(0, |hits| hits.len());
            assert_eq!(found, usize::from(width == dims), "{width} in {dims}");
        }
    }
}

fn done() -> String {
    let item = json!({"type":"message","role":"assistant",
        "content":[{"type":"output_text","text":"DONE"}]});
    let event = json!({"type":"response.completed","response":{"output":[item]}});
    format!("data: {event}\n\n")
}

/// Run the shipped command. Returns what the chat model received and stderr.
fn ask(home: &Path, session: &str, engines: &str, text: &str, set: &[(&str, &str)]) -> [String; 2] {
    let gateway = Gateway::routed(1000, |_| Some(done()));
    let output = support::binary()
        .current_dir(home.join("work"))
        .args(["run", "--model", "fixture", "--session", session])
        .args(["--engines", engines, text])
        .env("PSYCHE_HOME", home)
        .env("HOME", home)
        .env("PSYCHE_JUDGE_MODEL", "off")
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "local")
        .envs(set.iter().copied())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "{log}");
    let requests = gateway.requests();
    let chat = |r: &&Value| r["text"]["format"].is_null();
    let chat = requests.iter().find(chat).unwrap();
    [chat["input"].to_string(), log]
}

fn meaning(text: &str) -> [f32; 2] {
    if text.ends_with(QUESTION) || text == MEMORY {
        [1.0, 0.0]
    } else {
        [-1.0, 0.0]
    }
}

#[test]
fn a_session_finds_by_remote_meaning_and_goes_on_without_it() {
    let home = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    std::fs::create_dir(home.path().join("work")).unwrap();
    for (i, text) in [MEMORY, UNRELATED].into_iter().enumerate() {
        ask(home.path(), &format!("day-{i}"), "none", text, &[]);
    }
    let working = server(|request| mock::opengateway(request, meaning));
    let url = working.base_url();
    let set = [("OPENGATEWAY_API_KEY", KEY), ("OPENGATEWAY_BASE_URL", &url)];
    let [sent, log] = ask(home.path(), "asked", "moirai", QUESTION, &set);
    assert!(sent.contains(MEMORY), "{sent} {log}");
    assert!(!log.contains(KEY) && !log.contains("OpenGateway"), "{log}");
    assert!(!log.contains("embedding model is not"), "{log}");

    // No key, or a model that the owner chose, sends nothing there.
    let before = working.embedding_requests().len();
    ask(home.path(), "none", "moirai", QUESTION, &set[1..]);
    let chosen = [set[0], set[1], ("PSYCHE_EMBED_MODEL", "off")];
    ask(home.path(), "off", "moirai", QUESTION, &chosen);
    assert_eq!(working.embedding_requests().len(), before);

    // Words still find it while the service refuses, and one line says so.
    let question = "Which countertop did we install?";
    let refusing = server(|_| Reply::Status(401, format!("{KEY} is wrong")));
    let url = refusing.base_url();
    let set = [set[0], ("OPENGATEWAY_BASE_URL", &url)];
    let [sent, log] = ask(home.path(), "refused", "moirai", question, &set);
    assert!(sent.contains(MEMORY), "{sent}");
    assert_eq!(log.matches("OpenGateway does not answer").count(), 1);
    assert!(log.contains("uses the local embedding model") && !log.contains(KEY));
    assert_eq!(refusing.embedding_requests().len(), 1);

    // So does a key that others can read, which is never sent.
    let file = home.path().join(".config/psyche/opengateway.key");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, KEY).unwrap();
    let mode = |mode| {
        let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
        std::fs::set_permissions(&file, mode).unwrap();
    };
    mode(0o644);
    let url = working.base_url();
    let set = [("OPENGATEWAY_BASE_URL", url.as_str())];
    let [sent, log] = ask(home.path(), "open-file", "moirai", question, &set);
    assert!(sent.contains(MEMORY), "{sent}");
    assert_eq!(log.matches("chmod 600").count(), 1, "{log}");
    assert!(!log.contains(KEY));
    assert_eq!(working.embedding_requests().len(), before);
    mode(0o600);
    let [sent, _] = ask(home.path(), "file", "moirai", QUESTION, &set);
    assert!(sent.contains(MEMORY), "{sent}");
    assert!(working.embedding_requests().len() > before);
}

#[tokio::test]
async fn one_refused_part_costs_only_its_own_texts() {
    let refuse = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let refusing = refuse.clone();
    let server = server(move |request| {
        let texts = request.body["input"].as_array().unwrap();
        let bad = texts.iter().any(|text| text == "#70");
        if bad && refusing.load(std::sync::atomic::Ordering::SeqCst) {
            return Reply::Status(400, String::new());
        }
        mock::opengateway(request, counted)
    });
    let (service, _) = service(&server, None);
    let none = Cancel::default();
    let texts: Vec<_> = (0..150).map(|n| format!("#{n}")).collect();
    let mut found = vec![None; texts.len()];
    let mut keep = |place: usize, vector: Vec<f32>| found[place] = Some(vector);
    let error = service.embed_each(&texts, &none, &mut keep).await;
    assert!(error.is_err());
    assert_eq!(server.embedding_requests().len(), 3);
    for (place, vector) in found.iter().enumerate() {
        // The second of three parts holds 64 to 127.
        assert_eq!(vector.is_none(), (64..128).contains(&place), "{place}");
        if let Some(vector) = vector {
            let [x, y] = counted(&texts[place]);
            assert!((vector[0] - x).abs() < 1e-5 && (vector[1] - y).abs() < 1e-5);
        }
    }

    // Asking again for what is missing sends nothing else.
    refuse.store(false, std::sync::atomic::Ordering::SeqCst);
    let missing = &texts[64..128];
    let mut count = 0;
    let mut keep = |_, _| count += 1;
    service.embed_each(missing, &none, &mut keep).await.unwrap();
    assert_eq!(count, 64);
    let sent = server.embedding_requests();
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[3].body["input"], json!(missing));
}
