// SPDX-License-Identifier: AGPL-3.0-only
//! Input binding for pending public reads. This module never computes answers.
use crate::{
    Result,
    input::{Fixture, LINE, Line, moment, source},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path};

fn number(p: &Value, field: &str) -> Result<u64> {
    p[field]
        .as_u64()
        .ok_or_else(|| format!("missing {field}").into())
}

pub fn prepare(f: &Fixture, data: &Path, output: &Path) -> Result<()> {
    let params: Value = serde_json::from_slice(&fs::read(data.join("params.json"))?)?;
    let mut claims = BTreeMap::new();
    let mut lines = BTreeMap::new();
    for group in &f.groups {
        let person = group.step.owner.person();
        for (n, proposal) in (group.first..).zip(&group.records) {
            // A redraw keeps its fixture ID and appends a new journal record.
            if let Some(&id) = f.ids.get(&n) {
                if let Some((previous, old)) = claims.insert(id, (person, n)) {
                    assert!(previous == person && old < n);
                }
            } else if proposal.kind == LINE {
                let line: Line = serde_json::from_str(&proposal.body.0)?;
                assert!(lines.insert(line.id, person).is_none());
            }
        }
    }
    let now = moment(params["now"].as_i64().ok_or("now")?);
    let owners = f.owners();
    let mut requests = json!({});
    for q in [7, 8, 10, 11, 12, 13, 16, 17, 20, 21] {
        let name = format!("Q{q}");
        let mut inputs = Vec::new();
        for p in params[&name].as_array().ok_or("missing question")? {
            let mut owner = p["owner"].as_str();
            let args = match q {
                7 => json!({"entity":number(p,"e")?, "steps":number(p,"k")?, "at":now}),
                8 => json!({"a":number(p,"a")?, "b":number(p,"b")?, "steps":5, "at":now}),
                10 | 11 => {
                    let id = number(p, "claim")?;
                    let &(person, n) = claims.get(&id).ok_or("unknown claim")?;
                    owner = Some(person);
                    json!({"claim":id,"record":n})
                }
                12 | 13 => {
                    let id = number(p, "source")?;
                    owner = lines.get(&id).copied();
                    json!({"source":source(id)})
                }
                16 => json!({"subject":number(p,"subj")?}),
                17 => json!({"predicates":["works_at","lives_in"]}),
                20 => {
                    let v = usize::try_from(number(p, "v")?)?;
                    let probe = f.probes.get(v).ok_or("unknown probe")?;
                    assert_eq!(probe.len(), 384);
                    json!({"probe":v,"seeds":20,"limit":10})
                }
                21 => {
                    json!({"place":number(p,"place")?, "at":moment(p["at"].as_i64().ok_or("at")?)})
                }
                _ => return Err("unknown operation".into()),
            };
            let person = owner.ok_or("unbound owner")?;
            if !owners.iter().any(|o| o.person() == person) {
                return Err("unknown owner".into());
            }
            inputs.push(json!({"owner":person,"args":args}));
        }
        requests[&name] = Value::Array(inputs);
    }
    fs::write(output, serde_json::to_vec_pretty(&requests)?)?;
    Ok(())
}
