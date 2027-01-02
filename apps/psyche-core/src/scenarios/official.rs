// SPDX-License-Identifier: AGPL-3.0-only
//! The scenarios that came with the packs of the product. The person starts one with their own
//! inputs. They only read, so a run needs no try and no agreement.
use super::{Lock, SCENARIO, Saved, Scenarios, failed, view, walk::Progress};
use crate::live::Wall;
use psys_method::{
    format::{Actor, InputType, Scenario, Words},
    studio::{Given, Run},
};
use psys_model::Clock as _;
use psys_outlets::rows::read;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// One input as the model or the command line gives it.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum Input {
    Text(String),
    Number(u64),
    File { file: String },
}

impl From<Input> for Given {
    fn from(input: Input) -> Self {
        match input {
            Input::Text(text) => Self::Text(text),
            Input::Number(number) => Self::Text(number.to_string()),
            Input::File { file } => Self::File(file),
        }
    }
}

fn both(words: &Words) -> Value {
    json!({"ko":words.ko,"en":words.en})
}

fn inputs(scenario: &Scenario) -> Vec<Value> {
    let inputs = scenario.inputs.iter().map(|input| {
        let takes = match &input.kind {
            InputType::Text { max_length } => format!("text of up to {max_length} characters"),
            InputType::Number { unit, min, max } => {
                format!("whole number from {min} to {max}, {}", unit.name())
            }
            InputType::Date => "date such as 2027-03-31".into(),
            InputType::TimeWindow => "time window such as 08:00-10:00".into(),
            InputType::Document { accepts } => {
                let forms: Vec<_> = accepts.iter().map(|form| form.name()).collect();
                format!("document as {}", forms.join(" or "))
            }
        };
        json!({"key":input.key,"label":both(&input.label),"required":input.required,"takes":takes})
    });
    inputs.collect()
}

/// Enough to choose one and to ask for what it needs.
pub(super) fn brief(scenario: &Scenario) -> Value {
    let mut brief = json!({"id":scenario.id,"official":true,"name":both(&scenario.name),
        "summary":both(&scenario.summary),"inputs":inputs(scenario)});
    if let Err(why) = scenario.startable(false) {
        brief["not_here"] = json!(why.to_string());
    }
    brief
}

/// Everything about one.
pub(super) fn whole(scenario: &Scenario) -> Value {
    let mut whole = brief(scenario);
    let steps = scenario.steps.iter().map(|step| {
        let by = match step.by {
            Actor::Agent => "agent",
            Actor::Person => "person",
        };
        json!({"by":by,"text":both(&step.text)})
    });
    whole["steps"] = steps.collect();
    whole["invented_example"] = both(&scenario.result);
    whole["handoff"] = handoff(scenario);
    whole
}

fn handoff(scenario: &Scenario) -> Value {
    let mut handoff = both(&scenario.handoff.text);
    if let Some(url) = &scenario.handoff.url {
        handoff["url"] = json!(url);
    }
    handoff
}

/// Whether the person writes Korean.
fn korean(given: &BTreeMap<String, Given>) -> bool {
    given.values().any(|value| {
        let (Given::Text(text) | Given::File(text)) = value;
        text.chars().any(|c| matches!(c, '가'..='힣'))
    })
}

impl Scenarios {
    /// The official scenario with this ID, unless the person made one of that name.
    pub(super) async fn official(&self, id: &str) -> Result<Option<Scenario>, String> {
        let Some(found) = self.packs.brings(id) else {
            return Ok(None);
        };
        let own = read::<Saved>(&self.store, &format!("{SCENARIO}{id}")).await;
        if own.map_err(failed)?.is_some() {
            return Ok(None);
        }
        let all = self.packs.scenarios();
        let all = all.map_err(|error| format!("the pack {found:?} cannot be read: {error}"))?;
        Ok(all.into_iter().find(|scenario| scenario.id == id))
    }

    /// Run one now.
    pub(super) async fn start_official(
        &self,
        scenario: &Scenario,
        inputs: BTreeMap<String, Input>,
    ) -> Result<Value, String> {
        let given = inputs.into_iter().map(|(key, input)| (key, input.into()));
        let given: BTreeMap<String, Given> = given.collect();
        let pack = self.packs.brings(&scenario.id).unwrap_or_default();
        let definition = scenario.filled(pack, &given, korean(&given));
        let definition = definition.map_err(failed)?;
        let usable = self.usable(&definition);
        let pinned = Run::once(definition, &usable).map_err(failed)?;
        let run = self.now(&scenario.id);
        let Some(_lock): Option<Lock> = self.lock(&run)? else {
            return Err("this run has just begun elsewhere".into());
        };
        let mut progress = Progress::new(run, pinned, self.folder.clone(), &usable)?;
        self.walk(&mut progress).await?;
        let mut view = view(&progress);
        view["handoff"] = handoff(scenario);
        Ok(view)
    }

    /// The name of a run that somebody starts now.
    pub(super) fn now(&self, id: &str) -> String {
        format!("{id}@now-{}-{}", Wall.now().0, std::process::id())
    }
}
