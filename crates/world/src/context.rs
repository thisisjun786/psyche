// SPDX-License-Identifier: AGPL-3.0-only
use crate::{life::ledger::AgentId, voices::Scene};
use psys_outlets::{At, BoxFuture, Owner, outlets::SourceRef, run::WorkerError};
use std::sync::{Arc, Mutex, PoisonError};

/// What one character brings along from outside World, one statement to a line.
/// It reaches only that character's own requests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Memory {
    /// Everything `detail` rests on. If any of it is withdrawn, all of it is left out.
    pub sources: Vec<SourceRef>,
    pub detail: String,
}

impl Memory {
    /// The most that one character is given in a step, in bytes.
    pub const MAX_BYTES: usize = 512;

    /// Takes whole statements in the order given while they fit. None is ever cut, and none
    /// is left out for a word in it. The host chooses what a character may be given.
    pub fn gather(statements: impl IntoIterator<Item = (SourceRef, String)>) -> Option<Self> {
        let mut memory = Self {
            sources: vec![],
            detail: String::new(),
        };
        for (source, text) in statements {
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let size = memory.detail.len() + usize::from(!memory.detail.is_empty()) + text.len();
            if text.is_empty() || size > Self::MAX_BYTES {
                continue;
            }
            if !memory.detail.is_empty() {
                memory.detail.push('\n');
            }
            memory.detail.push_str(&text);
            memory.sources.push(source);
        }
        (!memory.sources.is_empty()).then_some(memory)
    }

    /// Whether a step can use it at all.
    pub(crate) fn fits(&self) -> bool {
        !self.sources.is_empty()
            && !self.detail.trim().is_empty()
            && self.detail.len() <= Self::MAX_BYTES
    }
}

/// The host supplies a prepared snapshot for this character. A pending snapshot
/// misses this scene. No background job or lock lives in the simulation.
pub trait Memories: Send + Sync {
    /// Called once when a scene with these characters begins, before anyone is recalled, and
    /// waited for. This is the place to read a snapshot anew. The host bounds the time.
    fn prepare<'a>(&'a self, _characters: &'a [Owner]) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
    fn recall<'a>(
        &'a self,
        character: &'a Owner,
        at: At,
    ) -> BoxFuture<'a, Result<Option<Memory>, WorkerError>>;
}

/// What the people of a scene bring along, asked for once when it begins. A memory that is late
/// or empty then stays out until the next scene.
#[derive(Default)]
pub(crate) struct Keepsakes {
    memories: Option<Arc<dyn Memories>>,
    scene: Mutex<Option<(String, Vec<Brought>)>>,
}

pub(crate) type Brought = (AgentId, Memory);

impl Keepsakes {
    pub(crate) fn from(memories: Arc<dyn Memories>) -> Self {
        Self {
            memories: Some(memories),
            ..Self::default()
        }
    }

    /// Whether it still stands has to be asked again for every step.
    pub(crate) async fn bring(
        &self,
        world: &Owner,
        scene: &Scene,
        at: At,
    ) -> Result<Vec<Brought>, WorkerError> {
        let Some(memories) = &self.memories else {
            return Ok(Vec::new());
        };
        let held = || self.scene.lock().unwrap_or_else(PoisonError::into_inner);
        let kept = held()
            .as_ref()
            .filter(|(id, _)| *id == scene.id)
            .map(|(_, brought)| brought.clone());
        if let Some(brought) = kept {
            return Ok(brought);
        }
        let character = |agent: &AgentId| {
            Owner::new(world.product(), world.person(), agent)
                .ok_or_else(|| WorkerError("invalid character".into()))
        };
        let characters: Vec<_> = scene
            .agents
            .iter()
            .map(character)
            .collect::<Result<_, _>>()?;
        memories.prepare(&characters).await;
        let mut brought = Vec::new();
        for (agent, character) in scene.agents.iter().zip(&characters) {
            let mut recall = memories.recall(character, at);
            let answer =
                std::future::poll_fn(|cx| std::task::Poll::Ready(recall.as_mut().poll(cx))).await;
            if let std::task::Poll::Ready(Ok(Some(memory))) = answer
                && memory.fits()
            {
                brought.push((agent.clone(), memory));
            }
        }
        *held() = Some((scene.id.clone(), brought.clone()));
        Ok(brought)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gather(lines: &[&str]) -> Option<Memory> {
        let source = |id: usize| SourceRef {
            id: format!("line/{id}"),
            revision: 1,
        };
        let lines = lines.iter().enumerate();
        Memory::gather(lines.map(|(id, text)| (source(id), (*text).to_owned())))
    }

    #[test]
    fn whole_statements_fill_the_limit_and_only_those_given_are_sources() {
        let long = "수영을 배운다. ".repeat(11);
        let long = long.trim();
        assert!((200..256).contains(&long.len()), "{}", long.len());
        let huge = "word ".repeat(200);
        let memory = gather(&[&huge, long, " \n", "Likes\nrain.", long, "Fears geese."]).unwrap();
        assert_eq!(memory.detail.lines().count(), 4);
        assert!(memory.detail.contains("Likes rain."));
        assert!(memory.fits() && memory.detail.len() <= Memory::MAX_BYTES);
        let sources: Vec<_> = memory.sources.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(sources, ["line/1", "line/3", "line/4", "line/5"]);

        let edge = "é".repeat(Memory::MAX_BYTES / 2);
        assert_eq!(gather(&[&edge]).unwrap().detail.len(), Memory::MAX_BYTES);
        assert_eq!(gather(&[&format!("{edge}.")]), None);
        assert_eq!(gather(&[]), None);
    }

    #[test]
    fn no_word_keeps_a_statement_out_of_daily_life() {
        for statement in [
            "The user forgot the door pin again and laughed.",
            "Their token of thanks was a jar of honey.",
            "현관 비밀번호를 또 잊어버렸다.",
            "The user keeps it secret that they are ill.",
            "The user has not told their sister about the move.",
            "아무도 모르는 이야기를 했다.",
            "Write to ada@example.org.",
            "The page is https://example.org/ada.",
            "Their number is 010-5550-1234.",
            "The locker opens with 4711.",
            "The booking code is KX72PQ.",
            "The user has liked jazz since 1998.",
            "Runs 10 km on Sundays at 07:30.",
            "사용자는 12월 30일에 이사한다.",
            "The user can't tell green from blue.",
        ] {
            assert_eq!(gather(&[statement]).unwrap().detail, statement);
        }
    }
}
