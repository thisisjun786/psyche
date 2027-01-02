// SPDX-License-Identifier: AGPL-3.0-only
//! A scenario that came with a pack, filled in by the person and started once.
use super::{Available, Check, Definition, Effect, Limits, Problem, Refused, Run, Step, Version};
use crate::format::{
    Actor, Availability, DocumentForm, Input, InputType, Mode, ReadSource, Scenario, Words,
};
use crate::start;
use std::collections::{BTreeMap, BTreeSet};

/// The one step of such a run, and what it leaves.
pub const RESULT: &str = "result";
/// The tool that reads a text file the person named.
const READ: &str = "read";
/// The tools that look on public web pages.
const WEB: [&str; 2] = ["web_search", "web_fetch"];

/// What the person gave for one input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Given {
    Text(String),
    /// The path of a text file.
    File(String),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unfit {
    #[error("it is an example only: {0}")]
    Example(String),
    #[error("it does more than read, and this program only runs official scenarios that read")]
    Acts,
    #[error("it is not made to run once")]
    NotOnce,
    #[error("it asks for no {0:?}")]
    Unknown(String),
    #[error("it needs {key:?}: {label}")]
    Missing { key: String, label: String },
    #[error("{key:?} {why}")]
    Wrong { key: String, why: String },
}

impl<T> Words<T> {
    fn of(&self, korean: bool) -> &T {
        if korean { &self.ko } else { &self.en }
    }
}

fn date(text: &str) -> bool {
    let parts: Vec<_> = text.split('-').collect();
    let number = |text: &str, digits: usize| {
        let whole = text.len() == digits && text.bytes().all(|byte| byte.is_ascii_digit());
        whole.then(|| text.parse::<u32>().unwrap_or_default())
    };
    let [year, month, day] = parts[..] else {
        return false;
    };
    let (Some(year), Some(month), Some(day)) = (number(year, 4), number(month, 2), number(day, 2))
    else {
        return false;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        2 => 28 + u32::from(leap),
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => 0,
    };
    (1..=days).contains(&day)
}

/// The text of one input as the step reads it.
fn checked(input: &Input, given: &Given) -> Result<String, Unfit> {
    let wrong = |why: String| {
        let key = input.key.clone();
        Err(Unfit::Wrong { key, why })
    };
    let text = match given {
        Given::Text(text) | Given::File(text) => text.trim(),
    };
    if text.is_empty() {
        return wrong("is empty".into());
    }
    let file = matches!(given, Given::File(_));
    if let InputType::Document { accepts } = &input.kind {
        let form = match file {
            true => DocumentForm::TextFile,
            false => DocumentForm::PastedText,
        };
        if !accepts.contains(&form) {
            return wrong(format!("cannot be given as {}", form.name()));
        }
        return Ok(match file {
            true => format!("in the file {text}"),
            false => text.into(),
        });
    }
    if file {
        return wrong("is no document, so give its value and not a file".into());
    }
    match &input.kind {
        InputType::Text { max_length } if text.chars().count() as u64 > *max_length => {
            return wrong(format!("has more than {max_length} characters"));
        }
        InputType::Number { min, max, .. } => {
            let number = text.replace([',', ' '], "").parse::<u64>();
            if !number.is_ok_and(|number| (*min..=*max).contains(&number)) {
                return wrong(format!("has to be a whole number from {min} to {max}"));
            }
        }
        InputType::Date if !date(text) => {
            return wrong("has to be a date such as 2027-03-31".into());
        }
        _ => {}
    }
    Ok(text.into())
}

impl Scenario {
    /// Whether it can be started here at all, before anybody is asked for its inputs.
    ///
    /// # Errors
    /// Says why not, in the language of the person.
    pub fn startable(&self, korean: bool) -> Result<(), Unfit> {
        if let Availability::ExampleOnly { reason } = &self.availability {
            return Err(Unfit::Example(reason.of(korean).clone()));
        }
        let effects = &self.effects;
        if !self.kits.is_empty()
            || effects.changes_source
            || effects.delivers
            || effects.charges
            || !effects.writes.is_empty()
        {
            return Err(Unfit::Acts);
        }
        if !self.modes.contains(&Mode::Once) {
            return Err(Unfit::NotOnce);
        }
        Ok(())
    }

