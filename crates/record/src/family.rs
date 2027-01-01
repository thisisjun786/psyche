// SPDX-License-Identifier: AGPL-3.0-only
//! Journal payloads for shortening and child sessions. The enclosing record
//! supplies the sequence number when reporting damage.

use psys_outlets::store::StoreError;
use psys_types::{
    Anchors, ChildFirst, ChildGrant, ChildHow, ChildRoute, ChildSettled, ChildStarted, Format,
    Json, Limits, Note, Owner, Seen, SessionKey, Shortened, SourceRef,
};
use serde_json::{Value, json};

const DAMAGED: StoreError = StoreError::Damaged { seq: 0 };

fn text(v: &Value) -> Result<&str, StoreError> {
    v.as_str().ok_or(DAMAGED)
}

fn string(v: &Value) -> Result<String, StoreError> {
    text(v).map(String::from)
}

fn number(v: &Value) -> Result<u64, StoreError> {
    v.as_u64().ok_or(DAMAGED)
}

fn list<T>(v: &Value, decode: fn(&Value) -> Result<T, StoreError>) -> Result<Vec<T>, StoreError> {
    v.as_array().ok_or(DAMAGED)?.iter().map(decode).collect()
}

pub(super) fn encode_key(x: &SessionKey) -> Value {
    json!({
        "product": x.owner.product(),
        "person": x.owner.person(),
        "agent": x.owner.agent(),
        "name": x.name,
    })
}

pub(super) fn decode_key(v: &Value) -> Result<SessionKey, StoreError> {
    Ok(SessionKey {
        owner: Owner::new(
            text(&v["product"])?,
            text(&v["person"])?,
            text(&v["agent"])?,
        )
        .ok_or(DAMAGED)?,
        name: string(&v["name"])?,
    })
}

pub(super) fn encode_limits(x: &Limits) -> Value {
    json!({
        "turns": x.turns,
        "retries": x.retries,
        "deaths": x.deaths,
        "all_deaths": x.all_deaths,
        "ms": x.ms,
    })
}

pub(super) fn decode_limits(v: &Value) -> Result<Limits, StoreError> {
    Ok(Limits {
        turns: number(&v["turns"])?,
        retries: number(&v["retries"])?,
        deaths: number(&v["deaths"])?,
        all_deaths: number(&v["all_deaths"])?,
        ms: number(&v["ms"])?,
    })
}

pub(super) fn encode_sources(sources: &[SourceRef]) -> Vec<Value> {
    sources
        .iter()
        .map(|source| json!({"id": source.id, "revision": source.revision}))
        .collect()
}

pub(super) fn decode_sources(sources: &Value) -> Result<Vec<SourceRef>, StoreError> {
    list(sources, decode_source)
}

pub(super) fn decode_source(source: &Value) -> Result<SourceRef, StoreError> {
    Ok(SourceRef {
        id: string(&source["id"])?,
        revision: number(&source["revision"])?,
    })
}

pub(super) fn encode_note(x: &Note) -> Value {
    let seen = match x.seen {
        Seen::Everyone => "everyone",
        Seen::ModelOnly => "model_only",
    };
    json!({"text": x.text, "from": encode_sources(&x.from), "seen": seen})
}

pub(super) fn decode_note(v: &Value) -> Result<Note, StoreError> {
    Ok(Note {
        text: string(&v["text"])?,
        from: list(&v["from"], decode_source)?,
        seen: match text(&v["seen"])? {
            "everyone" => Seen::Everyone,
            "model_only" => Seen::ModelOnly,
            _ => return Err(DAMAGED),
        },
    })
}

