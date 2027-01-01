// SPDX-License-Identifier: AGPL-3.0-only
//! Lossless model values inside a record. The enclosing reader supplies the sequence.

use psys_outlets::store::StoreError;
use psys_types::{Answer, Block, FileRef, Format, Json, Receipt, Reset, Stop, Tool};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};

const DAMAGED: StoreError = StoreError::Damaged { seq: 0 };

// An unknown value is explicitly null. A missing field means the record is incomplete.
fn field<'a, T: Deserialize<'a>>(v: &'a Value, key: &str) -> Result<T, StoreError> {
    T::deserialize(v.get(key).ok_or(DAMAGED)?).map_err(|_| DAMAGED)
}

fn raw(v: &Value, key: &str) -> Result<Json, StoreError> {
    let text: &str = field(v, key)?;
    // Validate without replacing the original spelling or surrounding whitespace.
    serde_json::from_str::<&RawValue>(text).map_err(|_| DAMAGED)?;
    Ok(Json(text.to_owned()))
}

pub(super) fn encode_file(file: &FileRef) -> Value {
    json!({
        "sha256": file.sha256, "size": file.size, "mime": file.mime, "name": file.name
    })
}

pub(super) fn decode_file(v: &Value) -> Result<FileRef, StoreError> {
    let file = FileRef {
        sha256: field(v, "sha256")?,
        size: field(v, "size")?,
        mime: field(v, "mime")?,
        name: field(v, "name")?,
    };
    // The hash becomes a file name, so nothing else may stand there.
    if crate::files::is_hash(&file.sha256) {
        Ok(file)
    } else {
        Err(DAMAGED)
    }
}

pub(super) fn encode_block(x: &Block) -> Value {
    match x {
        Block::Text(text) => json!({"kind": "text", "text": text}),
        // An inline picture has no original to refer to. Only old records do this.
        Block::Media {
            file,
            data: Some(base64),
        } if file.sha256.is_empty() => {
            json!({"kind": "image", "mime": file.mime, "base64": &**base64})
        }
        Block::Media { file, .. } => json!({"kind": "media", "file": encode_file(file)}),
        Block::Call {
            id,
            item_id,
            tool,
            args,
        } => json!({
            "kind": "call", "id": id, "item_id": item_id, "tool": tool, "args": args.0
        }),
        Block::Result { id, text, error } => json!({
            "kind": "result", "id": id, "text": text, "error": error
        }),
        Block::Opaque {
            provider,
            model,
            raw,
        } => json!({
            "kind": "opaque", "provider": provider, "model": model, "raw": raw.0
        }),
    }
}

pub(super) fn decode_block(v: &Value) -> Result<Block, StoreError> {
    Ok(match field::<&str>(v, "kind")? {
        "text" => Block::Text(field(v, "text")?),
        "image" => Block::inline_image(field::<String>(v, "mime")?, field::<String>(v, "base64")?),
        "media" => Block::Media {
            file: decode_file(v.get("file").ok_or(DAMAGED)?)?,
            data: None,
        },
        "call" => Block::Call {
            id: field(v, "id")?,
            item_id: field(v, "item_id")?,
            tool: field(v, "tool")?,
            args: raw(v, "args")?,
        },
        "result" => Block::Result {
            id: field(v, "id")?,
            text: field(v, "text")?,
            error: field(v, "error")?,
        },
        "opaque" => Block::Opaque {
            provider: field(v, "provider")?,
            model: field(v, "model")?,
            raw: raw(v, "raw")?,
        },
        _ => return Err(DAMAGED),
    })
}

pub(super) fn encode_answer(x: &Answer) -> Value {
    let end = x.end.as_ref().map(|stop| match stop {
        Stop::Done => "done",
        Stop::Calls => "calls",
        Stop::CutOff => "cut_off",
        Stop::Refused => "refused",
    });
    json!({
        "blocks": x.blocks.iter().map(encode_block).collect::<Vec<_>>(),
        "end": end,
        "native_stop": x.native_stop,
    })
}

pub(super) fn decode_answer(v: &Value) -> Result<Answer, StoreError> {
    let blocks = v["blocks"].as_array().ok_or(DAMAGED)?;
    Ok(Answer {
        blocks: blocks.iter().map(decode_block).collect::<Result<_, _>>()?,
        end: match field::<Option<&str>>(v, "end")? {
            None => None,
            Some("done") => Some(Stop::Done),
            Some("calls") => Some(Stop::Calls),
            Some("cut_off") => Some(Stop::CutOff),
            Some("refused") => Some(Stop::Refused),
            Some(_) => return Err(DAMAGED),
        },
        native_stop: field(v, "native_stop")?,
    })
}

