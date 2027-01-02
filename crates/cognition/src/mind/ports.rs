// SPDX-License-Identifier: AGPL-3.0-only
//! What the mind needs from outside, apart from the outlets. Nothing here is a source of truth: a `View` can be dropped
//! and filled again from the journal and the commit seat.
use super::claim::{Claim, Moment, Quote, Ref, Span, Verdict};
use psys_outlets::{BoxFuture, Cancel, Owner, commit::Unsure};
pub use psys_outlets::{Embed, PortError, Rerank, Use};

/// An original line. It can be found even when no claim was drawn from it.
#[derive(Clone, Debug, PartialEq)]
pub struct Said {
    pub source: Ref,
    /// Host-confirmed lineage. Absence means unknown origin.
    pub of: Option<psys_outlets::past::Of>,
    pub session: String,
    /// Place within the session, for reading what stood before and after.
    pub place: u64,
    pub speaker: String,
    /// The host confirmed that the owner said this. Never infer it from `speaker`.
    pub person: bool,
    /// The host confirmed that somebody else said this, neither the owner nor
    /// the agent. Their label can still be the name of either. Lines stored
    /// before this was kept have `false`.
    pub other: bool,
    pub at: Moment,
    /// Minutes east of UTC when the line was spoken, if recorded.
    pub utc_offset_min: Option<i32>,
    pub text: String,
}

/// What the speaker of a tool result starts with. The name of the tool and how
/// it ended follow.
pub(crate) const ACTION: &str = "tool:";
/// The tool name of a shell command that only looked something up.
pub(crate) const SHELL_LOOKUP: &str = "shell lookup";

/// Whether a speaker, or the holder of a statement drawn from its words, is a
/// tool that only shows what is already stored: a search, a listing, a file or
/// an earlier part of this conversation. What mattered in it is in what was
/// said and done next.
pub(crate) fn lookup(speaker: &str) -> bool {
    const LOOKUPS: [&str; 8] = [
        "engine_status",
        "find",
        "glob",
        "grep",
        "look_back",
        "ls",
        "read",
        SHELL_LOOKUP,
    ];
    ran(speaker, &LOOKUPS)
}

/// Whether a speaker is one of these tools.
fn ran(speaker: &str, tools: &[&str]) -> bool {
    let named = speaker.strip_prefix(ACTION);
    let tool = named.and_then(|rest| rest.rsplit_once(':'));
    tool.is_some_and(|(tool, _)| tools.iter().any(|name| tool.eq_ignore_ascii_case(name)))
}

impl Said {
    /// Whether these are the own words of the agent with this name. Another
    /// participant can have the same name.
    #[must_use]
    pub fn by_agent(&self, agent: &str) -> bool {
        !self.person && !self.other && self.speaker == agent
    }

    /// Whether a tool printed this. The person's own words never count.
    #[must_use]
    pub fn action(&self) -> bool {
        !self.person && self.speaker.starts_with(ACTION)
    }

    /// Whether a tool only looked this up. See [`lookup`].
    #[must_use]
    pub fn lookup(&self) -> bool {
        !self.person && lookup(&self.speaker)
    }

    /// Whether a tool showed what is in files, which is how a cause is found. A
    /// listing, a status or an earlier part of the conversation is no inquiry.
    pub(crate) fn inspection(&self) -> bool {
        !self.person && ran(&self.speaker, &["grep", "read", SHELL_LOOKUP])
    }

    /// Resolve a locally computed passage or a legacy quote only against
    /// the cited revision. A missing or blank original supplies no evidence.
    pub(crate) fn passage(&self, quote: &Quote) -> Option<&str> {
        if quote.line != self.source {
            return None;
        }
        self.text
            .get(quote.start as usize..quote.end as usize)
            .filter(|s| !s.trim().is_empty())
    }