pub(super) fn encode_shortened(x: &Shortened) -> Value {
    let mut data = json!({
        "cut": x.cut,
        "views":x.views.iter().map(|(seq,r)|json!({"seq":seq,"start":r.start,"end":r.end})).collect::<Vec<_>>(),
        "summary": x.summary,
        "from": encode_sources(&x.from),
        "notes": x.notes.iter().map(encode_note).collect::<Vec<_>>(),
        "anchors": {
            "open_calls": x.anchors.open_calls,
            "unanswered_questions": x.anchors.unanswered_questions,
            "unknown_outcomes": x.anchors.unknown_outcomes,
        },
        "reason": x.reason,
    });
    if x.marked {
        data["marked"] = json!(true);
    }
    data
}

pub(super) fn decode_shortened(v: &Value) -> Result<Shortened, StoreError> {
    let anchors = &v["anchors"];
    Ok(Shortened {
        views: list(&v["views"], |v| {
            Ok((
                number(&v["seq"])?,
                crate::codec::get(v, "start")?..crate::codec::get(v, "end")?,
            ))
        })?,
        cut: number(&v["cut"])?,
        summary: string(&v["summary"])?,
        from: list(&v["from"], decode_source)?,
        notes: list(&v["notes"], decode_note)?,
        anchors: Anchors {
            open_calls: list(&anchors["open_calls"], string)?,
            unanswered_questions: list(&anchors["unanswered_questions"], number)?,
            unknown_outcomes: list(&anchors["unknown_outcomes"], string)?,
        },
        reason: string(&v["reason"])?,
        marked: match v.get("marked") {
            Some(marked) => marked.as_bool().ok_or(DAMAGED)?,
            None => false,
        },
    })
}

pub(super) fn encode_grant(x: &ChildGrant) -> Value {
    json!({"tools": x.tools, "folder": x.folder, "limits": encode_limits(&x.limits)})
}

pub(super) fn decode_grant(v: &Value) -> Result<ChildGrant, StoreError> {
    Ok(ChildGrant {
        tools: list(&v["tools"], string)?,
        folder: string(&v["folder"])?,
        limits: decode_limits(&v["limits"])?,
    })
}

pub(super) fn encode_child_started(x: &ChildStarted) -> Value {
    let mut v = json!({"call_id": x.call_id, "child": encode_key(&x.child), "grant": encode_grant(&x.grant)});
    // Kept as text, so that the product gets back the bytes it gave.
    if let Some(carry) = &x.carry {
        v["carry"] = json!(carry.0);
    }
    if let Some(route) = &x.route {
        v["route"] = encode_route(route);
    }
    if let Some(brief) = &x.brief {
        v["brief"] = json!(brief);
    }
    v
}

fn encode_route(x: &ChildRoute) -> Value {
    let mut v = json!({"format": x.format.name(), "model": x.model, "effort": x.effort});
    for (name, value) in [
        ("thinking", x.thinking.as_ref().map(|thinking| &thinking.0)),
        ("connection", x.connection.as_ref()),
        ("fallback", x.fallback.as_ref()),
    ] {
        if let Some(value) = value {
            v[name] = json!(value);
        }
    }
    v
}

fn decode_route(v: &Value) -> Result<ChildRoute, StoreError> {
    let optional = |name: &str| v.get(name).map(string).transpose();
    let format = text(&v["format"])?;
    Ok(ChildRoute {
        format: [Format::Messages, Format::Responses]
            .into_iter()
            .find(|known| known.name() == format)
            .ok_or(DAMAGED)?,
        model: string(&v["model"])?,
        effort: string(&v["effort"])?,
        thinking: optional("thinking")?.map(Json),
        connection: optional("connection")?,
        fallback: optional("fallback")?,
    })
}

pub(super) fn decode_child_started(v: &Value) -> Result<ChildStarted, StoreError> {
    Ok(ChildStarted {
        call_id: string(&v["call_id"])?,
        child: decode_key(&v["child"])?,
        grant: decode_grant(&v["grant"])?,
        carry: v
            .get("carry")
            .map(|carry| string(carry).map(Json))
            .transpose()?,
        route: v.get("route").map(decode_route).transpose()?,
        brief: v.get("brief").map(string).transpose()?,
    })
}