pub(super) fn encode_receipt(x: &Receipt) -> Value {
    let reset = x.reset.map(|reason| match reason {
        Reset::Shortened => "shortened",
        Reset::ModelChanged => "model_changed",
        Reset::Withdrawn => "withdrawn",
    });
    let mut line = json!({
        "rejected": x.rejected,
        "request": x.request,
        "attempt": x.attempt,
        "model": x.model,
        "format": x.format.name(),
        "sent_ms": x.sent_ms,
        "first_piece_ms": x.first_piece_ms,
        "ended_ms": x.ended_ms,
        "plain": x.plain,
        "read": x.read,
        "written": x.written,
        "output": x.output,
        "actual_model": x.actual_model,
        "account": x.account,
        "front_len": x.front_len,
        "front": x.front,
        "reset": reset,
        "miss_reason": x.miss_reason,
    });
    if let Some(cost) = &x.cost_usd {
        line["cost_usd"] = json!(cost);
    }
    if let Some(status) = x.http_status {
        line["http_status"] = json!(status);
    }
    if let Some(wait) = x.retry_after_ms {
        line["retry_after_ms"] = json!(wait);
    }
    if let Some(route) = &x.route {
        line["route"] = json!(route);
    }
    line
}

pub(super) fn decode_receipt(v: &Value) -> Result<Receipt, StoreError> {
    let name: &str = field(v, "format")?;
    let format = [Format::Messages, Format::Responses]
        .into_iter()
        .find(|format| format.name() == name)
        .ok_or(DAMAGED)?;
    Ok(Receipt {
        // Receipts written before rejection accounting lack this field.
        rejected: match v.get("rejected") {
            None => false,
            Some(value) => value.as_bool().ok_or(DAMAGED)?,
        },
        request: field(v, "request")?,
        attempt: field(v, "attempt")?,
        model: field(v, "model")?,
        format,
        sent_ms: field(v, "sent_ms")?,
        first_piece_ms: field(v, "first_piece_ms")?,
        ended_ms: field(v, "ended_ms")?,
        plain: field(v, "plain")?,
        read: field(v, "read")?,
        written: field(v, "written")?,
        output: field(v, "output")?,
        actual_model: field(v, "actual_model")?,
        account: field(v, "account")?,
        front_len: field(v, "front_len")?,
        front: field(v, "front")?,
        reset: match field::<Option<&str>>(v, "reset")? {
            None => None,
            Some("shortened") => Some(Reset::Shortened),
            Some("model_changed") => Some(Reset::ModelChanged),
            Some("withdrawn") => Some(Reset::Withdrawn),
            Some(_) => return Err(DAMAGED),
        },
        miss_reason: field(v, "miss_reason")?,
        cost_usd: match v.get("cost_usd") {
            None => None,
            Some(_) => field(v, "cost_usd")?,
        },
        http_status: match v.get("http_status") {
            None => None,
            Some(_) => field(v, "http_status")?,
        },
        retry_after_ms: match v.get("retry_after_ms") {
            None => None,
            Some(_) => field(v, "retry_after_ms")?,
        },
        route: match v.get("route") {
            None => None,
            Some(_) => field(v, "route")?,
        },
    })
}

pub(super) fn encode_tool(x: &Tool) -> Value {
    json!({"name": x.name, "about": x.about, "schema": x.schema.0})
}

