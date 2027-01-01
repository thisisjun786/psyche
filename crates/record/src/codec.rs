// SPDX-License-Identifier: AGPL-3.0-only
//! Preserve raw provider fragments as strings inside the versioned envelope.
use super::{family::*, pieces::*};
use psys_outlets::store::StoreError;
use psys_types::*;
use serde::Deserialize;
use serde_json::{Value, json};
pub(super) const BAD: StoreError = StoreError::Damaged { seq: 0 };
pub(super) fn get<'a, T: Deserialize<'a>>(v: &'a Value, k: &str) -> Result<T, StoreError> {
    T::deserialize(v.get(k).ok_or(BAD)?).map_err(|_| BAD)
}
fn format(v: &Value) -> Result<Format, StoreError> {
    match get(v, "format")? {
        "anthropic-messages" => Ok(Format::Messages),
        "openai-responses" => Ok(Format::Responses),
        _ => Err(BAD),
    }
}
fn opening(o: &Opening) -> Value {
    json!({"format":o.format.name(),"model":o.model,"effort":o.effort,"thinking":o.thinking.as_ref().map(|v|&v.0),"max_output":o.max_output,"lane":o.lane.0,"affinity":encode_key(&o.affinity),"fixed":o.fixed,"tail":o.tail,"tools":o.tools.iter().map(encode_tool).collect::<Vec<_>>(),"shape":o.shape.as_ref().map(|s|json!({"name":s.name,"schema":s.schema.0,"tries":s.tries})),"grant":encode_grant(&o.grant),"parent":o.parent.as_ref().map(encode_child_first)})
}
fn parse_opening(v: &Value) -> Result<Opening, StoreError> {
    let shape = match v.get("shape").ok_or(BAD)? {
        Value::Null => None,
        s => Some(Shape {
            name: get(s, "name")?,
            schema: Json(get(s, "schema")?),
            tries: get(s, "tries")?,
        }),
    };
    let parent = match v.get("parent").ok_or(BAD)? {
        Value::Null => None,
        x => Some(decode_child_first(x)?),
    };
    Ok(Opening {
        format: format(v)?,
        model: get(v, "model")?,
        effort: get(v, "effort")?,
        thinking: get::<Option<String>>(v, "thinking")?.map(Json),
        max_output: get(v, "max_output")?,
        lane: Lane(get(v, "lane")?),
        affinity: decode_key(&v["affinity"])?,
        fixed: get(v, "fixed")?,
        tail: get(v, "tail")?,
        tools: v["tools"]
            .as_array()
            .ok_or(BAD)?
            .iter()
            .map(decode_tool)
            .collect::<Result<_, _>>()?,
        shape,
        grant: decode_grant(&v["grant"])?,
        parent,
    })
}
pub(super) fn encode(item: &Item) -> Result<Value, StoreError> {
    let (kind, data) = match &item.event {
        Entry::Opened(o) => ("opened", opening(o)),
        Entry::Loop(event) => ("loop", crate::events::encode(event)),
        Entry::Words(m) => {
            let mut data = json!({"id":m.id.0,"text":m.text,"delivery":match m.delivery {Delivery::Immediate=>"immediate",Delivery::Boundary=>"boundary",Delivery::FollowUp=>"follow_up"}});
            // Words alone keep the form they had before files.
            if !m.files.is_empty() {
                data["files"] = m.files.iter().map(encode_file).collect();
            }
            // Earlier versions ignore it and read the words alone.
            if let Some(Speaker { name, id, owner }) = &m.speaker {
                data["speaker"] = json!({"name":name,"id":id,"owner":owner});
            }
            ("words", data)
        }
        Entry::Placed(id) => ("placed", json!({"id":id.0})),
        Entry::Pending { id } => ("pending", json!({"id":id})),
        Entry::Note(plug, n) => ("note", json!({"plug":plug,"note":encode_note(n)})),
        Entry::Answer {
            request,
            attempt,
            answer,
        } => (
            "answer",
            json!({"request":request,"attempt":attempt,"answer":encode_answer(answer)}),
        ),
        Entry::Used(r) => ("used", encode_receipt(r)),
        Entry::ToolResult {
            id,
            text,
            how,
            view,
            from,
            gaps,
            repeats,
            files,
        }
        | Entry::LateTool {
            id,
            text,
            how,
            view,
            from,
            gaps,
            repeats,
            files,
        } => {
            let mut data = json!({"id":id,"text":text,"how":match how { How::Done=>"done",How::Failed=>"failed",How::Blocked=>"blocked",How::Cut=>"cut",How::Unknown=>"unknown" },"start":view.start,"end":view.end});
            if !from.is_empty() {
                data["from"] = json!(encode_sources(from));
            }
            // Earlier versions never wrote this field and ignore it.
            if !gaps.is_empty() {
                let pairs: Vec<_> = gaps.iter().map(|gap| [gap.start, gap.end]).collect();
                data["gaps"] = json!(pairs);
            }
            if !repeats.is_empty() {
                let parts = repeats.iter().map(|repeat| {
                    let range = &repeat.range;
                    json!([range.start, range.end, repeat.of, repeat.at])
                });
                data["repeats"] = parts.collect();
            }
            if !files.is_empty() {
                data["files"] = files.iter().map(encode_file).collect();
            }
            let late = matches!(item.event, Entry::LateTool { .. });
            (if late { "late_tool" } else { "tool_result" }, data)
        }
        Entry::Question {
            id,
            call_id,
            call,
            why,
        } => (
            "question",
            json!({"why":match why{QuestionWhy::Permission=>"permission",QuestionWhy::Unknown=>"unknown"},"id":id.0,"call_id":call_id,"act":call.act.id,"rev":call.act.rev,"kind":match call.act.kind{Kind::Read=>"read",Kind::Outward=>"outward",Kind::Child=>"child"},"tool":call.tool,"args":call.args}),
        ),
        Entry::QuestionClosed { id, yes } => ("question_closed", json!({"id":id.0,"yes":yes})),
        Entry::Shortened(s) => ("shortened", encode_shortened(s)),
        Entry::Withdrawn { source } => (
            "withdrawn",
            json!({"source":{"id":source.id,"revision":source.revision}}),
        ),
        Entry::RebuildProgress {
            target,
            upto,
            summary,
            from,
        } => (
            "rebuild_progress",
            json!({"target":target,"upto":upto,"summary":summary,"from":encode_sources(from)}),
        ),
        Entry::PlugFailed { plug, outlet, why } => (
            "plug_failed",
            json!({"plug":plug,"outlet":outlet,"why":why}),
        ),
        Entry::ModelChanged {
            model,
            format,
            effort,
            thinking,
            reason,
        } => (
            "model_changed",
            json!({"model":model,"format":format.name(),"effort":effort,"thinking":thinking.as_ref().map(|t|&t.0),"reason":reason}),
        ),
        Entry::ChildStarted(x) => ("child_started", encode_child_started(x)),
        Entry::ChildSettled(x) => ("child_settled", encode_child_settled(x)),
        Entry::Retrying { after_ms, reason } => {
            ("retrying", json!({"after_ms":after_ms,"reason":reason}))
        }
        Entry::Ended { why, answer } => ("ended", json!({"why":why,"answer":answer})),
    };
    Ok(
        json!({"v":1,"seq":item.seq,"revision":item.revision,"at":item.at.0,"run":item.run.0,"kind":kind,"data":data}),
    )
}
fn files(data: &Value) -> Result<Vec<FileRef>, StoreError> {
    let Some(files) = data.get("files") else {
        return Ok(vec![]);
    };
    let files = files.as_array().ok_or(BAD)?;
    files.iter().map(decode_file).collect()
}
pub(super) fn decode(v: &Value) -> Result<Item, StoreError> {
    match get::<u32>(v, "v")? {
        1 => (),
        0 => return Err(BAD),
        version => return Err(StoreError::Newer { version }),
    }
    let seq = get(v, "seq")?;
    let run = RunId(get(v, "run")?);
    let d = &v["data"];
    let event = match get(v, "kind")? {
        "opened" => Entry::Opened(Box::new(parse_opening(d)?)),
        "loop" => Entry::Loop(crate::events::decode(d)?),
        "words" => Entry::Words(Message {
            id: MessageId(get(d, "id")?),
            text: get(d, "text")?,
            delivery: match get(d, "delivery")? {
                "immediate" => Delivery::Immediate,
                "boundary" => Delivery::Boundary,
                "follow_up" => Delivery::FollowUp,
                _ => return Err(BAD),
            },
            files: files(d)?,
            speaker: match d.get("speaker") {
                Some(speaker) => Some(Speaker {
                    name: get(speaker, "name")?,
                    id: get(speaker, "id")?,
                    owner: get(speaker, "owner")?,
                }),
                None => None,
            },
        }),
        "placed" => Entry::Placed(MessageId(get(d, "id")?)),
        "pending" => Entry::Pending { id: get(d, "id")? },
        "note" => Entry::Note(get(d, "plug")?, decode_note(&d["note"])?),
        "answer" => Entry::Answer {
            request: get(d, "request")?,
            attempt: get(d, "attempt")?,
            answer: decode_answer(&d["answer"])?,
        },
        "used" => Entry::Used(Box::new(decode_receipt(d)?)),
        kind @ ("tool_result" | "late_tool") => {
            let id = get(d, "id")?;
            let text = get(d, "text")?;
            let how = match get(d, "how")? {
                "done" => How::Done,
                "failed" => How::Failed,
                "blocked" => How::Blocked,
                "cut" => How::Cut,
                "unknown" => How::Unknown,
                _ => return Err(BAD),
            };
            let view = get(d, "start")?..get(d, "end")?;
            let from = match d.get("from") {
                Some(from) => decode_sources(from)?,
                None => Vec::new(),
            };
            let gaps = match d.get("gaps") {
                Some(_) => get::<Vec<[usize; 2]>>(d, "gaps")?
                    .into_iter()
                    .map(|[start, end]| start..end)
                    .collect(),
                None => Vec::new(),
            };
            let repeats = match d.get("repeats") {
                Some(_) => get::<Vec<(usize, usize, u64, usize)>>(d, "repeats")?
                    .into_iter()
                    .map(|(start, end, of, at)| Repeat {
                        range: start..end,
                        of,
                        at,
                    })
                    .collect(),
                None => Vec::new(),
            };
            let files = files(d)?;
            if kind == "late_tool" {
                Entry::LateTool {
                    id,
                    text,
                    how,
                    view,
                    from,
                    gaps,
                    repeats,
                    files,
                }
            } else {
                Entry::ToolResult {
                    id,
                    text,
                    how,
                    view,
                    from,
                    gaps,
                    repeats,
                    files,
                }
            }
        }
        "question" => Entry::Question {
            why: match get(d, "why")? {
                "permission" => QuestionWhy::Permission,
                "unknown" => QuestionWhy::Unknown,
                _ => return Err(BAD),
            },
            id: QuestionId(get(d, "id")?),
            call_id: get(d, "call_id")?,
            call: Call {
                act: Act {
                    id: get(d, "act")?,
                    rev: get(d, "rev")?,
                    kind: match get(d, "kind")? {
                        "read" => Kind::Read,
                        "outward" => Kind::Outward,
                        "child" => Kind::Child,
                        _ => return Err(BAD),
                    },
                },
                tool: get(d, "tool")?,
                args: get(d, "args")?,
            },
        },
        "question_closed" => Entry::QuestionClosed {
            id: QuestionId(get(d, "id")?),
            yes: get(d, "yes")?,
        },
        "shortened" => Entry::Shortened(decode_shortened(d)?),
        "withdrawn" => Entry::Withdrawn {
            source: decode_source(&d["source"])?,
        },
        "rebuild_progress" => Entry::RebuildProgress {
            target: get(d, "target")?,
            upto: get(d, "upto")?,
            summary: get(d, "summary")?,
            from: decode_sources(&d["from"])?,
        },
        "plug_failed" => Entry::PlugFailed {
            plug: get(d, "plug")?,
            outlet: get(d, "outlet")?,
            why: get(d, "why")?,
        },
        "model_changed" => Entry::ModelChanged {
            model: get(d, "model")?,
            format: format(d)?,
            effort: get(d, "effort")?,
            thinking: get::<Option<String>>(d, "thinking")?.map(Json),
            reason: get(d, "reason")?,
        },
        "child_started" => Entry::ChildStarted(decode_child_started(d)?),
        "child_settled" => Entry::ChildSettled(decode_child_settled(d)?),
        "retrying" => Entry::Retrying {
            after_ms: get(d, "after_ms")?,
            reason: get(d, "reason")?,
        },
        "ended" => Entry::Ended {
            why: get(d, "why")?,
            answer: get(d, "answer")?,
        },
        _ => return Err(BAD),
    };
    Ok(Item {
        seq,
        revision: get(v, "revision")?,
        at: At(get(v, "at")?),
        run,
        event,
    })
}
