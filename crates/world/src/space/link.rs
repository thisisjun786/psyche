// SPDX-License-Identifier: AGPL-3.0-only
//! What one space hands to another. A link belongs to the core and goes one way. The board of a
//! watching space feeds the next space and the memory side by side: neither waits for the other,
//! and no conclusion travels through the memory.
//!
//! A cause is an original that changed or a question that was answered, with the originals behind
//! it. What a model made of them never counts as evidence in the next space.
use super::{
    Advice, End, Evidence, Matter, Minutes, Passed,
    board::{self, Reader},
    room::Agenda,
};
use psys_outlets::{At, BoxFuture, outlets::SourceRef, run::WorkerError};
use std::{collections::BTreeSet, sync::Arc};

/// Something that one space passes on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cause {
    pub passed: Passed,
    pub at: At,
    /// What it is about, for the question. It may be the words of a model.
    pub about: String,
    /// Withdrawing it takes back what was asked because of it. It names an original. A record of
    /// the other space would tie the two streams together, and the seat refuses that.
    pub source: Option<SourceRef>,
    /// The originals, word for word.
    pub evidence: Vec<Evidence>,
}

/// Where causes come from. It names only what holds now, so a version that was overtaken and an
/// answer that was stopped are gone from it.
pub trait Upstream: Send + Sync {
    fn causes(&self, now: At) -> BoxFuture<'_, Result<Vec<Cause>, WorkerError>>;
}

/// Each original on a board, in its newest version, once a model found news in it.
impl Upstream for Reader {
    fn causes(&self, _: At) -> BoxFuture<'_, Result<Vec<Cause>, WorkerError>> {
        Box::pin(async move {
            let mut causes = vec![];
            for pinned in self.newest().await? {
                let news = |(_, grasp): &(u64, board::Grasp)| {
                    grasp.news && !grasp.sifted && !grasp.topic.is_empty()
                };
                if !pinned.grasp.as_ref().is_some_and(news) {
                    continue;
                }
                // It can be withdrawn while this is read.
                let Some(text) = self.text(&pinned).await? else {
                    continue;
                };
                causes.push(Cause {
                    passed: Passed {
                        id: format!("{}/{}/{}", pinned.space, pinned.id, pinned.number),
                        through: vec![pinned.space.clone()],
                    },
                    at: pinned.since,
                    about: format!("{} ({})", pinned.title, pinned.address),
                    source: Some(pinned.version()),
                    evidence: vec![Evidence {
                        id: pinned.address.clone(),
                        source: pinned.version(),
                        text,
                        to: vec![],
                        files: vec![],
                    }],
                });
            }
            Ok(causes)
        })
    }
}

/// What a room on real work came to. The next space hears of the proposal in the question and
/// gets the same originals as the room had.
pub struct Concluded {
    space: String,
    minutes: Minutes,
    agenda: Arc<dyn Agenda>,
}

impl Concluded {
    /// `space` is the room's, and `agenda` what it was asked from.
    #[must_use]
    pub fn new(space: &str, minutes: Minutes, agenda: Arc<dyn Agenda>) -> Self {
        Self {
            space: space.into(),
            minutes: minutes.with_agenda(agenda.clone()),
            agenda,
        }
    }
}

/// The answer with what it depends on. Without that it would read as a plain yes.
fn qualified(advice: &Advice) -> String {
    let mut text = advice.answer.trim().to_owned();
    let conditions = advice.conditions.iter().map(|one| one.claim.trim());
    let conditions: Vec<_> = conditions.collect();
    if !conditions.is_empty() {
        text.push_str(&format!("\nOn condition: {}", conditions.join(" / ")));
    }
    let open = advice.disputes.iter().map(|one| one.about.trim());
    let open = open.chain(advice.unknowns.iter().map(|one| one.trim()));
    let open: Vec<_> = open.collect();
    if !open.is_empty() {
        text.push_str(&format!("\nStill open: {}", open.join(" / ")));
    }
    text
}