pub(super) fn decode_tool(v: &Value) -> Result<Tool, StoreError> {
    Ok(Tool {
        name: field(v, "name")?,
        about: field(v, "about")?,
        schema: raw(v, "schema")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(v: Value) -> Value {
        serde_json::from_str(&v.to_string()).unwrap()
    }

    #[test]
    fn replay_preserves_provider_bytes_and_call_identity() {
        let tool = Tool {
            name: "lookup".into(),
            about: "Look up a value".into(),
            schema: Json(" { \"type\": \"object\", \"properties\": {} }\n".into()),
        };
        assert_eq!(decode_tool(&stored(encode_tool(&tool))), Ok(tool));
        let mut answer = Answer {
            blocks: vec![
                Block::Text("first\nsecond".into()),
                Block::inline_image("image/png", "/w=="),
                Block::Media {
                    file: FileRef {
                        sha256: "0a".repeat(32),
                        size: 7,
                        mime: "application/pdf".into(),
                        name: "보고서.pdf".into(),
                    },
                    data: None,
                },
                Block::Opaque {
                    provider: Format::Messages.name().into(),
                    model: "a".into(),
                    raw: Json(r#"{"type":"thinking", "thinking":"x","signature":"s+/="}"#.into()),
                },
                Block::Opaque {
                    provider: Format::Responses.name().into(),
                    model: "b".into(),
                    raw: Json(
                        r#"{"type":"reasoning","id":"r","encrypted_content":"abc","summary":[]}"#
                            .into(),
                    ),
                },
                Block::Call {
                    id: "call-1".into(),
                    item_id: Some("item-2".into()),
                    tool: "lookup".into(),
                    args: Json(r#" { "z":1.00e+2, "a":"\u0061" } "#.into()),
                },
                Block::Result {
                    id: "call-1".into(),
                    text: "failed".into(),
                    error: true,
                },
            ],
            end: None,
            native_stop: None,
        };
        assert_eq!(
            decode_answer(&stored(encode_answer(&answer))).unwrap(),
            answer
        );
        answer.native_stop = Some("tool_use".into());
        for end in [Stop::Done, Stop::Calls, Stop::CutOff, Stop::Refused] {
            answer.end = Some(end);
            assert_eq!(
                decode_answer(&stored(encode_answer(&answer))).unwrap(),
                answer
            );
        }
    }

    fn receipt() -> Receipt {
        Receipt {
            request: 17,
            attempt: 2,
            model: "requested".into(),
            format: Format::Messages,
            sent_ms: 123,
            first_piece_ms: Some(150),
            ended_ms: u64::MAX,
            plain: Some(0),
            read: Some(100),
            written: None,
            output: Some(9),
            actual_model: Some("served".into()),
            account: Some("account".into()),
            front_len: 1025,
            front: std::array::from_fn(|i| 255 - i as u8),
            reset: None,
            rejected: false,
            miss_reason: Some("unknown".into()),
            cost_usd: None,
            http_status: None,
            retry_after_ms: None,
            route: None,
        }
    }

    #[test]
    fn old_receipts_default_to_not_rejected() {
        let mut line = encode_receipt(&receipt());
        // A receipt without a cost keeps the bytes it always had.
        assert!(line.get("cost_usd").is_none());
        line.as_object_mut().unwrap().remove("rejected");
        let old = decode_receipt(&stored(line)).unwrap();
        assert!(!old.rejected);
        let mut rejected = old;
        rejected.rejected = true;
        rejected.cost_usd = Some("0.000007000000000001".into());
        rejected.http_status = Some(429);
        rejected.retry_after_ms = Some(u64::MAX);
        assert_eq!(
            decode_receipt(&stored(encode_receipt(&rejected))).unwrap(),
            rejected
        );
    }

    #[test]
    fn receipts_distinguish_unknown_counts_from_zero() {
        let mut x = receipt();
        assert_eq!(decode_receipt(&stored(encode_receipt(&x))).unwrap(), x);
        x.format = Format::Responses;
        x.first_piece_ms = None;
        x.plain = None;
        x.read = None;
        x.written = Some(u64::MAX);
        x.output = None;
        x.actual_model = None;
        x.account = None;
        x.miss_reason = None;
        for reset in [Reset::Shortened, Reset::ModelChanged, Reset::Withdrawn] {
            x.reset = Some(reset);
            assert_eq!(decode_receipt(&stored(encode_receipt(&x))).unwrap(), x);
        }
    }

    #[test]
    fn malformed_fields_damage_the_whole_value() {
        let call = json!({"kind":"call","id":"c","item_id":null,"tool":"t","args":"{"});
        assert_eq!(decode_block(&call), Err(DAMAGED));
        assert_eq!(
            decode_answer(&json!({"blocks":[call],"end":null,"native_stop":null})),
            Err(DAMAGED)
        );
        assert_eq!(
            decode_answer(&json!({"blocks":[],"end":"other","native_stop":null})),
            Err(DAMAGED)
        );
        assert_eq!(
            decode_tool(&json!({"name":"t","about":"","schema":{}})),
            Err(DAMAGED)
        );
        for (key, bad) in [
            ("rejected", Value::Null),
            ("attempt", json!(-1)),
            ("sent_ms", Value::Null),
            ("first_piece_ms", json!(-1)),
            ("ended_ms", Value::Null),
            ("read", json!("0")),
            ("format", json!("unknown")),
            ("reset", json!("unknown")),
            ("front", json!(vec![0; 31])),
            ("front", json!(vec![0; 33])),
            ("front", json!(vec![256; 32])),
        ] {
            let mut v = encode_receipt(&receipt());
            v[key] = bad;
            assert_eq!(decode_receipt(&v), Err(DAMAGED), "{key}");
        }
        let mut v = encode_receipt(&receipt());
        v.as_object_mut().unwrap().remove("written");
        assert_eq!(decode_receipt(&v), Err(DAMAGED));
    }
}
