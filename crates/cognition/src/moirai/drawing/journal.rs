// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
//! Preserve original observations. Only a person or a settled act can support a fact.
use super::super::day;
use super::{proposal, rules};
use psyche_outlets::{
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

pub(super) fn bundle(stretch: Stretch, memories: &[Record]) -> Result<Value, WorkerError> {
    let mut ids = HashSet::new();
    let mut lines = Vec::new();
    let mut kept = Vec::new();
    for line in stretch.lines {
        if !ids.insert(line.source.id.clone()) {
            return Err(invalid());
        }
        let mut item = match line.what {
            What::Said { by, text } => {
                json!({"by":if by==By::Person {"person"} else {"agent"},"text":text})
            }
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
                    kept.push(json!({"message":line.source.id,"quote":f["quote"]}));
                }
            }
        }
        item["id"] = json!(line.source.id);
        item["revision"] = json!(line.source.revision);
        item["at"] = json!(line.at.0);
        item["date"] = json!(day(line.at));
        lines.push(item);
    }
    Ok(json!({"session":stretch.session,"lines":lines,"kept":kept}))
}

pub(super) fn configure(run: &mut Private, verify: bool) {
    run.lane.0.push_str("/journal");
    run.instructions.push_str("\nThe original lines are in order. Only by=person can support a personal statement. Agent speech and notes are context only. A settled act can support its recorded result only. Quote the exact result, set how to its recorded status, and never infer success from speech. Omit any passage overlapping a kept quote. For an explicit correction of a supplied note, put its old record number in replaces. Otherwise omit replaces and how. Use line id as message.");
    if !verify {
        let mut schema = rules::schema(false);
        let props = &mut schema["properties"]["facts"]["items"]["properties"];
        props["how"] = json!({"enum":["Done","Failed","Blocked","Cut","Unknown"]});
        props["replaces"] = json!({"type":"integer","minimum":1});
        run.shape.schema = Json(schema.to_string());
    }
}

fn overlaps(text: &str, quote: &str, kept: &str) -> bool {
    let Some(start) = text.find(quote) else {
        return false;
    };
    !kept.is_empty()
        && text
            .match_indices(kept)
            .any(|(other, _)| other < start + quote.len() && start < other + kept.len())
}

fn cited_note(lines: &[Value], seq: u64) -> bool {
    lines.iter().any(|l| {
        if l["by"] != "note" {
            return false;
        }
        let Some(text) = l["text"].as_str() else {
            return false;
        };
        let Ok(note) = serde_json::from_str::<Value>(text) else {
            return false;
        };
        note["kind"] == "moirai"
            && note["ids"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|i| i[0] == seq))
    })
}

fn plain(f: &Value) -> Value {
    let mut copy = f.clone();
    if let Some(o) = copy.as_object_mut() {
        o.remove("how");
        o.remove("replaces");
    }
    copy
}

pub(super) fn checked(step: &Step, input: &Value, answer: Value) -> Result<Proposal, WorkerError> {
    let lines = input["lines"].as_array().ok_or_else(invalid)?;
    let verify = input.get("draft").is_some();
    let candidates = if verify {
        let draft = input["draft"]["facts"].as_array().ok_or_else(invalid)?;
        let stripped: Vec<_> = draft.iter().map(plain).collect();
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
        answer["facts"].as_array().ok_or_else(invalid)?.clone()
    };
    if candidates.len() > 32 {
        return Err(invalid());
    }
    let mut facts = Vec::new();
    let mut refs = Vec::new();
    let mut corrections = Vec::new();
    for f in candidates {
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
        if input["kept"]
            .as_array()
            .ok_or_else(invalid)?
            .iter()
            .any(|k| {
                k["message"] == f["message"]
                    && k["quote"]
                        .as_str()
                        .is_some_and(|q| overlaps(text, quote, q))
            })
        {
            continue;
        }
        let message = json!({"id":line["id"],"date":line["date"],"text":text});
        let checked =
            rules::draw(&json!([message]), &json!({"facts":[fact]})).map_err(WorkerError)?;
        if checked["facts"][0].is_null() {
            continue;
        }
        if let Some(old) = f.get("replaces") {
            let seq = old.as_u64().ok_or_else(invalid)?;
            if !cited_note(lines, seq) {
                continue;
            }
            if verify {
                corrections.push(json!({"old":seq,"line":line["id"]}));
            }
        }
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
            facts.push(fact);
        }
    }
    // Reissue only verbatim personal statements on recovery. An inferred
    // paraphrase, act interpretation or correction still needs verification.
    let verbatim = input["recovering"] == true
        && facts.iter().all(|fact| {
            fact["text"] == fact["quote"]
                && fact.get("how").is_none()
                && fact.get("replaces").is_none()
                && lines.iter().any(|line| {
                    line["by"] == "person"
                        && line["id"] == fact["message"]
                        && line["text"] == fact["quote"]
                })
        });
    let kind = if verify || facts.is_empty() || verbatim {
        "memory"
    } else {
        "draft"
    };
    let mut body = json!({"facts":facts});
    if !corrections.is_empty() {
        body["corrections"] = json!(corrections);
    }
    let mut p = proposal(
        step,
        At(input["at"].as_u64().ok_or_else(invalid)?),
        kind,
        body,
    );
    p.made_from = refs;
    validate(&p, lines)?;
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
    let owner = psyche_outlets::Owner::new("app", "user", "agent").unwrap();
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

pub(super) fn replacement(
    records: &[Record],
    done: &HashSet<StepKey>,
) -> Result<Option<Todo>, WorkerError> {
    for r in records.iter().filter(|r| r.proposal.kind == "memory") {
        let body: Value = serde_json::from_str(&r.proposal.body.0).map_err(|_| invalid())?;
        let Some(changes) = body["corrections"].as_array() else {
            continue;
        };
        for change in changes {
            let old = change["old"].as_u64().ok_or_else(invalid)?;
            let line = r
                .proposal
                .made_from
                .iter()
                .find(|s| s.id == change["line"])
                .ok_or_else(invalid)?;
            let key = StepKey(format!("replace/{old}/{}", line.id));
            if done.contains(&key) {
                continue;
            }
            let step = Step {
                key,
                owner: r.owner.clone(),
                engine: r.engine.clone(),
                basis: vec![line.clone()],
                seen: None,
            };
            let p = proposal(&step, r.proposal.at, "replace", json!({"old":old}));
            return Ok(Some(Todo::Ready(step, p)));
        }
    }
    Ok(None)
}
