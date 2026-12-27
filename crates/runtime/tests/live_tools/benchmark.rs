// SPDX-License-Identifier: MIT
use super::*;
use psyche_model::{Clock, Gateway};
use std::{env, io::Write, process::Command, time::Instant};

#[tokio::test]
async fn mock_gateway_session() {
    if env::var_os("ICARUS_GATE_DRIVER").is_some() {
        return gateway_driver().await;
    }
    // Use a fresh process for RSS and gateway settings, even under cargo test.
    let status = Command::new("python3")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/gate/run.py"))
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
    let (mut parts, _, counts) = fixture(&path, gateway, false);
    parts.hidden.push("orchid 794".into());
    parts.classify = |name| {
        assert_eq!(name, "lookup_sample");
        Kind::Read
    };
    let mut settings = opening("lookup_sample");
    let mut schema: serde_json::Value = serde_json::from_str(&settings.tools[0].schema.0).unwrap();
    schema["additionalProperties"] = false.into();
    settings.tools[0].schema = Json(schema.to_string());
    settings.model = "deepseek-flash-latest".into();
    settings.effort = "high".into();
    settings.max_output = 20384;
    settings.grant.folder = env::current_dir().unwrap().to_str().unwrap().into();
    settings.grant.limits.ms = 60000;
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