    /// Make a definition for [`Run::once`] from what the person gave. `pack` is where the
    /// scenario came from.
    ///
    /// # Errors
    /// Names what is missing or wrong, or why this scenario cannot run.
    pub fn filled(
        &self,
        pack: &str,
        given: &BTreeMap<String, Given>,
        korean: bool,
    ) -> Result<Definition, Unfit> {
        self.startable(korean)?;
        let input = |key: &str| self.inputs.iter().find(|input| input.key == key);
        if let Some(key) = given.keys().find(|key| input(key).is_none()) {
            return Err(Unfit::Unknown(key.clone()));
        }
        let mut values = BTreeMap::new();
        for input in &self.inputs {
            match given.get(&input.key) {
                Some(value) => {
                    values.insert(input.key.as_str(), checked(input, value)?);
                }
                None if input.required => {
                    return Err(Unfit::Missing {
                        key: input.key.clone(),
                        label: input.label.of(korean).clone(),
                    });
                }
                None => {}
            }
        }
        for input in &self.inputs {
            if let Some(other) = &input.differs_from
                && let Some(value) = values.get(input.key.as_str())
                && values.get(other.as_str()) == Some(value)
            {
                let (key, why) = (input.key.clone(), format!("has to differ from {other:?}"));
                return Err(Unfit::Wrong { key, why });
            }
        }
        let mut tools = BTreeSet::new();
        if self.effects.reads.contains(&ReadSource::PublicWeb) {
            tools.extend(WEB.map(String::from));
        }
        if given.values().any(|value| matches!(value, Given::File(_))) {
            tools.insert(READ.into());
        }
        let connections = self.connections.iter().map(|one| one.name().into());
        let step = Step {
            id: RESULT.into(),
            task: self.task(&values, &tools, korean),
            uses: [WEB[0], READ]
                .into_iter()
                .find(|tool| tools.contains(*tool))
                .map(Into::into),
            needs: BTreeSet::new(),
            gives: [RESULT.into()].into(),
            delivery: None,
        };
        Ok(Definition {
            id: self.id.clone(),
            name: self.name.of(korean).clone(),
            schedule: None,
            connections: connections.collect(),
            tools,
            packs: [pack.into()].into(),
            steps: vec![step],
            limits: Limits::default(),
            until: vec![Check::Artifact(RESULT.into())],
        })
    }

    fn task(
        &self,
        values: &BTreeMap<&str, String>,
        tools: &BTreeSet<String>,
        korean: bool,
    ) -> String {
        let mut text = format!("{}\n\nDo this in order:\n", self.summary.of(korean));
        let steps = self.steps.iter().filter(|step| step.by == Actor::Agent);
        for (number, step) in steps.enumerate() {
            text += &format!("{}. {}\n", number + 1, step.text.of(korean));
        }
        if tools.len() > 1 {
            let names: Vec<_> = tools.iter().map(String::as_str).collect();
            text += &format!("These tools can all be used: {}.\n", names.join(", "));
        }
        text += "\nWhat the person gave:\n";
        for input in &self.inputs {
            if let Some(value) = values.get(input.key.as_str()) {
                text += &format!("- {}: {value}\n", input.label.of(korean));
            }
        }
        let what = self.playbook.what.as_deref();
        if let Some(rules) = start::playbook(&self.playbook.how, what) {
            text += &format!("\n{rules}\n");
        }
        text += if korean {
            "\nAnswer in Korean."
        } else {
            "\nAnswer in the language of what the person gave."
        };
        text
    }
}

impl Run {
    /// Pin a definition that came with a release and that the person starts themselves. It was
    /// reviewed there and only reads, so a try would be the same as the run.
    ///
    /// # Errors
    /// Fails if something is missing here or a step would do more than read.
    pub fn once(definition: Definition, available: &Available) -> Result<Self, Refused> {
        let problems: Vec<Problem> = definition.problems(available);
        if !problems.is_empty() {
            return Err(Refused::Problems(problems));
        }
        let reads = |name: &String| {
            let tool = available.tools.get(name);
            tool.is_some_and(|tool| tool.effect == Effect::Reads)
        };
        if !definition.tools.iter().all(reads) {
            return Err(Refused::Untried(definition.id));
        }
        Ok(Self(Version {
            number: 1,
            definition,
        }))
    }
}
