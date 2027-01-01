// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_session_journal::{Begun, tools::*};
use std::io::Write;

const WRITE: &str = "note";
struct Note(PathBuf);

impl Tools for Note {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        assert_eq!(begun.call().tool, "write");
        Box::pin(async { Ok(Box::new(Note(self.0.clone())) as Box<dyn Pending>) })
    }
    fn reopen<'a>(&'a self, _: &'a Identity) -> BoxFuture<'a, Reopened> {
        Box::pin(async { Reopened::Gone })
    }
    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        Box::pin(async {
            if self.0.exists() {
                Effect::Happened
            } else {
                Effect::DidNotHappen
            }
        })
    }
}
impl Pending for Note {
    fn identity(&self) -> Identity {
        Identity {
            pid: 42,
            start_time: 1,
            launch_id: [8; 16],
        }
    }
    fn release(self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
        assert_eq!(permit.receipt().identity, self.identity());
        Some(self)
    }
}
impl Running for Note {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        Box::pin(async {
            // Repeating a write cannot be hidden by overwriting the same value.
            let mut f = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.0)
                .unwrap();
            writeln!(f, "x").unwrap();
            f.sync_all().unwrap();
            ActResult::Completed("saved".into())
        })
    }
    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        panic!("unexpected stop")
    }
}

