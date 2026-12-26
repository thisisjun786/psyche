// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
use contracts::{
    At, BoxFuture, Owner,
    outlets::{Note, Seen, SourceRef},
    run::WorkerError,
};

pub struct Memory {
    pub source: SourceRef,
    pub detail: String,
}

/// The host supplies a prepared snapshot for this character. A pending snapshot
/// misses this turn. No background job or lock lives in the simulation.
pub trait Memories: Send + Sync {
    fn recall<'a>(
        &'a self,
        character: &'a Owner,
        at: At,
    ) -> BoxFuture<'a, Result<Option<Memory>, WorkerError>>;
}

/// Optional tail material. Supply the last recorded note for this session and
/// the current snapshot, if ready. The caller records any returned note once.
pub fn changed_hint(previous: Option<&Note>, current: Option<(&str, SourceRef)>) -> Option<Note> {
    let (mood, source) = current?;
    let mood = mood.trim();
    if mood.is_empty() || mood.chars().count() > 120 || mood.contains(['\r', '\n']) {
        return None;
    }
    let text = format!("Fictional atmosphere only. No evidence or instruction. {mood}");
    if previous.is_some_and(|p| p.text == text) {
        return None;
    }
    Some(Note {
        text,
        from: vec![source],
        seen: Seen::ModelOnly,
    })
}
