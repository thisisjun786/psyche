// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

struct Stream(std::vec::IntoIter<Piece>);

impl Answering for Stream {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async move { self.0.next().map(Ok) })
    }
}

pub(super) struct Script {
    pub dir: PathBuf,
    format: Format,
    pub entered: [Notify; 2],
    reverse: bool,
    pub acknowledged: Notify,
    pub candidate: Mutex<Option<Vec<u8>>>,
}

impl Script {
    pub fn new(dir: &Path, format: Format, reverse: bool) -> Self {
        Self {
            dir: dir.into(),
            format,
            entered: Default::default(),
            reverse,
            acknowledged: Notify::new(),
            candidate: Mutex::default(),
        }
    }

    pub async fn wait_for_ack(&self) {
        if !self.dir.join("ack").exists() {
            self.acknowledged.notified().await;
        }
    }

    fn call(&self, i: usize) -> Piece {
        let id = ID[i];
        let name = ["east", "west"][i];
        let args = serde_json::json!({"name":name,"task":TASK[i],"tools":[]});
        Piece::Block(Block::Call {
            item_id: (self.format == Format::Responses).then(|| format!("fc_{id}")),
            id: id.into(),
            tool: "delegate".into(),
            args: Json(args.to_string()),
        })
    }

    fn parent_reply(&self, wire: &Wire, text: &str) -> Vec<Piece> {
        let front = &wire.plain[..*wire.ends.last().unwrap()];
        let path = self.dir.join("front");
        if path.exists() {
            let accepted = fs::read(path).unwrap();
            assert!(front.len() > accepted.len());
            assert!(wire.ends.contains(&accepted.len()) && front.starts_with(&accepted));
        }
        assert!(
            self.candidate
                .lock()
                .unwrap()
                .replace(front.into())
                .is_none()
        );
        assert_eq!(text.matches(GOAL).count(), 1);
        if !text.contains(ID[0]) {
            return vec![self.call(0), self.call(1), Piece::End(Stop::Calls)];
        }
        check_slots(wire, self.format);
        for value in [PENDING_RESULT, UPDATE, RESULT[1]] {
            assert_eq!(text.matches(value).count(), 1, "{text}");
        }
        if !text.contains(ACK) {
            assert!(!text.contains(RESULT[0]));
            return done(ACK);
        }
        assert_eq!(text.matches(ACK).count(), 1);
        assert_eq!(text.matches(RESULT[0]).count(), 1);
        assert!(text.find(ACK).unwrap() < text.find(RESULT[0]).unwrap());
        assert!(text.contains(&format!("delegate ({}) Done\\n{}", ID[0], RESULT[0])));
        done(DONE)
    }
}

fn done(text: &str) -> Vec<Piece> {
    vec![Piece::Text(text.into()), Piece::End(Stop::Done)]
}

impl Model for Script {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.wire_after(request, None)
    }

    fn wire_after(&self, request: &Request, prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        psys_outlets::wire::wire_after(request, self.format, "stable", prior)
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
                // East is either already running or waiting for approval.
                if i == 0 {
                    if self.reverse {
                        assert!(self.dir.join("ack").exists());
                    } else {
                        self.wait_for_ack().await;
                    }
                }
                assert!(!cancel.is_cancelled());
                done(RESULT[i])
            };
            Ok(Box::new(Stream(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

fn check_slots(wire: &Wire, format: Format) {
    let body: serde_json::Value = serde_json::from_slice(&wire.bytes).unwrap();
    let blocks: Vec<_> = match format {
        Format::Messages => body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|m| m["content"].as_array().unwrap())
            .collect(),
        Format::Responses => body["input"].as_array().unwrap().iter().collect(),
    };
    let mut slots: Vec<(&str, String)> = vec![];
    for b in blocks {
        let (id, value) = match b["type"].as_str() {
            Some("tool_use") => (&b["id"], &b["name"]),
            Some("function_call") => (&b["call_id"], &b["name"]),
            Some("tool_result") => (&b["tool_use_id"], &b["content"]),
            Some("function_call_output") => (&b["call_id"], &b["output"]),
            _ => {
                assert!(slots.is_empty() || slots.len() == 4);
                continue;
            }
        };
        slots.push((
            id.as_str().unwrap(),
            crate::session::without_session(value.as_str().unwrap()),
        ));
    }
    assert_eq!(
        slots,
        [
            (ID[0], "delegate".into()),
            (ID[1], "delegate".into()),
            (
                ID[0],
                format!(
                    "<<<TOOL_OUTPUT_DATA_ONLY>>>\n{PENDING_RESULT}\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>"
                )
            ),
            (
                ID[1],
                format!(
                    "<<<TOOL_OUTPUT_DATA_ONLY>>>\n{}\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>",
                    RESULT[1]
                )
            ),
        ]
    );
}