pub(super) fn encode_child_first(x: &ChildFirst) -> Value {
    json!({"call_id": x.call_id, "parent": encode_key(&x.parent), "grant": encode_grant(&x.grant)})
}

pub(super) fn decode_child_first(v: &Value) -> Result<ChildFirst, StoreError> {
    Ok(ChildFirst {
        call_id: string(&v["call_id"])?,
        parent: decode_key(&v["parent"])?,
        grant: decode_grant(&v["grant"])?,
    })
}

pub(super) fn encode_child_settled(x: &ChildSettled) -> Value {
    let how = match x.how {
        ChildHow::Done => "done",
        ChildHow::Failed => "failed",
        ChildHow::Blocked => "blocked",
        ChildHow::Cut => "cut",
        ChildHow::Unknown => "unknown",
    };
    json!({"call_id": x.call_id, "how": how, "result": x.result})
}

pub(super) fn decode_child_settled(v: &Value) -> Result<ChildSettled, StoreError> {
    Ok(ChildSettled {
        call_id: string(&v["call_id"])?,
        how: match text(&v["how"])? {
            "done" => ChildHow::Done,
            "failed" => ChildHow::Failed,
            "blocked" => ChildHow::Blocked,
            "cut" => ChildHow::Cut,
            "unknown" => ChildHow::Unknown,
            _ => return Err(DAMAGED),
        },
        result: string(&v["result"])?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip<T: PartialEq + std::fmt::Debug>(
        original: &T,
        encode: fn(&T) -> Value,
        decode: fn(&Value) -> Result<T, StoreError>,
    ) {
        let line = encode(original).to_string();
        assert!(!line.contains('\n'));
        let value = serde_json::from_str(&line).unwrap();
        assert_eq!(&decode(&value).unwrap(), original);
        assert_eq!(decode(&Value::Null), Err(DAMAGED));
    }

    fn started() -> ChildStarted {
        ChildStarted {
            call_id: "call\n1".into(),
            child: SessionKey {
                owner: Owner::new("desk", "reader", "writer").unwrap(),
                name: "child \"one\"".into(),
            },
            grant: ChildGrant {
                tools: vec!["read".into(), "search".into()],
                folder: "/work/notes".into(),
                limits: Limits {
                    turns: 0,
                    retries: 2,
                    deaths: 3,
                    all_deaths: 4,
                    ms: u64::MAX,
                },
            },
            carry: None,
            route: None,
            brief: None,
        }
    }

    #[test]
    fn both_journals_preserve_the_same_grant_and_call() {
        let start = started();
        let parent = SessionKey {
            owner: start.child.owner.clone(),
            name: "parent".into(),
        };
        let first = start.first(&parent);
        round_trip(&parent, encode_key, decode_key);
        round_trip(&start.grant.limits, encode_limits, decode_limits);
        round_trip(&start.grant, encode_grant, decode_grant);
        round_trip(&start, encode_child_started, decode_child_started);
        round_trip(&first, encode_child_first, decode_child_first);
        assert_eq!(
            encode_child_started(&start)["grant"],
            encode_child_first(&first)["grant"]
        );
    }

    #[test]
    fn a_child_start_carries_what_the_product_gave() {
        let mut start = started();
        // A line without the field is the line that earlier releases wrote.
        let old = json!({
            "call_id": start.call_id,
            "child": encode_key(&start.child),
            "grant": encode_grant(&start.grant),
        });
        assert_eq!(encode_child_started(&start).to_string(), old.to_string());
        for text in ["", "null", " {\"b\": 1, \"a\": 1.0}\n", "not JSON"] {
            start.carry = Some(Json(text.into()));
            round_trip(&start, encode_child_started, decode_child_started);
        }
        let mut damaged = old;
        damaged["carry"] = json!({"b": 1});
        assert_eq!(decode_child_started(&damaged), Err(DAMAGED));
    }

    #[test]
    fn a_child_start_keeps_the_brief_word_for_word() {
        let mut start = started();
        start.brief = Some("Check the \"rope\"\nStop when it breaks".into());
        round_trip(&start, encode_child_started, decode_child_started);
        let mut damaged = encode_child_started(&start);
        damaged["brief"] = json!(["a"]);
        assert_eq!(decode_child_started(&damaged), Err(DAMAGED));
    }

    #[test]
    fn a_child_start_keeps_its_model_and_connection() {
        let mut start = started();
        let mut route = ChildRoute {
            format: Format::Responses,
            model: "small".into(),
            effort: String::new(),
            thinking: None,
            connection: None,
            fallback: None,
        };
        start.route = Some(route.clone());
        round_trip(&start, encode_child_started, decode_child_started);
        route.format = Format::Messages;
        route.thinking = Some(Json("{\"b\": 1}".into()));
        route.connection = Some("other".into());
        route.fallback = Some("why".into());
        start.route = Some(route);
        round_trip(&start, encode_child_started, decode_child_started);
        let mut damaged = encode_child_started(&start);
        damaged["route"]["format"] = json!("unknown");
        assert_eq!(decode_child_started(&damaged), Err(DAMAGED));
    }

    #[test]
    fn every_outcome_keeps_its_result() {
        for how in [
            ChildHow::Done,
            ChildHow::Failed,
            ChildHow::Blocked,
            ChildHow::Cut,
            ChildHow::Unknown,
        ] {
            let settled = ChildSettled {
                call_id: "call".into(),
                how,
                result: " line 1\r\nline 2\t".into(),
            };
            round_trip(&settled, encode_child_settled, decode_child_settled);
        }
    }

    #[test]
    fn shortening_keeps_order_visibility_and_exact_text() {
        let item = Shortened {
            views: vec![(7, 1..4)],
            cut: u64::MAX,
            summary: " résumé\n\"quoted\" ".into(),
            from: vec![
                SourceRef {
                    id: "summary-b".into(),
                    revision: u64::MAX,
                },
                SourceRef {
                    id: "summary-a".into(),
                    revision: 3,
                },
            ],
            notes: vec![
                Note {
                    text: "first".into(),
                    from: vec![],
                    seen: Seen::Everyone,
                },
                Note {
                    text: "\tprivate\r\n".into(),
                    from: vec![SourceRef {
                        id: "note".into(),
                        revision: u64::MAX,
                    }],
                    seen: Seen::ModelOnly,
                },
            ],
            anchors: Anchors {
                open_calls: vec!["b".into(), "a".into()],
                unanswered_questions: vec![u64::MAX, 1],
                unknown_outcomes: vec!["outward".into()],
            },
            reason: "context full".into(),
            marked: false,
        };
        for note in &item.notes {
            round_trip(note, encode_note, decode_note);
        }
        round_trip(&item, encode_shortened, decode_shortened);
        let mut invalid_source = encode_shortened(&item);
        invalid_source["from"][1]["revision"] = json!(-1);
        assert_eq!(decode_shortened(&invalid_source), Err(DAMAGED));
        let mut damaged = encode_shortened(&item);
        damaged["notes"][1]["from"][0]["revision"] = json!(-1);
        assert_eq!(decode_shortened(&damaged), Err(DAMAGED));
    }

    #[test]
    fn malformed_fields_never_default_to_a_valid_record() {
        let mut entry = encode_child_started(&started());
        entry["grant"]["limits"]["all_deaths"] = Value::Null;
        assert_eq!(decode_child_started(&entry), Err(DAMAGED));
        let mut key = encode_key(&started().child);
        key["person"] = json!(" ");
        assert_eq!(decode_key(&key), Err(DAMAGED));
        let note = json!({"text": "hidden", "from": [], "seen": "other"});
        assert_eq!(decode_note(&note), Err(DAMAGED));
        let result = json!({"call_id": "call", "how": "other", "result": ""});
        assert_eq!(decode_child_settled(&result), Err(DAMAGED));
    }
}
