// SPDX-License-Identifier: AGPL-3.0-only
//! Drive the runtime through a real `Gateway` against a loopback server. This
//! lives here because the runtime itself must not know a model crate.
use psyche_model::{Clock, Gateway};
use psyche_outlets::{
    BoxFuture, Store,
    store::{Opened, StoreError, Writer},
};
use psyche_permission::{Gate, Rules};
use psyche_record::{Begun, FileStore, tools::*};
use psyche_runtime::{EventKind, How, Icarus, Parts};
use psyche_types::{How as Outcome, *};
use std::{
    env, fs,
    io::Write,
    path::PathBuf,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::Instant,
};

const TOOL: &str = "lookup_sample";
const IDENTITY: Identity = Identity {
    pid: 17,
    start_time: 45,
    launch_id: [3; 16],
};

#[derive(Default)]
struct Counts {
    syncs: AtomicUsize,
    launches: AtomicUsize,
    releases: AtomicUsize,
}

struct ReadOnly;
impl Rules for ReadOnly {
    fn may(&self, _: &SessionKey, call: &Call, _: bool) -> Option<bool> {
        Some(call.tool == TOOL)
    }
}

struct Counted(FileStore, Arc<Counts>);
impl Store for Counted {
    fn open(&self, key: SessionKey) -> BoxFuture<'_, Result<Opened, StoreError>> {
        self.0.open(key)
    }

    fn append<'a>(
        &'a self,
        writer: &'a mut Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            let seq = self.0.append(writer, after, lines).await?;
            self.1.syncs.fetch_add(1, SeqCst);
            Ok(seq)
        })
    }
}

struct Hands(Arc<Counts>);
impl Tools for Hands {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        assert_eq!(begun.call().args, r#"{"name":"sample"}"#);
        self.0.launches.fetch_add(1, SeqCst);
        let counts = self.0.clone();
        Box::pin(async { Ok(Box::new(Waiting { counts, begun }) as Box<dyn Pending>) })
    }

    fn reopen<'a>(&'a self, _: &'a Identity) -> BoxFuture<'a, Reopened> {
        Box::pin(async { Reopened::Gone })
    }

    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        panic!("every call settled before the restart")
    }
}

struct Waiting {
    counts: Arc<Counts>,
    begun: Begun,
}
impl Pending for Waiting {
    fn final_call(&self) -> Option<&Call> {
        Some(self.begun.call())
    }

    fn identity(&self) -> Identity {
        IDENTITY
    }

    fn release(self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
        assert_eq!(permit.receipt().identity, IDENTITY);
        self.counts.releases.fetch_add(1, SeqCst);
        Some(Box::new(Sample))
    }
}

struct Sample;
impl Running for Sample {
    // Read the shared fixture only after the journal releases the call.
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        Box::pin(async { ActResult::Completed(fs::read_to_string("sample").unwrap()) })
    }

    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        panic!("nothing stops this session")
    }
}

fn key() -> SessionKey {
    SessionKey {
        owner: Owner::new("app", "reader", "guide").unwrap(),
        name: "chat".into(),
    }
}

fn opening() -> Opening {
    Opening {
        affinity: key(),
        format: Format::Messages,
        model: "deepseek-flash-latest".into(),
        effort: "high".into(),
        thinking: None,
        max_output: 20384,
        lane: Lane("chat".into()),
        fixed: "Answer briefly.".into(),
        tail: String::new(),
        tools: vec![Tool {
            name: TOOL.into(),
            about: "Handle a sample.".into(),
            schema: Json(
                r#"{"type":"object","properties":{"name":{"type":"string"}},"required":["name"],"additionalProperties":false}"#
                    .into(),
            ),
        }],
        shape: None,
        grant: ChildGrant {
            folder: env::current_dir().unwrap().to_str().unwrap().into(),
            tools: vec![TOOL.into()],
            limits: Limits {
                turns: 4,
                retries: 1,
                deaths: 2,
                all_deaths: 3,
                ms: 60000,
            },
        },
        parent: None,
    }
}

#[tokio::test]
async fn mock_gateway_session() {
    if env::var_os("ICARUS_GATE_DRIVER").is_some() {
        return gateway_driver().await;
    }
    // Use a fresh process for RSS and gateway settings, even under cargo test.
    let status = Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/runtime/tests/gate/run.py"
        ))
        .arg("--ci")
        .arg(env::current_exe().unwrap())
        .status()
        .unwrap();
    assert!(status.success());
}

