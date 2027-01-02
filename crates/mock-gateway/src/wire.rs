//! A scripted answer in the event format of the endpoint that was asked.
//! [`Reply`](crate::Reply) values become chat completion chunks first, and the other two formats are made from those.

use serde_json::{Value, json};

#[derive(Clone, Copy)]
pub(crate) enum Wire {
    Chat,
    Responses,
    Messages,
}

impl Wire {
    pub(crate) fn of(path: &str) -> Self {
        let path = path.split('?').next().unwrap_or(path);
        if path.ends_with("/responses") {
            Self::Responses
        } else if path.ends_with("/messages") {
            Self::Messages
        } else {
            Self::Chat
        }
    }

    /// One part per chunk, so that a reply can pause between two of them, and with `done` one more that ends the answer.
    pub(crate) fn parts(self, chunks: &[Value], done: bool) -> Vec<String> {
        if let Self::Chat = self {
            let tail = done.then(|| "data: [DONE]\n\n".into());
            let chunks = chunks.iter().map(|chunk| format!("data: {chunk}\n\n"));
            return chunks.chain(tail).collect();
        }
        let usage = chunks.iter().map(|c| &c["usage"]).find(|u| u.is_object());
        let mut answer = Answer {
            wire: self,
            model: chunks.first().map_or(Value::Null, |c| c["model"].clone()),
            usage: usage.map_or(Value::Null, |u| self.counts(u)),
            started: false,
            open: None,
            items: Vec::new(),
            out: String::new(),
        };
        let mut parts = Vec::new();
        for chunk in chunks {
            answer.chunk(chunk);
            parts.push(std::mem::take(&mut answer.out));
        }
        if done {
            answer.end();
            parts.push(answer.out);
        }
        parts
    }

    /// Token counts under the names of this format. Counts that already use them stay as the script wrote them.
    fn counts(self, usage: &Value) -> Value {
        let Some(prompt) = usage["prompt_tokens"].as_u64() else {
            return usage.clone();
        };
        let output = &usage["completion_tokens"];
        let cached = usage["prompt_tokens_details"]["cached_tokens"]
            .as_u64()
            .or_else(|| usage["prompt_cache_hit_tokens"].as_u64())
            .unwrap_or(0);
        if let Self::Messages = self {
            let plain = prompt.saturating_sub(cached);
            json!({"input_tokens": plain, "cache_read_input_tokens": cached, "output_tokens": output})
        } else {
            json!({"input_tokens": prompt, "input_tokens_details": {"cached_tokens": cached}, "output_tokens": output})
        }
    }
}

/// The text or call that is being streamed.
enum Open {
    Text(String),
    Call {
        id: String,
        name: String,
        arguments: String,
    },
}

struct Answer {
    wire: Wire,
    model: Value,
    usage: Value,
    started: bool,
    open: Option<Open>,
    /// Finished output items. Messages needs only their number.
    items: Vec<Value>,
    out: String,
}

impl Answer {
    fn emit(&mut self, kind: &str, mut data: Value) {
        data["type"] = json!(kind);
        self.out += &format!("event: {kind}\ndata: {data}\n\n");
    }

    fn start(&mut self) {
        if std::mem::replace(&mut self.started, true) {
            return;
        }
        match self.wire {
            Wire::Messages => {
                let mut message = json!({"id": "msg_mock", "type": "message", "role": "assistant", "content": [],
                    "model": self.model, "stop_reason": null, "usage": self.usage});
                if self.usage.is_null() {
                    message["usage"] = json!({"input_tokens": 0, "output_tokens": 0});
                }
                self.emit("message_start", json!({"message": message}));
            }
            _ => {
                let response = json!({"id": "resp_mock", "object": "response", "status": "in_progress",
                    "model": self.model, "output": []});
                self.emit("response.created", json!({"response": response}));
            }
        }
    }

