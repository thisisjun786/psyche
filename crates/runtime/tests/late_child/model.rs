// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use serde_json::{Value, json};

pub(super) struct Script(pub PathBuf, pub Scene, pub Arc<tokio::sync::Notify>);

pub(super) struct Reply(pub std::vec::IntoIter<Piece>);

impl Answering for Reply {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

impl Model for Script {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.wire_after(request, None)
    }

    fn wire_after(&self, request: &Request, prior: Option<&Receipt>) -> Result<Wire, ModelError> {
        psys_outlets::wire::wire_after(request, self.1.format, "stable", prior)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let pieces = self.reply(wire);
            if self.1.automatic && matches!(pieces.first(), Some(Piece::Text(t)) if t == RESULT) {
                self.2.notified().await;
            }
            Ok(Box::new(Reply(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

fn text(message: &Value, role: &str) -> String {
    assert_eq!(message["role"], role);
    let content = message["content"].as_array().unwrap();
    assert_eq!(content.len(), 1);
    content[0]["text"].as_str().unwrap().into()
}

impl Script {
    fn reply(&self, wire: &Wire) -> Vec<Piece> {
        let done = |s: &str| vec![Piece::Text(s.into()), Piece::End(Stop::Done)];
        let body: Value = serde_json::from_slice(&wire.bytes).unwrap();
        let messages = self.1.format == Format::Messages;
        let input = body[if messages { "messages" } else { "input" }]
            .as_array()
            .unwrap();
        let first = text(&input[0], "user");
        if first == TASK {
            assert_eq!(input.len(), 1);
            assert_eq!(self.1.decision, Decision::Yes);
            assert!(self.0.join("started").exists());
            return done(RESULT);
        }
        assert_eq!(first, GOAL);
        let end = *wire.ends.last().unwrap();
        let accepted = self.0.join("accepted");
        if input.len() > 1 {
            let front = fs::read(accepted).unwrap();
            assert!(wire.plain.starts_with(&front));
            assert!(wire.ends.contains(&front.len()) && end > front.len());
        }
        // The store promotes this candidate only after a parent Answer syncs.
        fs::write(self.0.join("candidate"), &wire.plain[..end]).unwrap();
        if input.len() == 1 {
            if self.1.automatic && !self.0.join("before-answer").exists() {
                fs::File::create_new(self.0.join("before-answer")).unwrap();
                std::process::exit(crashes::AT_GATE);
            }
            return vec![
                Piece::Block(Block::Call {
                    item_id: (!messages).then(|| "fc_survey".into()),
                    id: CALL.into(),
                    tool: "delegate".into(),
                    args: Json(json!({"name":"east","task":TASK,"tools":[]}).to_string()),
                }),
                Piece::End(Stop::Calls),
            ];
        }
        // A subsequent message must never replace the original result slot.
        let pending = format!(
            "<<<TOOL_OUTPUT_DATA_ONLY>>>\n{}\n<<<END_TOOL_OUTPUT_DATA_ONLY>>>",
            PENDING_RESULT
        );
        if messages {
            assert_eq!(input[1]["role"], "assistant");
            assert_eq!(input[2]["role"], "user");
            let call = input[1]["content"].as_array().unwrap();
            let result = input[2]["content"].as_array().unwrap();
            assert_eq!((call.len(), result.len()), (1, 1));
            assert_eq!(call[0]["type"], "tool_use");
            assert_eq!(call[0]["id"], CALL);
            assert_eq!(result[0]["type"], "tool_result");
            assert_eq!(result[0]["tool_use_id"], CALL);
            assert_eq!(result[0]["content"], pending);
            assert_eq!(result[0]["is_error"], false);
        } else {
            assert_eq!(input[1]["type"], "function_call");
            assert_eq!(input[1]["call_id"], CALL);
            assert_eq!(input[2]["type"], "function_call_output");
            assert_eq!(input[2]["call_id"], CALL);
            assert_eq!(input[2]["output"], pending);
        }
        assert_eq!(text(&input[3], "user"), WORDS);
        if input.len() == 4 {
            assert_eq!(self.0.join("started").exists(), self.1.automatic);
            return done(ACK);
        }
        assert_eq!(input.len(), 6);
        assert_eq!(text(&input[4], "assistant"), ACK);
        let outcome = match self.1.decision {
            Decision::Yes => format!("delegate ({CALL}) Done\n{RESULT}"),
            Decision::No => format!("delegate ({CALL}) Blocked\n{DENIED}"),
        };
        assert_eq!(
            crate::session::without_session(&text(&input[5], "user")),
            outcome
        );
        done(DONE)
    }
}