    /// A line also cited by a restricted claim can support a visible claim
    /// only at the bytes the latter actually quotes. Keep UTF-8 offsets stable.
    pub fn quoted(mut self, quotes: &[Quote]) -> Option<Self> {
        let mut bytes = vec![b' '; self.text.len()];
        let mut any = false;
        for q in quotes {
            let range = q.start as usize..q.end as usize;
            if q.line == self.source
                && !range.is_empty()
                && let Some(part) = self.text.get(range.clone())
            {
                bytes[range].copy_from_slice(part.as_bytes());
                any = true;
            }
        }
        if !any {
            return None;
        }
        self.text = String::from_utf8(bytes).ok()?;
        Some(self)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Mark {
    /// The last committed record that is in the view.
    pub record: u64,
    /// The last withdrawal that is in the view.
    pub withdrawal: u64,
}

/// `View::apply` returns this exact `Unsure` message when a writer fell behind.
/// Read both cursors again before building another batch.
pub const STALE_MARK: &str = "stale recall view mark";

impl Mark {
    /// Compare under the owner's write lock. An equal mark is an idempotent replay.
    pub fn advances(self, current: Self) -> Result<bool, Unsure> {
        if self.record < current.record || self.withdrawal < current.withdrawal {
            return Err(Unsure(STALE_MARK.into()));
        }
        Ok(self != current)
    }
}

/// What came after a mark, for one owner. The vectors stand in the order of `said` and `claims`.
#[derive(Clone, Debug, Default)]
pub struct Batch {
    pub said: Vec<(Said, Vec<f32>)>,
    pub claims: Vec<(u64, Claim, Vec<f32>)>,
    pub verdicts: Vec<(u64, Verdict)>,
    pub fallen: Vec<Ref>,
    pub upto: Mark,
}

pub type PeerRows = Vec<(u64, super::engine::peer::PeerEntry)>;

/// Membership of the changed stretches, including unchanged lines. The
/// journal can advance independently of both seat cursors.
#[derive(Default)]
pub struct JournalDelta {
    /// Kept outside the search index, under the same withdrawal and replay lock.
    pub peers: PeerRows,
    pub expected: Mark,
    pub revisions: std::collections::HashMap<String, u64>,
    pub origins: std::collections::HashMap<Ref, Ref>,
}

impl JournalDelta {
    pub fn include(&mut self, stretch: Ref, lines: &[Ref]) {
        self.revisions.insert(stretch.id.clone(), stretch.revision);
        self.origins
            .extend(lines.iter().map(|line| (line.clone(), stretch.clone())));
    }

    /// Recheck both writer orders under the projection lock. A delayed batch
    /// must not reintroduce an old line, even if its replacement has a new ID.
    pub fn superseded(&self, line: &Ref, stretch: &Ref) -> Result<bool, Unsure> {
        let Some(&revision) = self.revisions.get(&stretch.id) else {
            return Ok(false);
        };
        if revision < stretch.revision {
            return Err(Unsure("journal behind view".into()));
        }
        Ok(revision > stretch.revision && !self.origins.contains_key(line))
    }
}

impl Batch {
    /// Both projections check cursors and journal membership under their write lock.
    pub fn can_apply(&self, current: Mark, journal: Option<&JournalDelta>) -> Result<bool, Unsure> {
        let Some(delta) = journal else {
            return self.upto.advances(current);
        };
        // Journal followers can retry a stale expectation through their boolean result.
        if delta.expected != current
            || self.upto.record < current.record
            || self.upto.withdrawal < current.withdrawal
        {
            return Ok(false);
        }
        if self
            .said
            .iter()
            .any(|(line, _)| !delta.origins.contains_key(&line.source))
            || (self.upto == current
                && !(self.claims.is_empty() && self.verdicts.is_empty() && self.fallen.is_empty()))
        {
            return Err(Unsure("invalid journal batch".into()));
        }
        Ok(true)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Item {
    Claim(u64),
    Said(Ref),
}

/// Better first. The score is only comparable within one answer of one path.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub item: Item,
    pub score: f32,
}

/// Select a document along its recorded replacement chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edition {
    Latest,
    Approved,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Scope {
    /// Only what was known by then. `None` is now.
    pub known_by: Option<Moment>,
    /// Only what held or was said within it.
    pub within: Option<Span>,
    /// Also claims that were replaced. The answer to "what did we think before".
    pub replaced: bool,
    /// Restrict all paths to a specific edition, including its own citations only.
    /// Overrides `replaced`. Untagged statements cannot establish a revision.
    pub edition: Option<Edition>,
    /// Take each claim as stated. No verdict hides it or ends it early, and
    /// `replaced` and `edition` do not apply. An undated claim that a verdict
    /// ends could have held at any time before, so it counts as always held.
    /// For a caller that decides which verdicts count, such as a workspace.
    pub stated: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Kept {
    pub seq: u64,
    pub claim: Claim,
    /// The claim that replaced this one, by a standing verdict or by its own `replaces`.
    pub replaced_by: Option<u64>,
    /// Claims that a standing verdict calls undecided against this one. Never guessed from likeness.
    pub undecided: Vec<u64>,
    /// Claims that say the same again.
    pub repeats: Vec<u64>,
}

impl Kept {
    /// Whether this was drawn from what a tool merely looked up. The holder of
    /// an extracted statement is always the speaker of its line.
    #[must_use]
    pub fn looked_up(&self) -> bool {
        self.claim.derived_from.is_empty() && lookup(&self.claim.holder)
    }
}

/// A snapshot must include both cursors. Withdrawals apply even before `known_by`.
#[derive(Clone, Copy, Debug)]
pub struct Inspection {
    /// False selects real claims only, true selects invented claims only.
    /// Withdrawal previews always include both.
    pub fiction: bool,
    pub minimum: Mark,
    pub known_by: Option<Moment>,
    pub limit: usize,
}

impl Inspection {
    pub fn check(self, mark: Mark) -> Result<(), Unsure> {
        if mark.record < self.minimum.record || mark.withdrawal < self.minimum.withdrawal {
            return Err(Unsure("view behind required mark".into()));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Walk<'a> {
    /// Undirected current facts, excluding the start.
    Near(&'a str),
    /// Only the destination, if reachable.
    Path(&'a str, &'a str),
    /// Incoming facts for (container, predicate), including historical intervals.
    Inside(&'a str, &'a str),
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Impact {
    /// All affected claim records, including derived ones.
    pub fall: Vec<u64>,
    /// Subset with surviving support. Regeneration may produce different content.
    pub redraw: Vec<u64>,
}

pub type Difference = (String, String, String);
type InspectionReply<'a, T> = BoxFuture<'a, Result<T, Unsure>>;

fn unavailable<'a, T>() -> InspectionReply<'a, T> {
    Box::pin(async { Err(Unsure("inspection unavailable on this view".into())) })
}

#[must_use]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmbeddingSpace {
    Compatible,
    RebuildRequired,
}

/// Identity, session and optional stretch. Older indexes stored only the session.
pub type IndexedLine = (Ref, String, Option<Ref>);

/// Read model over claims and lines. Every call stays within one owner. What has fallen is never returned.
pub trait View: Send + Sync {
    /// Bind an owner's empty vector space or verify its identity before embedding.
    /// RebuildRequired permits text indexing only. Storage failures return Err.
    fn bind_embedding<'a>(
        &'a self,
        _owner: &'a Owner,
        _name: &'a str,
        _dims: usize,
    ) -> BoxFuture<'a, Result<EmbeddingSpace, Unsure>> {
        Box::pin(async { Err(Unsure("read only".into())) })
    }
    /// Unwithdrawn items without vectors, in stable backend order. Resume strictly
    /// after the last returned key even if it has since been filled or removed.
    fn missing<'a>(
        &'a self,
        _owner: &'a Owner,
        _after: Option<&'a Item>,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Item>, Unsure>> {
        Box::pin(async { Err(Unsure("missing vector lookup unavailable".into())) })
    }
    /// Minimum distances in entity order. Inside uses positive-length paths.
    fn walk<'a>(
        &'a self,
        _owner: &'a Owner,
        _walk: Walk<'a>,
        _at: Moment,
        _steps: u8,
        _read: Inspection,
    ) -> InspectionReply<'a, Vec<(String, u8)>> {
        unavailable()
    }
    /// Simulate withdrawal of all revisions. Fail if the complete impact exceeds the limit.
    /// Ignores `Inspection::fiction`: withdrawal reaches every dependent claim.
    fn preview<'a>(
        &'a self,
        _owner: &'a Owner,
        _source: &'a Ref,
        _read: Inspection,
    ) -> InspectionReply<'a, Impact> {
        unavailable()
    }
    /// Distinct (first holder, second holder, predicate) with differing live readings.
    fn differences<'a>(
        &'a self,
        _owner: &'a Owner,
        _subject: &'a str,
        _read: Inspection,
    ) -> InspectionReply<'a, Vec<Difference>> {
        unavailable()
    }
    /// Inferred pairs of live facts, independent of explicit undecided verdicts.
    fn overlaps<'a>(
        &'a self,
        _owner: &'a Owner,
        _single: &'a [&'a str],
        _read: Inspection,
    ) -> InspectionReply<'a, Vec<(u64, u64)>> {
        unavailable()
    }
    /// Live claims by descending distinct seed count, including seeds, then ascending sequence.
    fn shared<'a>(
        &'a self,
        _owner: &'a Owner,
        _seeds: &'a [u64],
        _read: Inspection,
    ) -> InspectionReply<'a, Vec<(u64, usize)>> {
        unavailable()
    }
    fn mark<'a>(&'a self, owner: &'a Owner) -> BoxFuture<'a, Result<Mark, Unsure>>;
    /// Raw projection for the trusted engine only. None uses the seat directly.
    /// Always revalidate against the seat and source scope before delivery.
    fn peer_entries<'a>(
        &'a self,
        _owner: &'a Owner,
        _target: &'a str,
    ) -> BoxFuture<'a, Result<Option<PeerRows>, Unsure>> {
        Box::pin(async { Ok(None) })
    }
    /// Identities only, for reconciling a persisted view with Past on restart.
    fn indexed_lines<'a>(
        &'a self,
        _owner: &'a Owner,
    ) -> BoxFuture<'a, Result<Vec<IndexedLine>, Unsure>> {
        Box::pin(async { Err(Unsure("journal inventory unavailable".into())) })
    }
    /// Store one stretch identity per original in the same transaction as the
    /// lines. Equal marks permit a lines-only supplement. Retry on a moved mark.
    fn apply_journal<'a>(
        &'a self,
        _owner: &'a Owner,
        _batch: &'a Batch,
        _delta: &'a JournalDelta,
    ) -> BoxFuture<'a, Result<bool, Unsure>> {
        Box::pin(async { Err(Unsure("journal indexing unavailable".into())) })
    }
    /// Check the exact sources selected for publication in the shared projection.
    fn has_retired<'a>(
        &'a self,
        _owner: &'a Owner,
        _sources: &'a [Ref],
    ) -> BoxFuture<'a, Result<bool, Unsure>> {
        Box::pin(async { Err(Unsure("retirement check unavailable".into())) })
    }
    /// Record identities hidden by journal edits even if the seat still lists them.
    fn retired_records<'a>(&'a self, _owner: &'a Owner) -> BoxFuture<'a, Result<Vec<u64>, Unsure>> {
        Box::pin(async { Ok(vec![]) })
    }
    /// Retire these exact revisions and every dependent record under the apply lock.
    /// Leave other revisions eligible. False means the mark changed; resync first.
    fn retire<'a>(
        &'a self,
        _owner: &'a Owner,
        _expected: Mark,
        _sources: &'a [Ref],
    ) -> BoxFuture<'a, Result<bool, Unsure>> {
        Box::pin(async { Err(Unsure("read only".into())) })
    }
    /// Apply the batch and its mark atomically. Equal marks succeed without writes.
    /// If either cursor regresses, change nothing and return `Unsure` with [`STALE_MARK`].
    fn apply<'a>(&'a self, owner: &'a Owner, batch: &'a Batch)
    -> BoxFuture<'a, Result<(), Unsure>>;
    /// Under the apply lock, add unseen lines and fill missing vectors without advancing the mark.
    /// False means the mark changed: resync before retrying. Read-only views reject writes.
    fn supplement<'a>(
        &'a self,
        _owner: &'a Owner,
        _expected: Mark,
        _lines: &'a [Said],
        _vectors: &'a [(Item, Vec<f32>)],
    ) -> BoxFuture<'a, Result<bool, Unsure>> {
        Box::pin(async { Err(Unsure("read only".into())) })
    }
    /// Bind the owner's shadow index, or verify its model. The shadow holds a
    /// second vector per item, of a model that runs on this computer, and serves
    /// only while the main model gives no answer. Its model and its gaps are
    /// tracked apart from those of the main index. `RebuildRequired` means that
    /// it cannot serve this model, also for a view that has no shadow.
    fn bind_shadow<'a>(
        &'a self,
        _owner: &'a Owner,
        _name: &'a str,
        _dims: usize,
    ) -> BoxFuture<'a, Result<EmbeddingSpace, Unsure>> {
        Box::pin(async { Ok(EmbeddingSpace::RebuildRequired) })
    }
    /// Like [`View::missing`], for the shadow index.
    fn missing_shadow<'a>(
        &'a self,
        _owner: &'a Owner,
        _after: Option<&'a Item>,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Item>, Unsure>> {
        Box::pin(async { Err(Unsure("no shadow index".into())) })
    }
    /// Fill missing shadow vectors under the apply lock. What has fallen stays
    /// out. False means the mark changed: resync before retrying.
    fn fill_shadow<'a>(
        &'a self,
        _owner: &'a Owner,
        _expected: Mark,
        _vectors: &'a [(Item, Vec<f32>)],
    ) -> BoxFuture<'a, Result<bool, Unsure>> {
        Box::pin(async { Err(Unsure("no shadow index".into())) })
    }
    /// Forget everything derived for this owner. The next `apply` starts from zero.
    fn clear<'a>(&'a self, owner: &'a Owner) -> BoxFuture<'a, Result<(), Unsure>>;

    fn by_meaning<'a>(
        &'a self,
        owner: &'a Owner,
        vector: &'a [f32],
        scope: Scope,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Hit>, Unsure>>;
    /// Like [`View::by_meaning`], with a question vector of the shadow's model.
    /// Scores of the two indexes are never comparable.
    fn by_shadow<'a>(
        &'a self,
        _owner: &'a Owner,
        _vector: &'a [f32],
        _scope: Scope,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Hit>, Unsure>> {
        Box::pin(async { Err(Unsure("no shadow index".into())) })
    }
    fn by_words<'a>(
        &'a self,
        owner: &'a Owner,
        query: &'a str,
        scope: Scope,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Hit>, Unsure>>;
    /// Claims that share people, things or evidence with the seeds, or stand one relation away.
    fn by_links<'a>(
        &'a self,
        owner: &'a Owner,
        seeds: &'a [Item],
        names: &'a [String],
        scope: Scope,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Hit>, Unsure>>;
    /// Nearest in time to the span first. Entries inside it score 1 and only
    /// they do. They all tie, so a small limit keeps an arbitrary few of them.
    /// Search `Scope::within` the span to find the ones that matter.
    fn by_time<'a>(
        &'a self,
        owner: &'a Owner,
        span: Span,
        scope: Scope,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Hit>, Unsure>>;

    fn claims<'a>(
        &'a self,
        owner: &'a Owner,
        seqs: &'a [u64],
    ) -> BoxFuture<'a, Result<Vec<Kept>, Unsure>> {
        self.claims_at(owner, seqs, None)
    }
    /// Claims and standing links known by the inclusive cutoff, or now for None.
    /// Withdrawals apply at every cutoff. Return each requested row once, in request order.
    fn claims_at<'a>(
        &'a self,
        owner: &'a Owner,
        seqs: &'a [u64],
        known_by: Option<Moment>,
    ) -> BoxFuture<'a, Result<Vec<Kept>, Unsure>>;
    /// Expand recall evidence without crossing a holder or a restricted parent.
    /// Raw history remains available to the journal and inspection APIs.
    fn recallable_at<'a>(
        &'a self,
        owner: &'a Owner,
        seqs: &'a [u64],
        known_by: Option<Moment>,
    ) -> BoxFuture<'a, Result<Vec<Kept>, Unsure>>;
    /// Standing verdicts that touch any of these claims, each once, by record number. Reason, boundary and time are here.
    fn verdicts<'a>(
        &'a self,
        owner: &'a Owner,
        seqs: &'a [u64],
    ) -> BoxFuture<'a, Result<Vec<(u64, Verdict)>, Unsure>>;
    /// The lines themselves, each with `around` lines before and after from the same session, in order, once each.
    fn lines<'a>(
        &'a self,
        owner: &'a Owner,
        of: &'a [Ref],
        around: usize,
    ) -> BoxFuture<'a, Result<Vec<Said>, Unsure>>;
    /// Earlier and later versions of one claim, oldest first.
    fn versions<'a>(
        &'a self,
        owner: &'a Owner,
        seq: u64,
    ) -> BoxFuture<'a, Result<Vec<Kept>, Unsure>>;
}

