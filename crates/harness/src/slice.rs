// SPDX-License-Identifier: AGPL-3.0-only
//! What one worker gets: its own piece, with one kit and at most two skills.
//! It never gets the conversation, the other steps or a list of everything there is.
use crate::{Ask, Assignment, Envelope, Ledger, Slot, Wider};
use std::fmt::Write;

pub const MAX_SKILLS: usize = 2;

/// A method page that the core took from wherever it keeps its methods.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Page {
    pub name: String,
    /// The exact version, so the run can name what it followed.
    pub revision: String,
    pub text: String,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("a worker takes at most {MAX_SKILLS} skills, not {0}")]
pub struct TooManySkills(pub usize);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Slice {
    pub envelope: Envelope,
    pub assignment: Assignment,
    pub gives: Vec<Slot>,
    pub kit: Option<Page>,
    pub skills: Vec<Page>,
}

impl Ledger {
    /// The piece of work that belongs to a started step.
    ///
    /// # Errors
    /// The step asks for more than the goal's envelope has.
    pub fn slice(&self, assignment: &Assignment, ask: Ask) -> Result<Slice, Wider> {
        let (task, criteria, gives) = self
            .step(&assignment.step)
            .map(|step| {
                (
                    step.task.as_str(),
                    step.criteria.clone(),
                    step.gives.clone(),
                )
            })
            .unwrap_or_default();
        Ok(Slice {
            envelope: self.plan().envelope.piece(task, criteria, ask)?,
            assignment: assignment.clone(),
            gives,
            kit: None,
            skills: Vec::new(),
        })
    }
}

impl Slice {
    /// A piece of work that is no step of a ledger, such as one that a conversation
    /// hands out. It has no earlier step to get anything from.
    ///
    /// # Errors
    /// It asks for more than the whole has.
    pub fn of(whole: &Envelope, name: &str, task: &str, ask: Ask) -> Result<Self, Wider> {
        Ok(Self {
            envelope: whole.piece(task, Vec::new(), ask)?,
            assignment: Assignment {
                step: name.into(),
                attempt: 1,
                inputs: Vec::new(),
                absent: Vec::new(),
                faults: Vec::new(),
            },
            gives: Vec::new(),
            kit: None,
            skills: Vec::new(),
        })
    }

    /// # Errors
    /// There are more skills than a worker follows well.
    pub fn with(mut self, kit: Option<Page>, skills: Vec<Page>) -> Result<Self, TooManySkills> {
        if skills.len() > MAX_SKILLS {
            return Err(TooManySkills(skills.len()));
        }
        self.kit = kit;
        self.skills = skills;
        Ok(self)
    }

    /// The same slice always gives the same text.
    #[must_use]
    pub fn text(&self) -> String {
        let envelope = &self.envelope;
        let mut text = format!(
            "{}\n\nThis is one piece of: {}\n{}\n",
            envelope.task.as_deref().unwrap_or(&envelope.goal),
            envelope.goal,
            envelope.reach.says(),
        );
        if let Some(method) = envelope.route.how() {
            line(&mut text, "It ends when", method.ends());
        }
        if let Some(target) = envelope.route.what() {
            line(&mut text, "Keep", target.keep());
            line(&mut text, "Not good enough", target.reject());
        }
        let inputs = self.assignment.inputs.iter();
        let inputs = inputs.map(|i| format!("{} from {} ({})", i.name, i.step, i.digest));
        let gives = self.gives.iter().map(|slot| match slot.fields.as_slice() {
            [] => slot.name.clone(),
            fields => format!("{}, as JSON with {}", slot.name, fields.join(", ")),
        });
        let criteria = envelope.criteria.iter().map(|c| c.text.clone());
        let faults = self.assignment.faults.iter().map(ToString::to_string);
        list(&mut text, "Stay within", envelope.scope.iter().cloned());
        list(&mut text, "You get", inputs);
        let absent = self.assignment.absent.iter().cloned();
        list(&mut text, "Left out before you", absent);
        list(&mut text, "Hand over", gives);
        list(&mut text, "Done when", criteria);
        list(&mut text, "Stop when", envelope.stop.iter().cloned());
        list(&mut text, "Wrong the last time", faults);
        for page in self.kit.iter().chain(&self.skills) {
            let _ = write!(text, "\n# {} ({})\n\n", page.name, page.revision);
            text.push_str(page.text.trim());
            text.push('\n');
        }
        text
    }
}

fn line(text: &mut String, head: &str, body: &str) {
    let _ = writeln!(text, "{head}: {body}.");
}

fn list(text: &mut String, head: &str, items: impl Iterator<Item = String>) {
    for (at, item) in items.enumerate() {
        if at == 0 {
            let _ = write!(text, "\n{head}:\n");
        }
        let _ = writeln!(text, "- {item}");
    }
}
