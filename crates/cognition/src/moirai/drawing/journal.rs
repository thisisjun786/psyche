// SPDX-License-Identifier: AGPL-3.0-only
//! Preserve original observations. Only a person or a settled act can support a fact.
use super::super::{FactPlace, Replaced, day, told::replacement_key};
use super::{proposal, rules};
use psys_outlets::{
    At, Json,
    commit::{Proposal, Record, Step, StepKey},
    outlets::SourceRef,
    past::{By, Stretch, What},
    run::{Private, Todo, WorkerError},
};
use serde_json::{Value, json};
use std::collections::HashSet;

fn invalid() -> WorkerError {
    WorkerError("invalid journal evidence".into())
}

pub(super) fn bundle(
    stretch: Stretch,
    memories: &[Record],
    replaced: &[Replaced],
) -> Result<Value, WorkerError> {
    let mut ids = HashSet::new();
    let mut lines = Vec::new();
    let mut kept = Vec::new();
    for line in stretch.lines {
        if !ids.insert(line.source.id.clone()) {
            return Err(invalid());
        }
        let mut item = match line.what {
            What::Said { by, text } => match by {
                By::Person => json!({"by":"person","text":text}),
                By::Agent => json!({"by":"agent","text":text}),
                By::Other(name) => json!({"by":"other","speaker":name,"text":text}),
            },
            What::Did {
                tool,
                args,
                how,
                text,
            } => json!({"by":"act","tool":tool,"args":args.0,"how":format!("{how:?}"),"text":text}),
            What::Noted { plug, text, from } => json!({"by":"note","plug":plug,"text":text,
                "from":from.iter().map(|s|json!({"id":s.id,"revision":s.revision})).collect::<Vec<_>>()}),
        };
        for r in memories
            .iter()
            .filter(|r| r.proposal.kind == "memory" && r.proposal.made_from.contains(&line.source))
        {
            let body: Value = serde_json::from_str(&r.proposal.body.0).map_err(|_| invalid())?;
            for f in body["facts"].as_array().ok_or_else(invalid)? {
                if f["message"] == line.source.id {
                    kept.push(json!({"message":line.source.id,"quote":f["quote"],"start":f["start"],"end":f["end"]}));
                }
            }
        }
        for old in replaced.iter().filter(|old| old.line == line.source.id) {
            kept.push(json!({"message":old.line,"start":old.start,"end":old.end}));
        }
        item["id"] = json!(line.source.id);
        item["revision"] = json!(line.source.revision);
        item["at"] = json!(line.at.0);
        item["date"] = json!(day(line.at, line.utc_offset_min));
        lines.push(item);
    }
    Ok(json!({"session":stretch.session,"lines":lines,"kept":kept}))
}

pub(super) fn configure(run: &mut Private, verify: bool) {
    run.lane.0.push_str("/journal");
    run.instructions.push_str("\nThe original lines are in order. Only by=person can support a personal statement. Agent speech and notes are context only. A settled act can support its recorded result only. Quote its complete result including whitespace and never infer success from speech. Omit any passage overlapping a kept byte range.");
    if !verify {
        run.instructions.push_str(" Use the line id as message. Always include how and replaces. Set how to the recorded status of an act, otherwise null. For an explicit correction of a supplied note, copy its [record, position] pair from ids into replaces, otherwise set replaces to null.");
    }
}

fn cited_note(lines: &[Value], id: &Value) -> Option<FactPlace> {
    let (record, _): (u64, usize) = serde_json::from_value(id.clone()).ok()?;
    lines
        .iter()
        .filter(|l| {
            l["by"] == "note"
                && matches!(l["plug"].as_str(), Some("moirai.heard" | "moirai.opening"))
        })
        .find_map(|l| {
            let note: Value = serde_json::from_str(l["text"].as_str()?).ok()?;
            if note["kind"] != "moirai" {
                return None;
            }
            let pos = note["ids"].as_array()?.iter().position(|i| i == id)?;
            let place = FactPlace::from_fact(record, &note["facts"][pos])?;
            l["from"]
                .as_array()?
                .iter()
                .any(|s| s["id"] == place.line)
                .then_some(place)
        })
}

