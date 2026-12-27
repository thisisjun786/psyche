// SPDX-License-Identifier: MIT
use super::*;
use psyche_outlets::outlets::{ActsAfter, ActsIn, Cx, Plug, PlugError, Plugs};
use psyche_runtime::host::dispatch::Dispatcher;

struct After(Arc<AtomicUsize>);

impl Plug<ActsAfter> for After {
    fn name(&self) -> &str {
        "after_reuse"
    }

    fn at<'a>(
        &'a self,
        input: &'a ActsIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            self.0.fetch_add(1, SeqCst);
            let text = input
                .settled
                .iter()
                .map(|act| format!("settled {} {:?}", act.tool, act.how))
                .collect::<Vec<_>>()
                .join(", ");
            Ok(vec![Note {
                text,
                seen: Seen::ModelOnly,
                from: vec![],
            }])
        })
    }
}

struct Reuse {
    turn: AtomicUsize,
    snapshot: Option<PathBuf>,
}

impl Model for Reuse {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        common::render(request)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let turn = self.turn.fetch_add(1, SeqCst);
            let body: serde_json::Value = serde_json::from_slice(&wire.bytes).unwrap();
            let notes = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|message| message["content"].as_array().unwrap())
                .filter_map(|block| block["text"].as_str())
                .filter(|text| text.contains("settled "))
                .collect::<Vec<_>>();
            let expected =
                ["settled read Done", "settled send Done"].map(psyche_model::replay::note_text);
            assert_eq!(notes, &expected[..turn]);
            let pieces = if let Some(tool) = ["read", "send"].get(turn) {
                [
                    Piece::Block(Block::Call {
                        item_id: None,
                        id: "reused".into(),
                        tool: (*tool).into(),
                        args: Json(ARGS.into()),
                    }),
                    Piece::End(Stop::Calls),
                ]
            } else {
                // Crash after both notes were recorded, before the final answer.
                if let Some(path) = &self.snapshot {
                    fs::copy(path, path.with_extension("restart")).unwrap();
                }
                [Piece::Text("finished".into()), Piece::End(Stop::Done)]
            };
            Ok(Box::new(Pieces(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

async fn finish(path: &Path, how: How) {
    let fresh = how == How::Create;
    let script = Reuse {
        turn: AtomicUsize::new(if fresh { 0 } else { 2 }),
        snapshot: fresh.then(|| path.to_owned()),
    };
    let (mut parts, model, counts) = fixture(path, script, false);
    let hooks = Arc::new(AtomicUsize::new(0));
    parts.plugs = Dispatcher::new(Plugs {
        acts_after: vec![Box::new(After(hooks.clone()))],
        ..Plugs::default()
    })
    .unwrap();
    let mut settings = opening("read");
    settings.tools.extend(opening("send").tools);
    settings.grant.tools.push("send".into());
    let first = fresh.then(|| ("go".into(), Delivery::Immediate));
    let live = Icarus::new(parts)
        .open(key(), settings, how, first)
        .await
        .unwrap();
    let mut events = live.events();
    if fresh {
        for tool in ["read", "send"] {
            let EventKind::ToolStarted { call_id, call, .. } = next_action(&mut events).await
            else {
                panic!("expected {tool} to start");
            };
            assert_eq!(call_id, "reused");
            assert_eq!(call.tool, tool);
            assert_eq!(
                next_action(&mut events).await,
                EventKind::ToolEnded {
                    call_id,
                    how: Outcome::Done,
                }
            );
        }
    }
    assert!(matches!(
        next_action(&mut events).await,
        EventKind::Ended { answer: Some(answer), .. } if answer == "finished"
    ));
    live.close().await.unwrap();
    let expected = if fresh { 2 } else { 0 };
    assert_eq!(counts.launches.load(SeqCst), expected);
    assert_eq!(hooks.load(SeqCst), expected);
    assert_eq!(model.turn.load(SeqCst), 3);
}

#[tokio::test]
async fn reused_provider_id_keeps_after_notes_per_answer_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    timeout(Duration::from_secs(5), async {
        finish(&path, How::Create).await;
        finish(&path.with_extension("restart"), How::Resume).await;
    })
    .await
    .expect("reused tool call or restart stalled");
}
