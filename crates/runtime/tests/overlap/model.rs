// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use serde_json::{Value, json};

struct Stream(std::vec::IntoIter<Piece>);

impl Answering for Stream {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async move { self.0.next().map(Ok) })
    }
}

pub(super) struct Script {
    pub dir: PathBuf,
    scene: Scene,
    pub entered: [Notify; 3],
    pub release: [Notify; 3],
    pub acknowledged: Notify,
}

fn done(text: &str) -> Vec<Piece> {
    vec![Piece::Text(text.into()), Piece::End(Stop::Done)]
}

impl Script {
    pub fn new(dir: &Path, scene: Scene) -> Self {
        Self {
            dir: dir.into(),
            scene,
            entered: Default::default(),
            release: Default::default(),
            acknowledged: Notify::new(),
        }
    }

    fn parent_reply(&self, wire: &Wire, text: &str) -> Vec<Piece> {
        let front = &wire.plain[..*wire.ends.last().unwrap()];
        assert_eq!(text.matches(GOAL).count(), 1);
        fs::write(self.dir.join("candidate"), front).unwrap();
        let accepted = self.dir.join("accepted");
        if !accepted.exists() {
            let mut reply = vec![];
            for (i, &id) in ID[..self.scene.order.len()].iter().enumerate() {
                let args = json!({"name":id, "task":TASK[i], "tools":[]});
                reply.push(Piece::Block(Block::Call {
                    item_id: (self.scene.format == Format::Responses).then(|| format!("fc_{id}")),
                    id: id.into(),
                    tool: "delegate".into(),
                    args: Json(args.to_string()),
                }));
            }
            reply.push(Piece::End(Stop::Calls));
            return reply;
        }
        let previous = fs::read(accepted).unwrap();
        assert!(front.len() > previous.len() && front.starts_with(&previous));
        assert!(wire.ends.contains(&previous.len()));
        self.check_slots(wire);
        let ack = self.dir.join("ack").exists();
        assert_eq!(text.matches(UPDATE).count(), usize::from(self.scene.words));
        assert_eq!(text.matches(ACK).count(), usize::from(ack));
        let complete = !self.scene.words || ack;
        let mut before = text.find(ACK).unwrap_or(0);
        for i in (0..self.scene.order.len()).rev() {
            assert_eq!(text.matches(RESULT[i]).count(), usize::from(complete));
            if complete {
                let pos = text.find(RESULT[i]).unwrap();
                assert!(pos > before);
                before = pos;
                if i < self.scene.placeholders() {
                    assert!(text.contains(&format!("delegate ({}) Done\\n{}", ID[i], RESULT[i])));
                }
            }
        }
        done(if complete { DONE } else { ACK })
    }

    fn check_slots(&self, wire: &Wire) {
        let body: Value = serde_json::from_slice(&wire.bytes).unwrap();
        let blocks: Vec<_> = match self.scene.format {
            Format::Messages => body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|m| m["content"].as_array().unwrap())
                .collect(),
            Format::Responses => body["input"].as_array().unwrap().iter().collect(),
        };
        let n = self.scene.order.len();
        let mut slots = vec![];
        for block in blocks {
            let (id, value) = match block["type"].as_str() {
                Some("tool_use") => (&block["id"], &block["name"]),
                Some("function_call") => (&block["call_id"], &block["name"]),
                Some("tool_result") => (&block["tool_use_id"], &block["content"]),
                Some("function_call_output") => (&block["call_id"], &block["output"]),
                _ => {
                    assert!(slots.is_empty() || slots.len() == 2 * n);
                    continue;
                }
            };
            slots.push((
                id.as_str().unwrap(),
                crate::session::without_session(value.as_str().unwrap()),
            ));
        }
        assert_eq!(slots.len(), 2 * n);
        for i in 0..n {
            assert_eq!(slots[i], (ID[i], "delegate".to_owned()));
            let value = if i < self.scene.placeholders() {
                PENDING_RESULT
            } else {
                RESULT[i]
            };
            let framed =
                format!("<<<TOOL_OUTPUT_DATA_ONLY>>>\n{value}\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>");
            assert_eq!(slots[n + i], (ID[i], framed));
        }
    }
}

impl Model for Script {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.wire_after(request, None)
    }

    fn wire_after(&self, request: &Request, prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        psys_outlets::wire::wire_after(request, self.scene.format, "stable", prior)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let text = std::str::from_utf8(&wire.plain).unwrap();
            let pieces = if text.contains(GOAL) {
                self.parent_reply(wire, text)
            } else {
                let i = TASK.iter().position(|&task| text.contains(task)).unwrap();
                self.entered[i].notify_one();
                self.release[i].notified().await;
                assert!(!cancel.is_cancelled());
                done(RESULT[i])
            };
            Ok(Box::new(Stream(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}
