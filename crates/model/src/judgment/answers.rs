// SPDX-License-Identifier: AGPL-3.0-only
//! Answers that the service has given before. The same question to the same
//! model has the same answer, so it need not be sent or paid for again.
use psys_outlets::judgment::*;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Mutex, PoisonError},
};

/// Batches kept. The one that was unused for longest goes first.
const CAP: usize = 256;

/// It holds hashes and numbers, never the text of a question.
#[derive(Default)]
pub(crate) struct Answers(Mutex<Kept>);

#[derive(Default)]
struct Kept {
    turn: u64,
    batches: HashMap<Key, (u64, Vec<Judgment>)>,
}

pub(super) type Key = [u8; 32];

/// Names a batch by its owner, who may see it, the model and every question.
/// A new time or revision alone does not make it another batch, because each
/// prompt carries all that is judged. The caller still checks both.
pub(super) fn key(model: &str, questions: &[JudgmentQuestion]) -> Key {
    let mut digest = Sha256::new();
    let mut part = |text: &str| {
        digest.update((text.len() as u64).to_le_bytes());
        digest.update(text);
    };
    part(model);
    if let Some(JudgmentQuestion { scope, .. }) = questions.first() {
        let owner = &scope.owner;
        for text in [owner.product(), owner.person(), owner.agent()] {
            part(text);
        }
        part(&scope.visibility_scope);
    }
    for question in questions {
        part(&question.prompt);
        for input in &question.inputs {
            part(input.label);
            part(&format!("{:?}", input.given));
        }
        part(&format!("{:?}", question.primitive));
    }
    digest.finalize().into()
}

impl Answers {
    pub fn get(&self, key: &Key, questions: &[JudgmentQuestion]) -> Option<Vec<(u64, Judgment)>> {
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        kept.turn += 1;
        let turn = kept.turn;
        let (used, answers) = kept.batches.get_mut(key)?;
        *used = turn;
        let ids = questions.iter().map(|question| question.id);
        Some(ids.zip(answers.iter().cloned()).collect())
    }

    /// A refusal can be a passing one, so ask again after it.
    pub fn put(&self, key: Key, answers: &[(u64, Judgment)]) {
        let answers: Vec<_> = answers.iter().map(|(_, answer)| answer.clone()).collect();
        if answers.contains(&Judgment::Refused) {
            return;
        }
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        kept.turn += 1;
        let turn = kept.turn;
        if kept.batches.len() >= CAP && !kept.batches.contains_key(&key) {
            let oldest = kept.batches.iter().min_by_key(|(_, (used, _))| *used);
            if let Some(oldest) = oldest.map(|(key, _)| *key) {
                kept.batches.remove(&oldest);
            }
        }
        kept.batches.insert(key, (turn, answers));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_outlets::{At, Owner};

    fn question(prompt: &str, visibility: &str) -> JudgmentQuestion {
        JudgmentQuestion {
            id: 7,
            scope: JudgmentScope {
                owner: Owner::new("a", "b", "c").unwrap(),
                visibility_scope: visibility.into(),
                reference_timestamp: At(1),
                source_revision: 1,
                model_path: "m".into(),
                deadline: At(1),
            },
            prompt: prompt.into(),
            inputs: vec![],
            primitive: Primitive::Noul,
            min_confidence: 0.0,
            depends_on: None,
        }
    }

    #[test]
    fn another_reader_model_or_split_is_another_batch() {
        let base = key("m", &[question("ab", "x"), question("c", "x")]);
        let mut later = [question("ab", "x"), question("c", "x")];
        later[0].scope.reference_timestamp = At(9);
        assert_eq!(key("m", &later), base);
        for other in [
            key("n", &[question("ab", "x"), question("c", "x")]),
            key("m", &[question("ab", "y"), question("c", "y")]),
            key("m", &[question("a", "x"), question("bc", "x")]),
            key("m", &[question("ab", "x")]),
        ] {
            assert_ne!(other, base);
        }
    }

    #[test]
    fn the_longest_unused_batch_goes_first_and_a_refusal_is_not_kept() {
        let answers = Answers::default();
        let asked = |n: usize| [question(&n.to_string(), "x")];
        let yes = [(0, Judgment::Noul { yes: 0.5 })];
        for n in 0..CAP {
            answers.put(key("m", &asked(n)), &yes);
        }
        let known = |n| answers.get(&key("m", &asked(n)), &asked(n));
        assert_eq!(known(0), Some(vec![(7, Judgment::Noul { yes: 0.5 })]));
        answers.put(key("m", &asked(CAP)), &yes);
        assert!(known(0).is_some() && known(CAP).is_some());
        assert_eq!(known(1), None);
        answers.put(key("m", &asked(1)), &[(0, Judgment::Refused)]);
        assert_eq!(known(1), None);
    }
}