    fn chunk(&mut self, chunk: &Value) {
        self.start();
        let choice = &chunk["choices"][0];
        if let Some(text) = choice["delta"]["content"].as_str() {
            self.text(text);
        }
        for call in choice["delta"]["tool_calls"]
            .as_array()
            .into_iter()
            .flatten()
        {
            self.call(call);
        }
        if let Some(reason) = choice["finish_reason"].as_str() {
            self.close();
            if let Wire::Messages = self.wire {
                let reason = if reason == "tool_calls" {
                    "tool_use"
                } else {
                    "end_turn"
                };
                let usage = if self.usage.is_null() {
                    json!({"output_tokens": 0})
                } else {
                    self.usage.clone()
                };
                let delta = json!({"stop_reason": reason, "stop_sequence": null});
                self.emit("message_delta", json!({"delta": delta, "usage": usage}));
            }
        }
    }

    fn text(&mut self, text: &str) {
        if !matches!(self.open, Some(Open::Text(_))) {
            self.close();
            self.open(Open::Text(String::new()));
        }
        if let Some(Open::Text(all)) = &mut self.open {
            all.push_str(text);
        }
        let index = self.items.len();
        match self.wire {
            Wire::Messages => self.emit(
                "content_block_delta",
                json!({"index": index, "delta": {"type": "text_delta", "text": text}}),
            ),
            _ => self.emit(
                "response.output_text.delta",
                json!({"item_id": format!("item_{index}"), "output_index": index, "content_index": 0, "delta": text}),
            ),
        }
    }

    /// The chunk that names a call starts it. Later ones carry more of its arguments.
    fn call(&mut self, call: &Value) {
        let function = &call["function"];
        if let (Some(id), Some(name)) = (call["id"].as_str(), function["name"].as_str()) {
            self.close();
            self.open(Open::Call {
                id: id.into(),
                name: name.into(),
                arguments: String::new(),
            });
        }
        let more = function["arguments"].as_str().unwrap_or_default();
        if let Some(Open::Call { arguments, .. }) = &mut self.open {
            arguments.push_str(more);
        }
        let index = self.items.len();
        match self.wire {
            _ if more.is_empty() => {}
            Wire::Messages => self.emit(
                "content_block_delta",
                json!({"index": index, "delta": {"type": "input_json_delta", "partial_json": more}}),
            ),
            _ => self.emit(
                "response.function_call_arguments.delta",
                json!({"item_id": format!("item_{index}"), "output_index": index, "delta": more}),
            ),
        }
    }

    fn open(&mut self, open: Open) {
        let index = self.items.len();
        if let Wire::Messages = self.wire {
            let block = match &open {
                Open::Text(_) => json!({"type": "text", "text": ""}),
                Open::Call { id, name, .. } => {
                    json!({"type": "tool_use", "id": id, "name": name, "input": {}})
                }
            };
            self.emit(
                "content_block_start",
                json!({"index": index, "content_block": block}),
            );
        } else {
            let item = item(index, &open, "in_progress");
            self.emit(
                "response.output_item.added",
                json!({"output_index": index, "item": item}),
            );
        }
        self.open = Some(open);
    }

    fn close(&mut self) {
        let Some(open) = self.open.take() else {
            return;
        };
        let index = self.items.len();
        let item = item(index, &open, "completed");
        if let Wire::Messages = self.wire {
            self.emit("content_block_stop", json!({"index": index}));
        } else {
            self.emit(
                "response.output_item.done",
                json!({"output_index": index, "item": item}),
            );
        }
        self.items.push(item);
    }

    fn end(&mut self) {
        if let Wire::Messages = self.wire {
            return self.emit("message_stop", json!({}));
        }
        let response = json!({"id": "resp_mock", "object": "response", "status": "completed",
            "model": self.model, "output": self.items, "usage": self.usage});
        self.emit("response.completed", json!({"response": response}));
    }
}

/// An output item of the Responses format.
fn item(index: usize, open: &Open, status: &str) -> Value {
    let id = format!("item_{index}");
    match open {
        Open::Text(text) => {
            let content = json!([{"type": "output_text", "text": text, "annotations": []}]);
            json!({"id": id, "type": "message", "role": "assistant", "status": status, "content": content})
        }
        Open::Call {
            id: call,
            name,
            arguments,
        } => {
            json!({"id": id, "type": "function_call", "call_id": call, "name": name, "arguments": arguments, "status": status})
        }
    }
}
