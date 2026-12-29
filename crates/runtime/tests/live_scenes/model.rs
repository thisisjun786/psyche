// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

struct Stream {
    pieces: std::vec::IntoIter<Piece>,
    hold: Option<Arc<ScriptGate>>,
    recovery: Option<(PathBuf, Cancel)>,
}
impl Answering for Stream {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async move {
            let piece = self.pieces.next()?;
            if matches!(piece, Piece::End(_))
                && let Some(gate) = self.hold.take()
            {
                gate.entered.notify_one();
                gate.release.notified().await;
                if gate.must_continue {
                    assert!(!gate.held.lock().unwrap().as_ref().unwrap().is_cancelled());
                }
            }
            if matches!(piece, Piece::End(_))
                && let Some((dir, token)) = self.recovery.take()
            {
                overflow::record(&dir, overflow::terminal(&token));
            }
            Some(Ok(piece))
        })
    }
}

#[derive(Default)]
pub(super) struct ScriptGate {
    must_continue: bool,
    pub entered: Notify,
    pub release: Notify,
    pub held: Mutex<Option<Cancel>>,
}
pub(super) struct Script {
    dir: PathBuf,
    pub(super) scene: Scene,
    format: Format,
    redirected: bool,
    gate: Arc<ScriptGate>,
    pub candidate: Mutex<Option<Vec<u8>>>,
}
impl std::ops::Deref for Script {
    type Target = ScriptGate;
    fn deref(&self) -> &ScriptGate {
        &self.gate
    }
}

impl Script {
    pub fn new(dir: &Path, scene: Scene, format: Format, redirected: bool) -> Self {
        Self {
            dir: dir.into(),
            scene,
            format,
            redirected,
            gate: Arc::new(ScriptGate {
                must_continue: scene.child(),
                ..Default::default()
            }),
            candidate: Mutex::default(),
        }
    }

    fn call(&self, id: &str, tool: &str, args: &str) -> Piece {
        Piece::Block(Block::Call {
            item_id: (self.format == Format::Responses).then(|| format!("fc_{id}")),
            id: id.into(),
            tool: tool.into(),
            args: Json(args.into()),
        })
    }

