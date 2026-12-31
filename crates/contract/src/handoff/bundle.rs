// SPDX-License-Identifier: AGPL-3.0-only
//! What crosses between the apps, and what never does.
use super::Refusal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub type Result<T> = std::result::Result<T, Refusal>;

/// The most text one request or report carries, file contents included.
pub const MAX_TEXT_BYTES: usize = 1024 * 1024;

/// What stays in the app it belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Private {
    Memory,
    Record,
    Instructions,
    Permission,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// Material of the work itself.
    Work,
    Private(Private),
}

/// Something the sending app could attach. The core states the origin.
#[derive(Clone, Debug)]
pub struct Item {
    pub name: String,
    pub text: String,
    pub origin: Origin,
}

/// Asked about every outgoing text. The core knows its private words, so it
/// says what a text gives away. Origins alone cannot catch a quoted memory.
pub type Screen<'a> = dyn Fn(&str) -> Option<Private> + 'a;

/// An attached text file. Its name is relative to [`Notes::place`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct File {
    pub name: String,
    pub text: String,
}

/// Exactly what was checked, and where.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Subject {
    pub target: String,
    /// The revision or content hash of the target.
    pub version: String,
    pub environment: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub name: String,
    pub subject: Subject,
    pub passed: bool,
    pub evidence: String,
}

impl Check {
    /// The earlier result, only if the target, version and environment are all
    /// the same now. None means that the check has to run again.
    pub fn reuse(&self, now: &Subject) -> Option<bool> {
        (self.subject == *now).then_some(self.passed)
    }
}

/// An approval that somebody still has to give. It carries no right to act.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pending {
    pub act: String,
    pub why: String,
}

/// Where the work stands. A request and a report both carry it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Notes {
    pub decisions: Vec<String>,
    /// Where the work is, such as a folder and branch.
    pub place: String,
    /// Names only, relative to `place`.
    pub changed_files: Vec<String>,
    pub checks: Vec<Check>,
    pub pending_approvals: Vec<Pending>,
    pub next_action: String,
}

/// A request before packing.
#[derive(Clone, Debug, Default)]
pub struct Offer {
    /// Names this work for good. Use the same one after a restart.
    pub id: String,
    pub ability: String,
    pub goal: String,
    pub task: String,
    pub notes: Notes,
    /// The only files to attach.
    pub files: Vec<String>,
}

/// Work for another app. It says what is wanted and gives no authority.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub(super) id: String,
    pub(super) ability: String,
    goal: String,
    task: String,
    notes: Notes,
    files: Vec<File>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Done,
    Failed,
}

/// What was done, what it rests on and what is left.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    outcome: Outcome,
    summary: String,
    notes: Notes,
    files: Vec<File>,
}

impl Request {
    /// Attach only the files the offer names. Fails without a partial result if
    /// one is missing or private, or if the screen objects to any text.
    pub fn pack(offer: Offer, items: &[Item], screen: &Screen<'_>) -> Result<Self> {
        let request = Self {
            files: attach(&offer.files, items)?,
            id: offer.id,
            ability: offer.ability,
            goal: offer.goal,
            task: offer.task,
            notes: offer.notes,
        };
        request.check()?;
        screened(&request.texts(), screen)?;
        Ok(request)
    }

    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn ability(&self) -> &str {
        &self.ability
    }
    pub fn goal(&self) -> &str {
        &self.goal
    }
    pub fn task(&self) -> &str {
        &self.task
    }
    pub fn notes(&self) -> &Notes {
        &self.notes
    }
    pub fn files(&self) -> &[File] {
        &self.files
    }

    // Both `texts` name every field, so a new one cannot escape the checks.
    fn texts(&self) -> Vec<(&'static str, &str)> {
        let Self {
            id,
            ability,
            goal,
            task,
            notes,
            files,
        } = self;
        let mut texts = vec![
            ("id", id.as_str()),
            ("ability", ability),
            ("goal", goal),
            ("task", task),
        ];
        shared_texts(notes, files, &mut texts);
        texts
    }

    pub(super) fn check(&self) -> Result<()> {
        if self.notes.next_action.trim().is_empty() {
            return Err(Refusal::Invalid("next action"));
        }
        check(&self.texts(), &self.notes, &self.files)
    }
}

