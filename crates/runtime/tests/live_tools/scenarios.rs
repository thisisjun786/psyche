// SPDX-License-Identifier: AGPL-3.0-only
use crate::*;
use psyche_outlets::outlets::{ActsAfter, ActsIn, Cx, Plug, PlugError};

struct Turns {
    batches: &'static [&'static [&'static str]],
    turn: AtomicUsize,
}

impl Model for Turns {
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
            let call = |slot: &str, tool: &str| {
                Piece::Block(Block::Call {
                    item_id: None,
                    id: format!("{slot}_{turn}"),
                    tool: tool.into(),
                    args: Json(ARGS.into()),
                })
            };
            let reply: Box<dyn Answering> = match self.batches.get(turn).copied() {
                Some([a, b, c]) => Box::new(Pieces(
                    [
                        call("a", a),
                        call("b", b),
                        call("c", c),
                        Piece::End(Stop::Calls),
                    ]
                    .into_iter(),
                )),
                Some([a, b]) => Box::new(Pieces(
                    [call("a", a), call("b", b), Piece::End(Stop::Calls)].into_iter(),
                )),
                Some([a]) => Box::new(Pieces([call("a", a), Piece::End(Stop::Calls)].into_iter())),
                Some(_) => panic!("expected one to three calls"),
                None => {
                    // Echo model-visible text so tests can verify summary and note delivery.
                    let body: serde_json::Value = serde_json::from_slice(&wire.bytes).unwrap();
                    let messages = body["messages"].as_array().unwrap();
                    let text = messages
                        .iter()
                        .flat_map(|message| message["content"].as_array().unwrap())
                        .filter_map(|block| block["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    Box::new(Pieces(
                        [Piece::Text(text), Piece::End(Stop::Done)].into_iter(),
                    ))
                }
            };
            Ok(reply)
        })
    }
}

pub(crate) fn scenario(
    path: &Path,
    batches: &'static [&'static [&'static str]],
    ask: bool,
) -> (Parts, Arc<Counts>) {
    let script = Turns {
        batches,
        turn: AtomicUsize::new(0),
    };
    let (parts, _, counts) = fixture(path, script, ask);
    (parts, counts)
}

pub(super) struct BatchNote;

impl Plug<ActsAfter> for BatchNote {
    fn name(&self) -> &str {
        "batch"
    }

    fn at<'a>(
        &'a self,
        input: &'a ActsIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            let text = input
                .settled
                .iter()
                .map(|act| format!("{} {:?}", act.tool, act.how))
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