    fn reply(&self, wire: &Wire, cancel: &Cancel) -> Result<Stream, ModelError> {
        let text = std::str::from_utf8(&wire.plain).unwrap();
        let mut hold = None;
        let mut recovery = None;
        let done = |s: &str| vec![Piece::Text(s.into()), Piece::End(Stop::Done)];
        let pieces =
            if text.contains(CHILD) && !text.contains("choose route") && !text.contains(URGENT) {
                // The parent also sees CHILD in the call arguments, alongside the original goal.
                assert!(self.dir.join("start-synced").exists());
                // A reopened process gets a new Script. A redirect in this
                // process must leave the original child stream alive.
                assert!(self.held.lock().unwrap().replace(cancel.clone()).is_none());
                if !self.dir.join("ack").exists() {
                    hold = Some(self.gate.clone());
                }
                done(RESULT)
            } else {
                let front = self.dir.join("front");
                if front.exists() {
                    let accepted = fs::read(front).unwrap();
                    assert!(
                        wire.ends.contains(&accepted.len()) && wire.plain.starts_with(&accepted),
                        "last accepted parent front changed before a recorded cut"
                    );
                }
                if text.contains(STALE) {
                    fs::write(self.dir.join("stale-used"), []).unwrap();
                }
                let calls = check_pairs(wire, self.format);
                let summary = text.contains("Write only a concise handoff")
                    || text.contains("Summarize the accepted history");
                if self.scene == Scene::Overflow && self.dir.join("overflow").exists() {
                    overflow::sent(&self.dir, wire, summary);
                    if summary {
                        recovery = Some((self.dir.clone(), cancel.clone()));
                    }
                }
                if summary {
                    if self.scene == Scene::Overflow {
                        assert!(self.held.lock().unwrap().replace(cancel.clone()).is_none());
                        if !self.redirected {
                            hold = Some(self.gate.clone());
                        }
                        done(ACCEPTED)
                    } else if !self.redirected
                        && !text.contains(URGENT)
                        && self.held.lock().unwrap().is_none()
                    {
                        *self.held.lock().unwrap() = Some(cancel.clone());
                        hold = Some(self.gate.clone());
                        done(STALE)
                    } else {
                        if !self.scene.overflow() {
                            assert_eq!(text.matches(URGENT).count(), 1);
                        }
                        done(FRESH)
                    }
                } else if text.contains(URGENT) {
                    assert_eq!(text.matches(URGENT).count(), 1);
                    fs::write(self.dir.join("replacement"), &wire.bytes).unwrap();
                    if self.scene.child() {
                        if self.scene == Scene::Shell {
                            assert_eq!(calls, ["survey_one", "shell_one"]);
                        } else {
                            assert_eq!(calls, ["survey_one"]);
                        }
                        if text.contains(RESULT) {
                            assert_eq!(text.matches(RESULT).count(), 1);
                            fs::write(self.dir.join("delivered"), &wire.bytes).unwrap();
                            done(DONE)
                        } else {
                            assert!(text.contains(PENDING_RESULT));
                            assert!(!text.contains(ACK), "child outcome was not delivered");
                            done(ACK)
                        }
                    } else {
                        assert!(
                            if self.scene == Scene::Overflow {
                                text.contains(ACCEPTED)
                            } else {
                                text.contains(FRESH) || text.contains(STALE)
                            },
                            "missing handoff"
                        );
                        done(DONE)
                    }
                } else if self.scene.child() {
                    assert!(!text.contains("survey_one"), "missing immediate words");
                    let mut batch = vec![self.call(
                        "survey_one",
                        "delegate",
                        r#"{"name":"east","task":"inspect the eastern bridge","tools":[]}"#,
                    )];
                    if self.scene == Scene::Shell {
                        batch.push(self.call("shell_one", "shell", r#"{"command":"read line"}"#));
                    }
                    batch.push(Piece::End(Stop::Calls));
                    batch
                } else if text.contains("probe_one") {
                    assert!(self.scene.overflow(), "expected automatic shortening");
                    if self.scene == Scene::Overflow {
                        overflow::record(&self.dir, "refused");
                    }
                    return Err(ModelError::TooLong);
                } else {
                    vec![
                        Piece::Usage(Usage {
                            input: Some(2300),
                            output: Some(700),
                            ..Default::default()
                        }),
                        Piece::Block(Block::Text("work ".repeat(530))),
                        self.call("probe_one", "unavailable", "{}"),
                        Piece::End(Stop::Calls),
                    ]
                }
            };
        Ok(Stream {
            pieces: pieces.into_iter(),
            hold,
            recovery,
        })
    }
}

impl Model for Script {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.wire_after(request, None)
    }
    fn wire_after(&self, request: &Request, prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        psyche_outlets::wire::wire_after(request, self.format, "stable", prior)
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let stream = self.reply(wire, cancel)?;
            if stream.hold.is_none()
                && !stream
                    .pieces
                    .as_slice()
                    .iter()
                    .any(|p| matches!(p,Piece::Text(t) if t==RESULT || t==FRESH))
            {
                *self.candidate.lock().unwrap() =
                    Some(wire.plain[..*wire.ends.last().unwrap()].to_vec());
            }
            Ok(Box::new(stream) as Box<dyn Answering>)
        })
    }
}

// Check the actual provider payload. A later text mentioning a call ID
// cannot stand in for the required result block.
fn check_pairs(wire: &Wire, format: Format) -> Vec<String> {
    let body: serde_json::Value = serde_json::from_slice(&wire.bytes).unwrap();
    let mut pending = std::collections::BTreeSet::new();
    let mut calls = Vec::new();
    let blocks: Vec<_> = match format {
        Format::Messages => body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|m| m["content"].as_array().unwrap())
            .collect(),
        Format::Responses => body["input"].as_array().unwrap().iter().collect(),
    };
    for block in blocks {
        match block["type"]
            .as_str()
            .or_else(|| block["role"].as_str())
            .unwrap()
        {
            kind @ ("tool_use" | "function_call") => {
                let field = if kind == "tool_use" { "id" } else { "call_id" };
                let id = block[field].as_str().unwrap();
                assert!(pending.insert(id));
                calls.push(id.to_owned());
            }
            "tool_result" => assert!(pending.remove(block["tool_use_id"].as_str().unwrap())),
            "function_call_output" => assert!(pending.remove(block["call_id"].as_str().unwrap())),
            _ => assert!(pending.is_empty(), "intervening text before {pending:?}"),
        }
    }
    assert!(pending.is_empty(), "no results for {pending:?}");
    calls
}