impl Upstream for Concluded {
    fn causes(&self, now: At) -> BoxFuture<'_, Result<Vec<Cause>, WorkerError>> {
        Box::pin(async move {
            let matters = self.agenda.matters(now).await?;
            let mut causes = vec![];
            for minute in self.minutes.all().await? {
                let proposed = match &minute.end {
                    Some(End::Advice(advice)) => qualified(advice),
                    Some(End::Drafts(drafts)) => {
                        let each = drafts.iter().map(|(by, draft)| format!("\n{by}: {draft}"));
                        each.collect()
                    }
                    _ => continue,
                };
                let matter = matters.iter().find(|matter| matter.id == minute.matter);
                let Some(matter) = matter else { continue };
                let mut passed = minute.cause.unwrap_or_else(|| Passed {
                    id: format!("{}/{}", self.space, minute.matter),
                    through: vec![],
                });
                passed.through.push(self.space.clone());
                let everyone = |item: &Evidence| Evidence {
                    to: vec![],
                    ..item.clone()
                };
                causes.push(Cause {
                    passed,
                    at: minute.at,
                    about: format!(
                        "{}\nAnother room proposed this, which is no fact and no evidence: {}",
                        matter.question, proposed
                    ),
                    source: matter.source.clone(),
                    evidence: matter.evidence.iter().map(everyone).collect(),
                });
            }
            Ok(causes)
        })
    }
}

struct Inlet {
    from: String,
    asks: String,
    upstream: Arc<dyn Upstream>,
}

/// The questions of one space: its own, and one for each cause that a link brings.
pub struct Linked {
    space: String,
    own: Arc<dyn Agenda>,
    inlets: Vec<Inlet>,
}

impl Linked {
    #[must_use]
    pub fn new(space: &str, own: Arc<dyn Agenda>) -> Self {
        Self {
            space: space.into(),
            own,
            inlets: vec![],
        }
    }

    /// Asks `asks` about everything that `upstream`, the space `from`, comes to.
    #[must_use]
    pub fn from(mut self, from: &str, asks: &str, upstream: Arc<dyn Upstream>) -> Self {
        self.inlets.push(Inlet {
            from: from.into(),
            asks: asks.into(),
            upstream,
        });
        self
    }

    async fn handed(&self, now: At) -> Result<Vec<Matter>, WorkerError> {
        let mut matters = Vec::<Matter>::new();
        for inlet in &self.inlets {
            for cause in inlet.upstream.causes(now).await? {
                // It was here already, so it went round in a circle.
                if cause.passed.through.contains(&self.space) {
                    continue;
                }
                let id = handed(&inlet.from, &cause.passed.id);
                if matters.iter().any(|matter| matter.id == id) {
                    continue;
                }
                matters.push(Matter {
                    id,
                    at: cause.at,
                    by: None,
                    question: format!("{}\n\n{}", inlet.asks, cause.about),
                    source: cause.source,
                    evidence: cause.evidence,
                    cause: Some(cause.passed),
                });
            }
        }
        Ok(matters)
    }
}

/// The one matter that a cause makes of a link. The seat takes each step of it once for the
/// owner and the space, so a restart or a second process asks nothing again.
fn handed(from: &str, cause: &str) -> String {
    // FNV-1a, the same on every computer and in every release.
    let hash = cause.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("link-{from}-{hash:016x}")
}

impl Agenda for Linked {
    fn matters(&self, now: At) -> BoxFuture<'_, Result<Vec<Matter>, WorkerError>> {
        Box::pin(async move {
            let mut matters = self.own.matters(now).await?;
            matters.extend(self.handed(now).await?);
            Ok(matters)
        })
    }

    fn overtaken<'a>(
        &'a self,
        matters: &'a [String],
    ) -> BoxFuture<'a, Result<BTreeSet<String>, WorkerError>> {
        Box::pin(async move {
            let linked = |id: &&String| {
                let hash = self.inlets.iter().find_map(|inlet| {
                    id.strip_prefix("link-")?
                        .strip_prefix(inlet.from.as_str())?
                        .strip_prefix('-')
                });
                hash.is_some_and(|hash| hash.len() == 16)
            };
            let mut gone = self.own.overtaken(matters).await?;
            if matters.iter().any(|id| linked(&id)) {
                let holds = self.handed(At(u64::MAX)).await?;
                let past = matters.iter().filter(linked);
                let past = past.filter(|id| !holds.iter().any(|matter| matter.id == **id));
                gone.extend(past.cloned());
            }
            Ok(gone)
        })
    }
}