impl Report {
    /// The same rules as [`Request::pack`], for the way back.
    pub fn pack(
        outcome: Outcome,
        summary: &str,
        notes: Notes,
        files: &[String],
        items: &[Item],
        screen: &Screen<'_>,
    ) -> Result<Self> {
        let report = Self {
            outcome,
            summary: summary.into(),
            notes,
            files: attach(files, items)?,
        };
        report.check()?;
        screened(&report.texts(), screen)?;
        Ok(report)
    }

    pub fn outcome(&self) -> Outcome {
        self.outcome
    }
    pub fn summary(&self) -> &str {
        &self.summary
    }
    pub fn notes(&self) -> &Notes {
        &self.notes
    }
    pub fn files(&self) -> &[File] {
        &self.files
    }

    fn texts(&self) -> Vec<(&'static str, &str)> {
        let Self {
            outcome: _,
            summary,
            notes,
            files,
        } = self;
        let mut texts = vec![("summary", summary.as_str())];
        shared_texts(notes, files, &mut texts);
        texts
    }

    pub(super) fn check(&self) -> Result<()> {
        check(&self.texts(), &self.notes, &self.files)
    }
}

impl Notes {
    /// The rules every frame applies to its notes.
    pub(super) fn check(&self) -> Result<()> {
        let mut texts = Vec::new();
        shared_texts(self, &[], &mut texts);
        check(&texts, self, &[])
    }
}

fn shared_texts<'a>(notes: &'a Notes, files: &'a [File], texts: &mut Vec<(&'static str, &'a str)>) {
    let Notes {
        decisions,
        place,
        changed_files,
        checks,
        pending_approvals,
        next_action,
    } = notes;
    texts.push(("place", place));
    texts.push(("next action", next_action));
    texts.extend(decisions.iter().map(|text| ("decision", text.as_str())));
    texts.extend(changed_files.iter().map(|n| ("changed file", n.as_str())));
    for Check {
        name,
        subject:
            Subject {
                target,
                version,
                environment,
            },
        passed: _,
        evidence,
    } in checks
    {
        texts.extend([name, target, version, environment, evidence].map(|t| ("check", t.as_str())));
    }
    for Pending { act, why } in pending_approvals {
        texts.extend([act, why].map(|text| ("pending approval", text.as_str())));
    }
    for File { name, text } in files {
        texts.push(("file name", name));
        texts.push(("file", text));
    }
}

fn check(texts: &[(&'static str, &str)], notes: &Notes, files: &[File]) -> Result<()> {
    if texts.iter().map(|(_, text)| text.len()).sum::<usize>() > MAX_TEXT_BYTES {
        return Err(Refusal::TooLarge);
    }
    for &(part, text) in texts {
        // The work may have no place yet, a report may leave nothing to do and
        // an attached file may be empty.
        if text.trim().is_empty() && !matches!(part, "place" | "next action" | "file") {
            return Err(Refusal::Invalid(part));
        }
    }
    let names = files.iter().map(|file| &file.name);
    if !names.clone().all(|name| inside(name)) || names.collect::<BTreeSet<_>>().len() < files.len()
    {
        return Err(Refusal::Invalid("file name"));
    }
    if !notes.changed_files.iter().all(|name| inside(name)) {
        return Err(Refusal::Invalid("changed file"));
    }
    Ok(())
}

/// A name that stays below its folder on every system.
pub(super) fn inside(name: &str) -> bool {
    !name.contains(|c: char| c == '\\' || c.is_control())
        && !name.as_bytes().get(1).is_some_and(|&c| c == b':')
        && name
            .split('/')
            .all(|part| !matches!(part.trim(), "" | "." | ".."))
}

fn attach(wanted: &[String], items: &[Item]) -> Result<Vec<File>> {
    wanted
        .iter()
        .map(|name| {
            let mut found = items.iter().filter(|item| item.name == *name);
            let (Some(item), None) = (found.next(), found.next()) else {
                return Err(Refusal::File);
            };
            match item.origin {
                Origin::Work => Ok(File {
                    name: item.name.clone(),
                    text: item.text.clone(),
                }),
                Origin::Private(kind) => Err(Refusal::Private { part: "file", kind }),
            }
        })
        .collect()
}

fn screened(texts: &[(&'static str, &str)], screen: &Screen<'_>) -> Result<()> {
    for &(part, text) in texts {
        if let Some(kind) = screen(text) {
            return Err(Refusal::Private { part, kind });
        }
    }
    Ok(())
}