struct Pair {
    dir: PathBuf,
    format: Format,
    ids: [&'static str; 2],
}
impl Model for Pair {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.wire_after(request, None)
    }
    fn wire_after(&self, request: &Request, prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        psys_outlets::wire::wire_after(request, self.format, "stable", prior)
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let text = std::str::from_utf8(&wire.plain).unwrap();
            let done = |s: &str| vec![Piece::Text(s.into()), Piece::End(Stop::Done)];
            let pieces = if !text.contains(GOAL) {
                assert!(text.contains(TASK));
                done(RESULT)
            } else {
                let front = &wire.plain[..*wire.ends.last().unwrap()];
                let accepted = self.dir.join("accepted");
                if accepted.exists() {
                    let prior = fs::read(accepted).unwrap();
                    assert!(
                        front.len() > prior.len()
                            && front.starts_with(&prior)
                            && wire.ends.contains(&prior.len())
                    );
                }
                fs::write(self.dir.join("candidate"), front).unwrap();
                if !text.contains(WORDS) {
                    let mut batch = vec![];
                    for id in self.ids {
                        let (tool, args) = if id == CALL {
                            (
                                "delegate",
                                serde_json::json!({"name":"east","task":TASK,"tools":[]}),
                            )
                        } else {
                            (
                                "write",
                                serde_json::json!({"path":"note.txt","content":"x"}),
                            )
                        };
                        batch.push(Piece::Block(Block::Call {
                            id: id.into(),
                            item_id: (self.format == Format::Responses).then(|| format!("fc_{id}")),
                            tool: tool.into(),
                            args: Json(args.to_string()),
                        }));
                    }
                    batch.push(Piece::End(Stop::Calls));
                    batch
                } else {
                    assert_eq!(text.matches(PENDING_RESULT).count(), 2);
                    assert_eq!(text.matches(WORDS).count(), 1);
                    if text.contains(ACK) {
                        assert_eq!(text.matches(RESULT).count(), 1);
                        assert_eq!(text.matches("write (note) Done").count(), 1);
                        done(DONE)
                    } else {
                        assert!(!text.contains(RESULT));
                        done(ACK)
                    }
                }
            };
            Ok(Box::new(model::Reply(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

async fn run(dir: &Path, kill: Option<usize>, format: Format, ids: [&'static str; 2]) {
    let history = if dir.join("parent").exists() {
        journal(dir, parent()).await
    } else {
        vec![]
    };
    let closed = |id| {
        history
            .iter()
            .any(|i| matches!(i.event,Entry::QuestionClosed{id:q,..} if id==q))
    };
    let sent = history
        .iter()
        .any(|i| matches!(&i.event,Entry::Words(m) if m.text==WORDS));
    let disk = crashes::Disk::new(dir, kill);
    let mut parts = Parts::new(
        Arc::new(Pair {
            dir: dir.into(),
            format,
            ids,
        }),
        Gate::new(Box::new(Policy { automatic: false })),
        move |key| disk.store(key),
    );
    parts.hands = Some(Arc::new(Note(dir.join("note.txt"))));
    parts.classify = |_| Kind::Outward;
    let mut settings = opening(dir, format);
    settings.grant.tools.push("write".into());
    settings.tools.push(Tool {
        name: "write".into(),
        about: "Write note".into(),
        schema: Json(r#"{"type":"object"}"#.into()),
    });
    let live = Icarus::new(parts)
        .open(
            parent(),
            settings,
            Open::Either,
            history
                .is_empty()
                .then(|| (GOAL.into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let mut events = live.events_after(0);
    let mut questions = std::collections::HashMap::new();
    loop {
        let to_approve = match events.recv().await.unwrap().kind {
            EventKind::Question {
                id,
                call_id,
                reason,
                ..
            } => {
                assert_eq!(reason, Reason::Permission);
                if let Some(previous) = questions.insert(call_id.clone(), id) {
                    // A crash before the write can leave a fresh revision
                    // requiring permission. Never approve a repeated effect.
                    assert_eq!(call_id, WRITE);
                    assert_ne!(previous, id);
                    assert!(closed(previous));
                    assert!(!dir.join("note.txt").exists());
                    assert_eq!(live.answer(id, Decision::Yes).await.unwrap(), Status::Taken);
                    continue;
                }
                if questions.len() == 2 && !sent {
                    live.say(WORDS, Delivery::Immediate).await.unwrap();
                }
                continue;
            }
            EventKind::Used(r) if r.request == 2 => WRITE,
            EventKind::ToolEnded { call_id, how } if call_id == WRITE => {
                assert_eq!(how, How::Done);
                CALL
            }
            EventKind::Failure(e) => panic!("{e}"),
            EventKind::Ended { answer, .. } => {
                assert_eq!(answer.as_deref(), Some(DONE));
                break;
            }
            _ => continue,
        };
        let id = questions[to_approve];
        if !closed(id) {
            assert_eq!(live.answer(id, Decision::Yes).await.unwrap(), Status::Taken);
        }
    }
    live.close().await.unwrap();
    assert_eq!(fs::read_to_string(dir.join("note.txt")).unwrap(), "x\n");
    let items = journal(dir, parent()).await;
    let outcomes: Vec<_> = items
        .iter()
        .filter_map(|i| match &i.event {
            Entry::Pending { id } => Some(id.as_str()),
            Entry::LateTool {
                id, how: How::Done, ..
            } if id == WRITE => Some("written"),
            Entry::ChildStarted(s) if s.call_id == CALL => Some("started"),
            Entry::ChildSettled(s) if s.call_id == CALL && s.result == RESULT => Some("settled"),
            Entry::ToolResult { .. }
            | Entry::LateTool { .. }
            | Entry::ChildStarted(_)
            | Entry::ChildSettled(_) => panic!("unexpected result"),
            _ => None,
        })
        .collect();
    assert_eq!(outcomes, [ids[0], ids[1], "written", "started", "settled"]);
}

macro_rules! mixed {
    ($name:ident,$format:ident,$ids:expr) => {
        #[tokio::test]
        async fn $name() {
            crashes::sweep(concat!("mixed::", stringify!($name)), async |dir, kill| {
                run(dir, kill, Format::$format, $ids).await
            })
            .await;
        }
    };
}
mixed!(delegate_write_messages, Messages, [CALL, WRITE]);
mixed!(delegate_write_responses, Responses, [CALL, WRITE]);
mixed!(write_delegate_messages, Messages, [WRITE, CALL]);
mixed!(write_delegate_responses, Responses, [WRITE, CALL]);