fn plain(f: &Value) -> Value {
    let mut copy = f.clone();
    if let Some(o) = copy.as_object_mut() {
        o.remove("how");
        o.remove("replaces");
        o.remove("start");
        o.remove("end");
    }
    copy
}

pub(super) fn checked(step: &Step, input: &Value, answer: Value) -> Result<Proposal, WorkerError> {
    let lines = input["lines"].as_array().ok_or_else(invalid)?;
    let verify = input.get("draft").is_some();
    let candidates = if verify {
        let draft = input["draft"]["facts"].as_array().ok_or_else(invalid)?;
        let stripped = draft
            .iter()
            .map(|f| {
                let fields = plain(f);
                if f.get("how").is_some() {
                    rules::act_fields(&fields)
                } else {
                    Ok(fields)
                }
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(WorkerError)?;
        rules::verify(&json!({"facts":stripped}), &answer).map_err(WorkerError)?;
        let indices = answer["keep"].as_array().ok_or_else(invalid)?;
        draft
            .iter()
            .enumerate()
            .filter(|(i, _)| indices.contains(&json!(i)))
            .map(|(_, f)| f.clone())
            .collect()
    } else {
        if answer.as_object().is_none_or(|o| o.len() != 1) {
            return Err(invalid());
        }
        let mut facts = answer["facts"].as_array().ok_or_else(invalid)?.clone();
        for f in facts.iter_mut().filter_map(Value::as_object_mut) {
            f.retain(|k, v| !(matches!(k.as_str(), "how" | "replaces") && v.is_null()));
        }
        facts
    };
    if candidates.len() > 32 {
        return Err(invalid());
    }
    let mut facts = Vec::new();
    let mut refs = Vec::new();
    let mut corrections = Vec::new();
    let mut approved = Vec::new();
    for f in candidates {
        if !verify && (f.get("start").is_some() || f.get("end").is_some()) {
            return Err(invalid());
        }
        let Some(line) = lines.iter().find(|l| l["id"] == f["message"]) else {
            continue;
        };
        let quote = f["quote"].as_str().ok_or_else(invalid)?;
        let text = line["text"].as_str().ok_or_else(invalid)?;
        let mut fact = plain(&f);
        match line["by"].as_str() {
            Some("person") if f.get("how").is_none() => {}
            Some("act")
                if line["how"] == f["how"] && f.get("replaces").is_none() && quote == text =>
            {
                fact["standing"] = json!(false);
                fact["text"] = json!(format!(
                    "{}: {}",
                    line["tool"].as_str().ok_or_else(invalid)?,
                    line["how"].as_str().ok_or_else(invalid)?
                ));
            }
            _ => continue,
        }
        let Some(start) = text.find(quote) else {
            continue;
        };
        let end = start + quote.len();
        if input["kept"]
            .as_array()
            .ok_or_else(invalid)?
            .iter()
            .any(|k| {
                k["message"] == f["message"]
                    && k["start"].as_u64().is_some_and(|s| s < end as u64)
                    && k["end"].as_u64().is_some_and(|e| (start as u64) < e)
            })
        {
            continue;
        }
        let fields = if line["by"] == "act" {
            rules::act_fields(&fact).map_err(WorkerError)?
        } else {
            fact.clone()
        };
        let evidence = if line["by"] == "act" {
            fields["quote"].as_str().ok_or_else(invalid)?
        } else {
            text
        };
        let message = json!({"id":line["id"],"date":line["date"],"text":evidence});
        let checked =
            rules::draw(&json!([message]), &json!({"facts":[fields]})).map_err(WorkerError)?;
        if checked["facts"][0].is_null() {
            continue;
        }
        if let Some(old) = f.get("replaces") {
            let Some(place) = cited_note(lines, old) else {
                continue;
            };
            if verify {
                corrections.push(
                    json!({"old":place.line,"start":place.start,"end":place.end,"line":line["id"]}),
                );
            }
        }
        fact["start"] = json!(start);
        fact["end"] = json!(end);
        let source = SourceRef {
            id: line["id"].as_str().ok_or_else(invalid)?.into(),
            revision: line["revision"].as_u64().ok_or_else(invalid)?,
        };
        if !refs.contains(&source) {
            refs.push(source);
        }
        if !verify {
            for k in ["how", "replaces"] {
                if let Some(v) = f.get(k) {
                    fact[k] = v.clone();
                }
            }
        }
        if !facts.contains(&fact) {
            if verify {
                let index = input["draft"]["facts"]
                    .as_array()
                    .ok_or_else(invalid)?
                    .iter()
                    .position(|candidate| candidate == &f)
                    .ok_or_else(invalid)?;
                approved.push(index);
            }
            facts.push(fact);
        }
    }
    let kind = if verify || facts.is_empty() {
        "memory"
    } else {
        "draft"
    };
    let mut body = json!({"facts":facts});
    if let Some(unread) = input.get("unread") {
        body["unread"] = unread.clone();
    }
    let mut p = proposal(
        step,
        At(input["at"].as_u64().ok_or_else(invalid)?),
        kind,
        body,
    );
    p.made_from = refs;
    validate(&p, lines)?;
    if !corrections.is_empty() {
        // The approved ranges are final at verification. Keep only indices
        // and source IDs here. The draft is the only copy of the words until
        // publication under the original dependencies.
        let draft = step.key.0.replacen("verify", "draw", 1);
        p.kind = "selection".into();
        p.body =
            Json(json!({"draft":draft,"approved":approved,"corrections":corrections}).to_string());
        p.made_from.clear();
    }
    Ok(p)
}

fn validate(p: &Proposal, lines: &[Value]) -> Result<(), WorkerError> {
    let body: Value = serde_json::from_str(&p.body.0).map_err(|_| invalid())?;
    for fact in body["facts"].as_array().ok_or_else(invalid)? {
        if !p.made_from.iter().any(|r| {
            fact["message"] == r.id
                && lines
                    .iter()
                    .any(|l| l["id"] == r.id && l["revision"] == r.revision)
        }) {
            return Err(invalid());
        }
    }
    Ok(())
}

#[test]
fn missing_or_stale_quote_reference_refuses_the_proposal() {
    let lines = [
        json!({"id":"u","revision":3}),
        json!({"id":"v","revision":4}),
    ];
    let mut p = Proposal {
        at: At(0),
        kind: "memory".into(),
        body: Json(
            json!({"facts":[{"message":"u","quote":"first"},{"message":"v","quote":"second"}]})
                .to_string(),
        ),
        made_from: vec![SourceRef {
            id: "u".into(),
            revision: 3,
        }],
    };
    assert!(validate(&p, &lines).is_err());
    p.made_from.push(SourceRef {
        id: "v".into(),
        revision: 3,
    });
    assert!(validate(&p, &lines).is_err());
    p.made_from[1].revision = 4;
    validate(&p, &lines).unwrap();
}

#[test]
fn recorded_act_status_wins_over_any_claim_of_success() {
    let owner = psys_outlets::Owner::new("app", "user", "agent").unwrap();
    let step = Step {
        engine: "moirai".into(),
        owner,
        key: StepKey("draw/1/s/1".into()),
        basis: vec![SourceRef {
            id: "s".into(),
            revision: 1,
        }],
        seen: None,
    };
    for status in ["Done", "Failed", "Blocked", "Unknown", "Cut"] {
        let input = json!({"at":1,"kept":[],"lines":[{"id":"act","revision":2,"by":"act","date":"2026-01-01",
            "text":"Receipt 77.","tool":"send","how":status}]});
        let reply = |how: &str| {
            json!({"facts":[{"message":"act","date":"2026-01-01","text":"It was sent.",
            "quote":"Receipt 77.","standing":true,"how":how}]})
        };
        let p = checked(&step, &input, reply(status)).unwrap();
        assert_eq!(
            p.made_from,
            [SourceRef {
                id: "act".into(),
                revision: 2
            }]
        );
        let body: Value = serde_json::from_str(&p.body.0).unwrap();
        assert_eq!(body["facts"][0]["text"], format!("send: {status}"));
        if status != "Done" {
            let false_claim = checked(&step, &input, reply("Done")).unwrap();
            assert!(false_claim.made_from.is_empty());
            assert_eq!(false_claim.body.0, r#"{"facts":[]}"#);
        }
    }
}

pub(in super::super) fn approved_ranges(records: &[Record]) -> Result<Vec<Replaced>, WorkerError> {
    let mut ranges = Vec::new();
    for row in records.iter().filter(|r| r.proposal.kind == "selection") {
        let body: Value = serde_json::from_str(&row.proposal.body.0).map_err(|_| invalid())?;
        for change in body["corrections"].as_array().ok_or_else(invalid)? {
            ranges.push(Replaced {
                line: change["old"].as_str().ok_or_else(invalid)?.to_owned(),
                start: change["start"].as_u64().ok_or_else(invalid)? as usize,
                end: change["end"].as_u64().ok_or_else(invalid)? as usize,
                by: change["line"].as_str().ok_or_else(invalid)?.to_owned(),
            });
        }
    }
    Ok(ranges)
}

fn publication(
    records: &[Record],
    decision: &Record,
    selection: &Value,
    done: &HashSet<StepKey>,
) -> Result<Option<Todo>, WorkerError> {
    // Preserve the stretch revision and any shortened range. A correction
    // receipt can already exist for a different selection or an immediate tool.
    let suffix = decision.key.0.strip_prefix("verify").ok_or_else(invalid)?;
    let key = StepKey(format!("publish{suffix}"));
    if done.contains(&key) || records.iter().any(|r| r.key == key) {
        return Ok(None);
    }
    let Some(draft) = records
        .iter()
        .find(|r| r.key.0 == selection["draft"] && r.proposal.kind == "draft")
    else {
        // Withdrawal hid the draft. Only the supersession survives.
        return Ok(None);
    };
    let body: Value = serde_json::from_str(&draft.proposal.body.0).map_err(|_| invalid())?;
    let mut facts = Vec::new();
    let mut made_from = Vec::new();
    for index in selection["approved"].as_array().ok_or_else(invalid)? {
        let mut fact = body["facts"][index.as_u64().ok_or_else(invalid)? as usize].clone();
        let fields = fact.as_object_mut().ok_or_else(invalid)?;
        fields.remove("replaces");
        fields.remove("how");
        let source = draft
            .proposal
            .made_from
            .iter()
            .find(|s| s.id == fact["message"])
            .ok_or_else(invalid)?;
        if !made_from.contains(source) {
            made_from.push(source.clone());
        }
        facts.push(fact);
    }
    let step = Step {
        key,
        owner: decision.owner.clone(),
        engine: decision.engine.clone(),
        basis: [decision.seq, draft.seq]
            .map(|seq| SourceRef {
                id: format!("record:{seq}"),
                revision: 1,
            })
            .into(),
        seen: None,
    };
    let memory = Proposal {
        kind: "memory".into(),
        at: decision.proposal.at,
        body: Json(json!({"facts":facts}).to_string()),
        made_from,
    };
    Ok(Some(Todo::Ready(step, vec![memory])))
}

pub(super) fn settle_corrections(
    records: &[Record],
    done: &HashSet<StepKey>,
) -> Result<Option<Todo>, WorkerError> {
    for r in records
        .iter()
        .filter(|r| matches!(r.proposal.kind.as_str(), "selection" | "memory"))
    {
        let body: Value = serde_json::from_str(&r.proposal.body.0).map_err(|_| invalid())?;
        let Some(changes) = body["corrections"].as_array() else {
            continue;
        };
        if r.proposal.kind == "selection"
            && let Some(todo) = publication(records, r, &body, done)?
        {
            return Ok(Some(todo));
        }
        for change in changes {
            let old = change["old"].as_str().ok_or_else(invalid)?;
            let start = change["start"].as_u64().ok_or_else(invalid)? as usize;
            let end = change["end"].as_u64().ok_or_else(invalid)? as usize;
            let line = change["line"].as_str().ok_or_else(invalid)?;
            let key = replacement_key(old, start, end, line);
            if done.contains(&key) || records.iter().any(|r| r.key == key) {
                continue;
            }
            let step = Step {
                key,
                owner: r.owner.clone(),
                engine: r.engine.clone(),
                basis: Vec::new(),
                seen: None,
            };
            let p = proposal(&step, r.proposal.at, "replace", json!({"old":old}));
            return Ok(Some(Todo::Ready(step, vec![p])));
        }
    }
    Ok(None)
}
