// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

const CUT: &str = "PSYCHE_ROUTE_CUT";
const ROOT: &str = "PSYCHE_ROUTE_DIR";

struct Grant;

impl Rules for Grant {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(true)
    }

    fn may_resume(&self, key: &SessionKey, call: &Call) -> bool {
        key == &parent() && call.tool == "write"
    }
}

struct Writer(PathBuf);

impl Tools for Writer {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        assert_eq!(begun.session(), &parent());
        assert_eq!(begun.call().tool, "write");
        if std::env::var(CUT).as_deref() == Ok("approved") {
            std::process::exit(42);
        }
        Box::pin(async { Ok(Box::new(Self(self.0.clone())) as Box<dyn Pending>) })
    }

    fn reopen<'a>(&'a self, id: &'a Identity) -> BoxFuture<'a, Reopened> {
        assert_eq!(id, &self.identity());
        Box::pin(async { Reopened::Gone })
    }

    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        Box::pin(async { Effect::Unknown })
    }
}

impl Pending for Writer {
    fn identity(&self) -> Identity {
        Hands(self.0.clone()).identity()
    }

    fn release(self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
        assert_eq!(permit.receipt().identity, self.identity());
        fs::File::create_new(self.0.join("written")).expect("duplicate parent write");
        if std::env::var(CUT).as_deref() == Ok("released") {
            std::process::exit(42);
        }
        Some(Box::new(Hands(self.0)))
    }
}

async fn recover(format: Format, name: &str) {
    let state = Arc::new(State::default());
    let app = |dir: &Path| {
        let mut config = parts(dir, format, &state);
        config.gate = Gate::new(Box::new(Grant));
        config.classify = |tool| match tool {
            "write" => Kind::Outward,
            _ => Kind::Read,
        };
        config.hands = Some(Arc::new(Writer(dir.into())));
        Icarus::new(config)
    };
    if let Some(path) = std::env::var_os(ROOT) {
        let dir = Path::new(&path);
        let live = start(&app(dir), &state, opening(dir, format)).await;
        state.write_route.store(true, SeqCst);
        live.say("change course", Delivery::Immediate)
            .await
            .unwrap();
        std::future::pending::<()>().await;
    }
    for (cut, expected) in [("approved", How::Done), ("released", How::Unknown)] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name])
            .env(ROOT, root)
            .env("PSYCHE_ROUTE_FORMAT", format.name())
            .env(CUT, cut)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(42));
        let db = Sessions::at(root);
        let before = db.entries(&parent()).unwrap();
        assert_eq!(before.launches.len(), usize::from(cut == "released"));
        assert_eq!(root.join("written").exists(), cut == "released");
        let checks = state.checks.load(SeqCst);
        let live = app(root)
            .open(parent(), opening(root, format), Open::Resume, None)
            .await
            .unwrap();
        let mut events = live.events();
        loop {
            match events.recv().await.unwrap().kind {
                EventKind::Ended { why, .. } => {
                    assert_eq!(why, "Answer");
                    break;
                }
                EventKind::Failure(e) => panic!("{e}"),
                EventKind::Question { .. } => panic!("unexpected question at {cut}"),
                _ => {}
            }
        }
        live.close().await.unwrap();
        assert!(state.checks.load(SeqCst) > checks);
        assert_eq!(state.launches.load(SeqCst), 0);
        assert!(root.join("written").exists());
        let after = db.entries(&parent()).unwrap();
        assert_eq!(after.launches.len(), 1);
        let mut results = Vec::new();
        let mut children = Vec::new();
        for item in after.items {
            match item.event {
                Entry::ChildSettled(end) => {
                    warning(&end.result);
                    children.push(end.how);
                }
                Entry::ToolResult { id, how, .. } | Entry::LateTool { id, how, .. } => {
                    results.push((id, how));
                }
                _ => {}
            }
        }
        assert_eq!(children, [ChildHow::Unknown]);
        assert_eq!(results, [("route".into(), expected)]);
    }
}

#[tokio::test]
async fn mixed_recovery() {
    for format in [Format::Messages, Format::Responses] {
        if let Ok(selected) = std::env::var("PSYCHE_ROUTE_FORMAT")
            && selected != format.name()
        {
            continue;
        }
        tokio::time::timeout(
            Duration::from_secs(5),
            recover(format, "unconfirmed::renew::mixed_recovery"),
        )
        .await
        .unwrap_or_else(|_| panic!("{format:?} recovery stalled"));
    }
}
