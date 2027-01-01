// SPDX-License-Identifier: AGPL-3.0-only
//! The steps of a method: what each one hands on, and whether it may be left out.
use super::*;
use psys_outlets::envelope::{Criterion, Proof, Slot, Step};

/// Read the `steps.yaml` of a method. A step is required unless it says
/// `optional: true`, and it can only need steps above it.
///
/// # Errors
/// Names the step and what is wrong with it.
pub fn steps(yaml: &str) -> Parsed<Vec<Step>> {
    let v = document(yaml)?;
    fields(&v, &["steps"], &[])?;
    let mut steps: Vec<Step> = Vec::new();
    for v in list(&v["steps"], |v| Ok(v.clone()))? {
        fields(
            &v,
            &["id", "task"],
            &["needs", "gives", "done_when", "optional", "outward"],
        )?;
        let id = name(&v["id"])?;
        let step = step(&v, &id, &steps).map_err(|error| match error {
            named @ Error::Step(..) => named,
            other => Error::Step(id.clone(), format!("has a fault: {other}")),
        })?;
        steps.push(step);
    }
    if steps.is_empty() {
        return Err(Invalid("empty steps"));
    }
    Ok(steps)
}

fn step(v: &Value, id: &str, above: &[Step]) -> Parsed<Step> {
    let fault = |what: String| Err(Error::Step(id.into(), what));
    let optional_list = |key: &str| v.get(key).map(|v| list(v, text)).transpose();
    let flag = |key: &str| v.get(key).map_or(Ok(false), boolean);
    if above.iter().any(|step| step.id == id) {
        return fault("is there twice".into());
    }
    let needs = optional_list("needs")?.unwrap_or_default();
    unique(&needs)?;
    if let Some(needs) = needs
        .iter()
        .find(|n| !above.iter().any(|step| step.id == **n))
    {
        return fault(format!("needs {needs:?}, which is no step above it"));
    }
    let gives = v.get("gives").map(|v| list(v, slot)).transpose()?;
    let gives = gives.unwrap_or_default();
    unique(gives.iter().map(|slot| &slot.name))?;
    let lines = optional_list("done_when")?.unwrap_or_default();
    unique(&lines)?;
    let criteria: Vec<_> = lines.iter().map(|line| Criterion::read(line)).collect();
    if gives.is_empty() && criteria.is_empty() {
        return fault("names no output and no done_when line, so nothing could prove it".into());
    }
    let outward = flag("outward")?;
    if outward && !criteria.iter().any(|c| c.proof == Proof::Receipt) {
        return fault("acts outside and has no (receipt) line".into());
    }
    Ok(Step {
        // The core names the method itself when it takes the steps of one.
        skills: Vec::new(),
        id: id.into(),
        task: text(&v["task"])?,
        needs,
        gives,
        criteria,
        card: None,
        optional: flag("optional")?,
        outward,
    })
}

/// An output and the fields that have to be filled in.
fn slot(v: &Value) -> Parsed<Slot> {
    fields(v, &["name"], &["fields"])?;
    let fields = v.get("fields").map(|v| list(v, text)).transpose()?;
    if fields.as_ref().is_some_and(Vec::is_empty) {
        return Err(Invalid("empty fields"));
    }
    let fields = fields.unwrap_or_default();
    unique(&fields)?;
    Ok(Slot {
        name: name(&v["name"])?,
        fields,
    })
}

fn text(v: &Value) -> Parsed<String> {
    let s = string(v)?.trim();
    if s.is_empty() {
        return Err(Invalid("empty text"));
    }
    Ok(s.into())
}
