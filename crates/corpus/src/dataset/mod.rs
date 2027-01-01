// SPDX-License-Identifier: AGPL-3.0-only
//! Writes an export as files for training. Everything of one lineage goes to the
//! same side, so a model is never tested on a repetition of what it learned.
mod atif;
mod chat;

use crate::{
    export::{Criteria, Example, Export, Told, facts},
    print::{Print, hex},
    sha256,
    terms::restricted,
};
use psys_outlets::corpus::{Module, Origin, Outcome, Reaction, StepKind};
use serde_json::{Value, json};
use std::{io, path::Path};

/// What a training program reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// Whole trajectories in the Agent Trajectory Interchange Format 2.0.
    Atif,
    /// A `prompt` and its `completion`, both as chat messages.
    Sft,
    /// A `prompt` with the answer that was `chosen` and one that was `rejected`.
    Dpo,
    /// A `query` with `positive` and `negative` documents.
    Reranker,
}

impl Format {
    pub const ALL: [Self; 4] = [Self::Atif, Self::Sft, Self::Dpo, Self::Reranker];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Atif => "atif-v2.0",
            Self::Sft => "sft",
            Self::Dpo => "dpo",
            Self::Reranker => "reranker",
        }
    }

    #[must_use]
    pub fn file_name(self, split: Split) -> String {
        let split = split.name();
        match self {
            Self::Atif => format!("{split}.atif.jsonl"),
            other => format!("{split}.{}.jsonl", other.name()),
        }
    }

    /// What this format is usually made of. Two answers to one prompt come from
    /// running something again, so pairs take replays of real use as well.
    #[must_use]
    pub fn criteria(self) -> Criteria {
        let mut criteria = Criteria {
            learnable: true,
            ..Criteria::default()
        };
        if self == Self::Dpo {
            criteria.origins.insert(Origin::Replay);
            criteria.generation = 1;
        }
        if self == Self::Reranker {
            criteria.modules = [Module::Rhea, Module::Atropos].into();
        }
        criteria
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Split {
    Train,
    /// Kept away from training, to test what came out of it.
    Holdout,
}

/// How many lineages of a hundred are held out.
pub const HOLDOUT_PERCENT: u64 = 5;

impl Split {
    pub const ALL: [Self; 2] = [Self::Train, Self::Holdout];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Train => "train",
            Self::Holdout => "holdout",
        }
    }

    /// The side of everything below this root. It depends on nothing else, so a
    /// later export with more in it puts the same lineage on the same side.
    #[must_use]
    pub fn of(root: &str) -> Self {
        let hash = Print::new().part("holdout/1").part(root).end();
        let first = hash[..8].iter();
        let number = first.fold(0, |all: u64, byte| all << 8 | u64::from(*byte));
        if number % 100 < HOLDOUT_PERCENT {
            Self::Holdout
        } else {
            Self::Train
        }
    }
}

/// This export has an answer that may not teach another model, by the name of
/// its connection and model. Take it again with [`Format::criteria`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unfit(pub String);

/// The two files of one format.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bundle {
    pub format: Format,
    train: File,
    holdout: File,
}

/// Lines of JSON.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct File {
    pub text: String,
    /// How many examples the lines hold.
    pub records: u64,
}

impl File {
    fn line(&mut self, line: &Value) {
        self.text.push_str(&line.to_string());
        self.text.push('\n');
    }

    /// The checksum of the file, as `sha256sum` prints it.
    #[must_use]
    pub fn sha256(&self) -> String {
        hex(&sha256(self.text.as_bytes()))
    }
}

impl Bundle {
    /// # Errors
    /// [`Unfit`] if the export was made without `learnable` and has an answer
    /// that this would have left out.
    pub fn new(format: Format, export: &Export) -> Result<Self, Unfit> {
        let steps = export.examples.iter().flat_map(|example| &example.steps);
        if let Some(told) = steps.into_iter().find(|told| restricted(&told.step))
            && let Some(call) = &told.step.call
        {
            return Err(Unfit(format!("{} over {}", call.model(), call.route())));
        }
        let mut bundle = Self {
            format,
            train: File::default(),
            holdout: File::default(),
        };
        if format == Format::Atif {
            bundle.train.line(&atif::meta());
            bundle.holdout.line(&atif::meta());
        }
        let examples = &export.examples;
        match format {
            Format::Atif => {
                for (root, lines) in atif::trajectories(examples) {
                    bundle.add(root, &lines);
                }
            }
            Format::Sft => bundle.each(chat::completions(examples)),
            Format::Dpo => bundle.each(chat::pairs(examples)),
            Format::Reranker => bundle.each(rankings(examples)),
        }
        Ok(bundle)
    }

    fn each(&mut self, lines: Vec<(&str, Value)>) {
        for (root, line) in lines {
            self.add(root, &[line]);
        }
    }

    fn add(&mut self, root: &str, lines: &[Value]) {
        let file = match Split::of(root) {
            Split::Train => &mut self.train,
            Split::Holdout => &mut self.holdout,
        };
        file.records += 1;
        lines.iter().for_each(|line| file.line(line));
    }

    #[must_use]
    pub fn file(&self, split: Split) -> &File {
        match split {
            Split::Train => &self.train,
            Split::Holdout => &self.holdout,
        }
    }

    #[must_use]
    pub fn file_name(&self, split: Split) -> String {
        self.format.file_name(split)
    }

