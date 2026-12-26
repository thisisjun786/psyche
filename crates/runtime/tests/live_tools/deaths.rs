// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::*;

const LIMIT: u64 = 4;
const CHILD: &str = "PSYCHE_CRASH_DURING_TOOL";
const EXIT: i32 = 86;

struct Crash;

impl Pending for Crash {
    fn identity(&self) -> Identity {
        IDENTITY
    }

    fn release(self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
        assert_eq!(permit.receipt().identity, IDENTITY);
        Some(self)
    }
}

impl Running for Crash {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        // The worker has been released, but no outcome can reach the writer.
        Box::pin(async { std::process::exit(EXIT) })
    }

    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        panic!("unexpected stop before the crash")
    }
}

impl Tools for Crash {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        assert_eq!(begun.call().args, ARGS);
        Box::pin(async { Ok(Box::new(Crash) as Box<dyn Pending>) })
    }

    fn reopen<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Reopened> {
        assert_eq!(identity, &IDENTITY);
        Box::pin(async { Reopened::Gone })
    }

    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        panic!("a read can restart without checking an outward effect")
    }
}

fn settings(tool: &str) -> Opening {
    let mut settings = opening(tool);
    settings.grant.limits.deaths = LIMIT;
    settings.grant.limits.all_deaths = LIMIT + 10;
    settings
}

async fn crash(path: &Path, tool: &'static str) {
    let how = if path.exists() {
        How::Resume
    } else {
        How::Create
    };
    let (mut parts, _, _) = fixture(path, Script::new(tool, how), false);
    parts.hands = Some(Arc::new(Crash));
    let first = (how == How::Create).then(|| ("go".into(), Delivery::Immediate));
    let live = Icarus::new(parts)
        .open(key(), settings(tool), how, first)
        .await
        .unwrap();
    let mut events = live.events();
    while let Some(event) = events.recv().await {
        match event.kind {
            EventKind::Used(_) | EventKind::ToolStarted { .. } => {}
            other => panic!("expected a crash in the tool, got {other:?}"),
        }
    }
    panic!("writer closed before release")
}

async fn scene(tool: &'static str, starts: u64, test: &str) {
    if let Some(path) = std::env::var_os(CHILD) {
        timeout(Duration::from_secs(5), crash(Path::new(&path), tool))
            .await
            .unwrap();
        unreachable!();
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    for start in 1..=starts {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env(CHILD, &path)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(EXIT),
            "start {start}: {output:?}"
        );
    }
    let (parts, model, counts) = fixture(&path, Script::new(tool, How::Resume), false);
    let app = Icarus::new(parts);
    let live = app
        .open(key(), settings(tool), How::Resume, None)
        .await
        .unwrap();
    let mut events = live.events();
    let mut unknown = false;
    loop {
        match next_action(&mut events).await {
            EventKind::ToolEnded { call_id, how } => {
                assert_eq!(call_id, "call_1");
                if tool == "send" {
                    assert_eq!(how, Outcome::Unknown);
                    unknown = true;
                }
            }
            EventKind::Unread { .. } if tool == "read" => {}
            EventKind::Ended { why, answer } => {
                if tool == "read" {
                    assert_eq!(why, "KeepsDying");
                    assert_eq!(answer, None);
                } else {
                    assert!(unknown);
                    assert_eq!(why, "Answer");
                    assert_eq!(answer.as_deref(), Some("finished"));
                }
                break;
            }
            other => panic!("unexpected recovery event {other:?}"),
        }
    }
    live.close().await.unwrap();
    let reopened = app
        .open(key(), settings(tool), How::Resume, None)
        .await
        .unwrap();
    reopened.close().await.unwrap();
    assert_eq!(counts.launches.load(SeqCst), 0);
    assert_eq!(counts.releases.load(SeqCst), 0);
    assert_eq!(counts.checks.load(SeqCst), usize::from(tool == "send"));
    assert_eq!(model.sends.load(SeqCst), usize::from(tool == "send"));
    let journal = fs::read_to_string(path).unwrap();
    assert_eq!(journal.matches(r#"\"launched\":"#).count() as u64, starts);
    assert_eq!(journal.matches(r#"\"kind\":\"ended\""#).count(), 1);
}

#[tokio::test]
async fn repeated_read_deaths_end_at_the_limit() {
    timeout(
        Duration::from_secs(15),
        scene(
            "read",
            LIMIT + 1,
            "deaths::repeated_read_deaths_end_at_the_limit",
        ),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn outward_death_continues_with_an_unknown_result() {
    timeout(
        Duration::from_secs(15),
        scene(
            "send",
            1,
            "deaths::outward_death_continues_with_an_unknown_result",
        ),
    )
    .await
    .unwrap();
}