struct Elapsed(Instant);
impl Clock for Elapsed {
    fn now(&self) -> At {
        At(self.0.elapsed().as_millis() as u64)
    }
}

async fn gateway_driver() {
    let url = env::var("ICARUS_BASE_URL").unwrap();
    let port: u16 = url
        .strip_prefix("http://127.0.0.1:")
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(port, 0);
    let path = PathBuf::from(env::var_os("XDG_STATE_HOME").unwrap()).join("journal");
    assert!(!path.exists());
    let gateway = Gateway::from_env(
        Format::Messages,
        "gate".into(),
        Arc::new(Elapsed(Instant::now())),
        |_| {},
    )
    .unwrap();
    let counts = Arc::new(Counts::default());
    let (journal, synced) = (path.clone(), counts.clone());
    let mut parts = Parts::new(
        Arc::new(gateway),
        Gate::new(Box::new(ReadOnly)),
        move |_| {
            let file = FileStore::open(&journal).map_err(|e| StoreError::Unsure(e.to_string()))?;
            Ok(Counted(file, synced.clone()))
        },
    );
    parts.hands = Some(Arc::new(Hands(counts.clone())));
    parts.hidden.push("orchid 794".into());
    parts.classify = |name| {
        assert_eq!(name, TOOL);
        Kind::Read
    };
    let settings = opening();
    let app = Icarus::new(parts);
    let live = app
        .open(key(), settings.clone(), How::Create, None)
        .await
        .unwrap();
    let mut events = live.events();
    let mut releases = 0;
    for line in std::io::stdin().lines() {
        let prompt = line.unwrap();
        let tool = prompt.starts_with("Lookup ");
        let mut text = String::new();

        let mut used = 0;
        let mut outputs = 0;
        live.say(prompt, Delivery::Immediate).await.unwrap();
        loop {
            match events.recv().await.unwrap().kind {
                EventKind::Used(receipt) => {
                    assert!(!receipt.rejected && receipt.attempt == 1);
                    used += 1;
                }
                EventKind::ToolStarted { call, .. } => assert_eq!(call.tool, "lookup_sample"),
                EventKind::ToolOutput { text, .. } => {
                    assert_eq!(text, "sample data");
                    outputs += 1;
                }
                EventKind::ToolEnded { how, .. } => assert_eq!(how, Outcome::Done),
                EventKind::Text(delta) => {
                    text.push_str(&delta);
                    assert!(!text.contains("orchid") && !text.contains("794"));
                    println!("{}", serde_json::json!({"type":"piece", "text":delta}));
                }
                EventKind::Ended { why, answer } => {
                    assert_eq!(why, "Answer");
                    assert_eq!(answer.as_ref(), Some(&text));
                    releases += usize::from(tool);
                    assert_eq!(counts.releases.load(SeqCst), releases);
                    assert_eq!(counts.launches.load(SeqCst), releases);
                    assert_eq!(outputs, usize::from(tool));
                    assert_eq!(used, 1 + outputs);
                    println!(
                        "{}",
                        serde_json::json!({"type":"settled","outcome":"completed"})
                    );
                    break;
                }
                _ => panic!("unexpected gateway event"),
            }
        }
    }
    live.close().await.unwrap();
    let journal = fs::read_to_string(&path).unwrap();
    assert!(!journal.contains("orchid") && !journal.contains("794 end"));
    assert_eq!(journal.lines().count(), counts.syncs.load(SeqCst));
    if releases >= 100 {
        // A cold restart must validate the complete durable prefix once.
        // Leave a partial write behind the last completed turn.
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{")
            .unwrap();
        let start = Instant::now();
        let resumed = app.open(key(), settings, How::Resume, None).await.unwrap();
        let cold = start.elapsed();
        let mut history = resumed.events_after(0);
        resumed.close().await.unwrap();
        let mut settled = 0;
        while let Some(event) = history.recv().await {
            if let EventKind::ToolEnded { how, .. } = event.kind {
                assert_eq!(how, Outcome::Done);
                settled += 1;
            }
        }
        assert_eq!(settled, releases);
        assert_eq!(counts.releases.load(SeqCst), releases);
        assert!(
            fs::read_to_string(&path).unwrap() == journal,
            "recovery changed the durable prefix"
        );
        eprintln!("torn journal reopen: {cold:?}, recovered tools={settled}");
    }
}