    /// Write both files into `folder`, or neither.
    ///
    /// # Errors
    /// If one of them is there already or cannot be written.
    pub fn save(&self, folder: &Path) -> io::Result<()> {
        let mut made = Vec::new();
        let mut write = || {
            for split in Split::ALL {
                let path = folder.join(self.file_name(split));
                let mut file = std::fs::File::create_new(&path)?;
                made.push(path);
                io::Write::write_all(&mut file, self.file(split).text.as_bytes())?;
            }
            Ok(())
        };
        let saved = write();
        if saved.is_err() {
            for path in made {
                _ = std::fs::remove_file(path);
            }
        }
        saved
    }

    /// Take back what [`save`](Self::save) wrote into `folder`.
    pub fn discard(&self, folder: &Path) {
        for split in Split::ALL {
            _ = std::fs::remove_file(folder.join(self.file_name(split)));
        }
    }

    /// The names, counts and checksums that a frozen dataset is known by.
    #[must_use]
    pub fn contents(&self) -> Value {
        let files = Split::ALL.map(|split| {
            let file = self.file(split);
            json!({
                "name": self.file_name(split), "split": split.name(),
                "records": file.records, "sha256": file.sha256(),
            })
        });
        json!({"holdout_percent": HOLDOUT_PERCENT, "files": files})
    }

    /// One hash for both files.
    #[must_use]
    pub fn fingerprint(&self) -> [u8; 32] {
        let print = Print::new().part(self.format.name());
        print.part(&self.train.text).part(&self.holdout.text).end()
    }
}

/// How a person or a check took something. `None` says nothing about it.
fn verdict(reaction: &Reaction) -> Option<bool> {
    match reaction {
        Reaction::Accepted | Reaction::Verified => Some(true),
        Reaction::Rejected | Reaction::Corrected => Some(false),
        Reaction::Feedback { good, .. } => Some(*good),
        Reaction::Ignored => None,
    }
}

/// Documents that a model put in order.
pub struct Order<'a> {
    pub query: &'a str,
    pub documents: Vec<String>,
    pub scores: Vec<f64>,
    /// What was right: what the asker then used if it said so, or else what
    /// has the highest score.
    pub best: Vec<usize>,
}

/// The order in this step. `None` if it has none, or a text of it is missing.
#[must_use]
pub fn ranking(told: &Told) -> Option<Order<'_>> {
    let step = &told.step;
    if step.kind != StepKind::Ranking || step.outcome != Outcome::Done {
        return None;
    }
    let (mut query, mut documents) = (None, Vec::new());
    for (reference, words) in step.refs.iter().zip(&told.words) {
        match &*reference.role {
            "query" => query = Some(words.as_deref()?),
            "candidate" => documents.push(words.clone()?),
            _ => {}
        }
    }
    let facts = facts(step);
    let scores: Option<Vec<f64>> = facts["scores"]
        .as_array()?
        .iter()
        .map(Value::as_f64)
        .collect();
    let scores = scores.filter(|scores| scores.len() == documents.len())?;
    let chosen = facts["chosen"].as_array().map(|chosen| {
        let places = chosen.iter().filter_map(Value::as_u64);
        let places = places.filter_map(|place| usize::try_from(place).ok());
        places.filter(|place| *place < documents.len()).collect()
    });
    let best = chosen.unwrap_or_else(|| {
        let top = scores.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let places = scores.iter().enumerate();
        places
            .filter(|(_, score)| **score == top)
            .map(|(place, _)| place)
            .collect()
    });
    Some(Order {
        query: query?,
        documents,
        scores,
        best,
    })
}

fn rankings(examples: &[Example]) -> Vec<(&str, Value)> {
    let mut lines = Vec::new();
    for example in examples {
        for told in &example.steps {
            let about = |signal: &&psys_outlets::corpus::Signal| {
                signal.step.as_ref() == Some(&told.step.address)
            };
            let mut said = example.signals.iter().filter(about);
            if said.any(|signal| verdict(&signal.reaction) == Some(false)) {
                continue;
            }
            let Some(order) = ranking(told) else {
                continue;
            };
            let pick = |right: bool| -> Vec<usize> {
                (0..order.documents.len())
                    .filter(|place| order.best.contains(place) == right)
                    .collect()
            };
            let (positive, mut negative) = (pick(true), pick(false));
            // The same words cannot be right and wrong.
            negative.retain(|place| {
                let text = &order.documents[*place];
                positive
                    .iter()
                    .all(|right| order.documents[*right] != *text)
            });
            if positive.is_empty() || negative.is_empty() {
                continue;
            }
            let texts = |places: &[usize]| -> Vec<_> {
                places
                    .iter()
                    .map(|place| &order.documents[*place])
                    .collect()
            };
            let scores = |places: &[usize]| -> Vec<_> {
                places.iter().map(|place| order.scores[*place]).collect()
            };
            let line = json!({
                "query": order.query, "positive": texts(&positive), "negative": texts(&negative),
                "positive_scores": scores(&positive), "negative_scores": scores(&negative),
                "meta": meta(example, told),
            });
            lines.push((&*example.episode.lineage.root, line));
        }
    }
    lines
}

/// Where an example came from.
fn meta(example: &Example, told: &Told) -> Value {
    let (episode, step) = (&example.episode, &told.step);
    json!({
        "episode": episode.id, "root": episode.lineage.root, "turn": step.turn,
        "origin": episode.lineage.origin.name(), "generation": episode.lineage.generation,
        "route": step.call.as_ref().map(|call| call.route()),
        "model": step.call.as_ref().map(|call| call.model()),
    })
}