/// Scores how well each text answers the question. Optional: without it the fused order stands.
pub trait Judge: Send + Sync {
    /// The model that answers, if it is one and can be named.
    fn name(&self) -> Option<&str> {
        None
    }

    fn score<'a>(
        &'a self,
        question: &'a str,
        texts: &'a [String],
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<f32>, PortError>>;

    /// Bound reranking to the highest ranked candidates that fit this call.
    fn candidate_limit(&self) -> usize {
        usize::MAX
    }

    /// Whether this model can compare these texts with the question. Scores of a
    /// model that does not know their language are worse than none, so without
    /// it the fused order stands.
    fn reads(&self, _question: &str, _passages: &[super::recall::Passage]) -> bool {
        true
    }

    /// The score at or below which a text has nothing to do with the question.
    /// `None` if nobody knows.
    fn floor(&self) -> Option<f32> {
        None
    }

    /// Legacy judges receive the question and texts only. Scoped judges can verify
    /// the authenticated query before any recalled text leaves the engine, and
    /// compare an extraction with the words it cites. Recheck `sources` for
    /// withdrawal before every request that carries these passages. An answer may
    /// cover only the first passages. The others then keep their place behind them.
    fn score_recall<'a>(
        &'a self,
        query: &'a super::recall::Query<'_>,
        passages: &'a [super::recall::Passage],
        _sources: &'a [psys_outlets::outlets::SourceRef],
    ) -> BoxFuture<'a, Result<Vec<super::recall::RecallScore>, PortError>> {
        Box::pin(async move {
            let texts: Vec<_> = passages.iter().map(|p| p.text.clone()).collect();
            Ok(self
                .score(query.question, &texts, &query.cancel)
                .await?
                .into_iter()
                .map(|score| super::recall::RecallScore {
                    score: Some(score),
                    floor: self.floor(),
                    advice: None,
                    irrelevant: false,
                })
                .collect())
        })
    }
}

/// Lets any reranking model score recalled text. The scores only order the
/// texts of one call.
pub struct RankJudge(pub std::sync::Arc<dyn Rerank>);

impl Judge for RankJudge {
    fn name(&self) -> Option<&str> {
        Some(self.0.name())
    }

    fn score<'a>(
        &'a self,
        question: &'a str,
        texts: &'a [String],
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<f32>, PortError>> {
        Box::pin(async move {
            let ranking = self.0.rerank(question, texts, None, cancel).await?;
            let mut scores = vec![None; texts.len()];
            for place in ranking {
                if let Some(score) = scores.get_mut(place.index) {
                    *score = Some(place.score);
                }
            }
            let scores: Option<Vec<_>> = scores.into_iter().collect();
            scores.ok_or_else(|| PortError("The ranking misses a text".into()))
        })
    }

    fn candidate_limit(&self) -> usize {
        self.0.cap()
    }

    fn reads(&self, question: &str, passages: &[super::recall::Passage]) -> bool {
        let texts: Vec<_> = passages.iter().map(|p| p.text.clone()).collect();
        self.0.reads(question, &texts)
    }

    fn floor(&self) -> Option<f32> {
        self.0.floor()
    }
}
