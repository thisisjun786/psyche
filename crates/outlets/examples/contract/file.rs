// SPDX-License-Identifier: AGPL-3.0-only
//! The text of the contract file. It lives outside the library, which needs no JSON.
use psyche_outlets::contract::{Contract, OutletShape, Shape};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// Every name stands in alphabetical order, whatever features `serde_json` is built with.
pub fn write(contract: &Contract) -> String {
    let outlets = contract.outlets.iter().map(|(name, o)| {
        let shape = BTreeMap::from([
            ("trial", json!(o.trial)),
            ("input", json!(o.input)),
            ("output", json!(o.output)),
            ("without", json!(o.without)),
            ("limit_ms", json!(o.limit_ms)),
            ("max_chars", json!(o.max_chars)),
        ]);
        (name, shape)
    });
    let types = contract.types.iter().map(|(name, shape)| {
        let shape = match shape {
            Shape::Fields(f) => ("fields", f.iter().map(|(f, t)| (f, json!(t))).collect()),
            Shape::Variants(v) => ("variants", v.iter().map(|(v, t)| (v, json!(t))).collect()),
        };
        (name, BTreeMap::<_, BTreeMap<_, _>>::from([shape]))
    });
    let outlets = json_text(outlets.collect::<BTreeMap<_, _>>());
    let types = json_text(types.collect::<BTreeMap<_, _>>());
    format!("{{\n  \"outlets\": {outlets},\n  \"types\": {types}\n}}\n")
}
fn json_text(part: impl serde::Serialize) -> String {
    let text = serde_json::to_string_pretty(&part).expect("names and numbers");
    text.replace('\n', "\n  ")
}

/// Refuses whatever it does not know. A part that is skipped would look like one that did not change.
pub fn read(text: &str) -> Result<Contract, String> {
    let mut file: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let contract = Contract {
        outlets: each(&mut file, "outlets", |o| {
            let shape = OutletShape {
                trial: take(o, "trial")?.as_bool().ok_or("trial")?,
                input: string(take(o, "input")?)?,
                output: string(take(o, "output")?)?,
                without: string(take(o, "without")?)?,
                limit_ms: take(o, "limit_ms")?.as_u64().ok_or("limit_ms")?,
                max_chars: take(o, "max_chars")?.as_u64().ok_or("max_chars")? as usize,
            };
            empty(o)?;
            Ok(shape)
        })?,
        types: each(&mut file, "types", |t| {
            let shape = if t.get("fields").is_some() {
                Shape::Fields(each(t, "fields", |ty| string(ty.take()))?)
            } else {
                Shape::Variants(each(t, "variants", |ty| {
                    (!ty.is_null()).then(|| string(ty.take())).transpose()
                })?)
            };
            empty(t)?;
            Ok(shape)
        })?,
    };
    empty(&file)?;
    Ok(contract)
}

fn take(from: &mut Value, name: &str) -> Result<Value, String> {
    from.as_object_mut()
        .and_then(|o| o.remove(name))
        .ok_or_else(|| format!("{name} is missing"))
}
fn string(value: Value) -> Result<String, String> {
    match value {
        Value::String(s) => Ok(s),
        other => Err(format!("{other} is not a name")),
    }
}
fn empty(rest: &Value) -> Result<(), String> {
    match rest.as_object().and_then(|o| o.keys().next()) {
        Some(name) => Err(format!("{name} is unknown")),
        None => Ok(()),
    }
}
fn each<T>(
    from: &mut Value,
    name: &str,
    read: impl Fn(&mut Value) -> Result<T, String>,
) -> Result<BTreeMap<String, T>, String> {
    let Value::Object(map) = take(from, name)? else {
        return Err(format!("{name} is not an object"));
    };
    let map: Map<String, Value> = map;
    map.into_iter()
        .map(|(key, mut value)| {
            let value = read(&mut value).map_err(|e| format!("{key}: {e}"))?;
            Ok((key, value))
        })
        .collect()
}
