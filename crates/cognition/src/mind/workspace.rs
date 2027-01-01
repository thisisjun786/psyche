// SPDX-License-Identifier: AGPL-3.0-only
//! Two layers of one owner's memory. What the person told about themselves
//! follows them everywhere. Everything else stays in the workspace where it
//! was said.
//!
//! The host names the workspace of an original line. Nothing is copied and no
//! second store exists, so withdrawing a line removes it from both layers.
//! An unknown origin and an unlabeled statement stay hidden elsewhere.
//!
//! The same filter leaves out messages that hold a rule the person withdrew,
//! in every workspace, with everything drawn from them.
use super::{
    claim::{Kind, Layer, Moment, Quote, Ref, RevisionState, Span, Standing, Verdict, Why},
    ports::{Batch, Edition, Hit, Item, Kept, Mark, PeerRows, Said, Scope, View},
    recall::{Interval, sequence},
};
use psys_outlets::{BoxFuture, Owner, commit::Unsure, outlets::SourceRef, past::Of};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    io,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

/// Canonical identity of one workspace. Two are the same only if their
/// identities are byte-identical.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Workspace(String);

impl Workspace {
    /// The folder with every link resolved. A subfolder is another workspace.
    pub fn folder(path: &Path) -> io::Result<Self> {
        path.canonicalize()?
            .into_os_string()
            .into_string()
            .ok()
            .and_then(Self::from_id)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "folder must be UTF-8"))
    }

    /// An identity the host already made canonical, such as a recorded folder
    /// or a repository key. A blank one names nothing.
    pub fn from_id(id: impl Into<String>) -> Option<Self> {
        let id = id.into();
        (!id.trim().is_empty()).then_some(Self(id))
    }

    pub fn id(&self) -> &str {
        &self.0
    }
}

/// Supplied by the host from its own records, never from model output.
pub trait Workspaces: Send + Sync {
    /// Where each original line was said, by line identity and in the same
    /// order. `None` is an unknown origin, which no workspace may read.
    fn of<'a>(
        &'a self,
        owner: &'a Owner,
        lines: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<Option<Workspace>>, Unsure>>;
}

/// The workspace that asks, and how to tell where a line came from.
#[derive(Clone)]
pub struct WorkspaceScope {
    here: Workspace,
    origins: Arc<dyn Workspaces>,
}

impl WorkspaceScope {
    pub fn new(here: Workspace, origins: Arc<dyn Workspaces>) -> Self {
        Self { here, origins }
    }

    /// No workspace at all, so only the personal layer is readable. For a reader that
    /// carries what it learns from one workspace to the next.
    pub fn nowhere() -> Self {
        struct Unknown;
        impl Workspaces for Unknown {
            fn of<'a>(
                &'a self,
                _: &'a Owner,
                lines: &'a [String],
            ) -> BoxFuture<'a, Result<Vec<Option<Workspace>>, Unsure>> {
                Box::pin(async { Ok(vec![None; lines.len()]) })
            }
        }
        Self::new(Workspace("nowhere".into()), Arc::new(Unknown))
    }

    pub fn here(&self) -> &Workspace {
        &self.here
    }

    /// Those of the lines that were said in this workspace.
    pub(crate) async fn local(
        &self,
        owner: &Owner,
        lines: BTreeSet<String>,
    ) -> Result<HashSet<String>, Unsure> {
        if lines.is_empty() {
            return Ok(HashSet::new());
        }
        let lines: Vec<_> = lines.into_iter().collect();
        let origins = self.origins.of(owner, &lines).await?;
        if origins.len() != lines.len() {
            return Err(Unsure("incomplete workspace origins".into()));
        }
        Ok(lines
            .into_iter()
            .zip(origins)
            .filter(|(_, origin)| origin.as_ref() == Some(&self.here))
            .map(|(line, _)| line)
            .collect())
    }

    /// Limit one recall to this workspace and the personal layer.
    pub(crate) fn view(&self, base: Arc<dyn View>) -> Arc<Scoped> {
        Scoped::new(base, Some(self.clone()), None)
    }
}

/// Whether this message holds a rule that the person withdrew.
pub(crate) type Withdrawn = dyn Fn(&SourceRef) -> bool + Send + Sync;

/// Answers are stable while the view serves one recall.
#[derive(Default)]
struct Seen {
    lines: HashMap<String, bool>,
    /// Lines of withdrawn rules, which no layer makes readable.
    withdrawn: HashSet<String>,
    /// The evidence of each readable claim or verdict, or nothing for a
    /// hidden one.
    claims: HashMap<u64, Option<Vec<Quote>>>,
    /// The literal words of personal statements said elsewhere. The rest of
    /// such a line belongs to the other workspace.
    excerpts: HashMap<Ref, Vec<(Quote, String)>>,
}

pub(crate) struct Scoped {
    base: Arc<dyn View>,
    /// `None` reads every workspace.
    scope: Option<WorkspaceScope>,
    withdrawn: Option<Arc<Withdrawn>>,
    seen: Mutex<Seen>,
}

struct Successor {
    old: u64,
    new: u64,
    why: Why,
    /// Where the old one ends, for `Changed` and `Ended`.
    end: Option<Moment>,
}

type Reply<'a, T> = BoxFuture<'a, Result<T, Unsure>>;

impl Scoped {
    pub(crate) fn new(
        base: Arc<dyn View>,
        scope: Option<WorkspaceScope>,
        withdrawn: Option<Arc<Withdrawn>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            base,
            scope,
            withdrawn,
            seen: Mutex::default(),
        })
    }

    fn withdrew(&self, line: &SourceRef) -> bool {
        self.withdrawn.as_ref().is_some_and(|rule| rule(line))
    }

    fn seen(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn locate(
        &self,
        owner: &Owner,
        lines: impl IntoIterator<Item = &Ref>,
    ) -> Result<(), Unsure> {
        let unknown: BTreeSet<_> = {
            let mut seen = self.seen();
            let mut unknown = BTreeSet::new();
            for line in lines {
                if self.withdrew(&line.into()) {
                    seen.withdrawn.insert(line.id.clone());
                    seen.lines.insert(line.id.clone(), false);
                } else if !seen.lines.contains_key(&line.id) {
                    unknown.insert(line.id.clone());
                }
            }
            unknown
        };
        let local = match &self.scope {
            Some(scope) => scope.local(owner, unknown.clone()).await?,
            None => unknown.iter().cloned().collect(),
        };
        let mut seen = self.seen();
        for line in unknown {
            let here = local.contains(&line);
            seen.lines.insert(line, here);
        }
        Ok(())
    }

    /// The claims this workspace may read. A direct statement needs all of
    /// its lines here or the personal layer, and none that holds a withdrawn
    /// rule. Anything made from other claims needs every one of them, however
    /// it is labeled. A page also names the verdicts it reports, and those
    /// need both of their claims.
    pub(crate) async fn admit(
        &self,
        owner: &Owner,
        ids: impl IntoIterator<Item = u64>,
    ) -> Result<HashSet<u64>, Unsure> {
        let asked: Vec<_> = ids.into_iter().collect();
        let mut rows = HashMap::<u64, Kept>::new();
        let mut wanted: BTreeSet<_> = asked.iter().copied().collect();
        let mut order = BTreeSet::new();
        let mut verdicts = HashMap::<u64, [u64; 2]>::new();
        loop {
            {
                let seen = self.seen();
                wanted.retain(|id| !seen.claims.contains_key(id) && order.insert(*id));
            }
            if wanted.is_empty() {
                // What no claim answers to can be a verdict on one of them.
                let open = |id: &u64| !rows.contains_key(id) && !verdicts.contains_key(id);
                let open: HashSet<_> = order.iter().copied().filter(open).collect();
                if open.is_empty() || rows.is_empty() {
                    break;
                }
                // Parents answered earlier are not among the rows.
                let parents = rows.values().flat_map(|row| &row.claim.derived_from);
                let claims: BTreeSet<_> = (rows.keys().copied())
                    .chain(parents.filter_map(sequence))
                    .collect();
                let claims: Vec<_> = claims.into_iter().collect();
                for (id, verdict) in self.base.verdicts(owner, &claims).await? {
                    if open.contains(&id)
                        && let (Some(old), Some(new)) =
                            (sequence(&verdict.earlier), sequence(&verdict.later))
                    {
                        verdicts.insert(id, [old, new]);
                        wanted.extend([old, new]);
                    }
                }
                if wanted.is_empty() {
                    break;
                }
                continue;
            }
            let page: Vec<_> = std::mem::take(&mut wanted).into_iter().collect();
            for row in self.base.claims(owner, &page).await? {
                wanted.extend(row.claim.derived_from.iter().filter_map(sequence));
                rows.insert(row.seq, row);
            }
        }
        let lines = rows.values().flat_map(|row| &row.claim.evidence);
        self.locate(owner, lines.map(|quote| &quote.line)).await?;
        let mut seen = self.seen();
        // A claim or verdict always follows what it was made from.
        for id in order {
            if let Some(ends) = verdicts.get(&id) {
                let ends = ends.map(|end| seen.claims.get(&end).cloned().flatten());
                let evidence = ends.into_iter().collect::<Option<Vec<_>>>();
                seen.claims.insert(id, evidence.map(|all| all.concat()));
                continue;
            }
            // What this lookup could not identify, another one may.
            let Some(row) = rows.get(&id) else {
                continue;
            };
            let claim = &row.claim;
            let here = |quote: &Quote| seen.lines.get(&quote.line.id) == Some(&true);
            let direct = claim.derived_from.is_empty();
            let allowed = if direct {
                let gone = |quote: &Quote| seen.withdrawn.contains(&quote.line.id);
                !claim.evidence.iter().any(gone)
                    && (self.scope.is_none()
                        || claim.layer == Layer::Personal
                        || !claim.evidence.is_empty() && claim.evidence.iter().all(here))
            } else {
                let parents: Option<Vec<_>> = claim
                    .derived_from
                    .iter()
                    .map(|parent| seen.claims.get(&sequence(parent)?)?.as_ref())
                    .collect();
                parents.is_some_and(|parents| {
                    let cited = |quote: &Quote| parents.iter().any(|p| p.contains(quote));
                    claim.evidence.iter().all(|q| here(q) || cited(q))
                })
            };
            seen.claims
                .insert(id, allowed.then(|| claim.evidence.clone()));
            if allowed && direct && claim.layer == Layer::Personal {
                for quote in &claim.evidence {
                    let excerpt = (quote.clone(), claim.text.clone());
                    let known = seen.excerpts.entry(quote.line.clone()).or_default();
                    if !known.contains(&excerpt) {
                        known.push(excerpt);
                    }
                }
            }
        }
        Ok(asked
            .into_iter()
            .filter(|id| matches!(seen.claims.get(id), Some(Some(_))))
            .collect())
    }

    async fn hits(&self, owner: &Owner, mut hits: Vec<Hit>) -> Result<Vec<Hit>, Unsure> {
        let claims = hits.iter().filter_map(|hit| match hit.item {
            Item::Claim(id) => Some(id),
            Item::Said(_) => None,
        });
        let claims = self.admit(owner, claims).await?;
        let lines = hits.iter().filter_map(|hit| match &hit.item {
            Item::Said(line) => Some(line),
            Item::Claim(_) => None,
        });
        self.locate(owner, lines).await?;
        let seen = self.seen();
        hits.retain(|hit| match &hit.item {
            Item::Claim(id) => claims.contains(id),
            Item::Said(line) => seen.lines.get(&line.id) == Some(&true),
        });
        Ok(hits)
    }

    /// Everything that replaced one of these claims, readable here or not. A
    /// reading or a page names its predecessor itself, without a verdict.
    async fn successors(
        &self,
        owner: &Owner,
        ids: &[u64],
        known_by: Option<Moment>,
    ) -> Result<Vec<Successor>, Unsure> {
        let known = |at: Moment| known_by.is_none_or(|cut| at <= cut);
        let mut found = Vec::new();
        for (_, verdict) in self.base.verdicts(owner, ids).await? {
            if let Standing::Replaces(why) = verdict.standing
                && known(verdict.learned_at)
                && let (Some(old), Some(new)) =
                    (sequence(&verdict.earlier), sequence(&verdict.later))
                && ids.contains(&old)
            {
                let end = verdict.boundary;
                found.push(Successor { old, new, why, end });
            }
        }
        for row in self.base.claims_at(owner, ids, known_by).await? {
            if row.replaced_by.is_none() || !matches!(row.claim.kind, Kind::Reading | Kind::Page) {
                continue;
            }
            for next in self.base.versions(owner, row.seq).await? {
                if let Some(link) = &next.claim.replaces
                    && sequence(&link.claim) == Some(row.seq)
                    && known(next.claim.learned_at)
                {
                    found.push(Successor {
                        old: row.seq,
                        new: next.seq,
                        why: link.why,
                        end: next.claim.held.from,
                    });
                }
            }
        }
        Ok(found)
    }

    async fn readable(
        &self,
        owner: &Owner,
        ids: &[u64],
        known_by: Option<Moment>,
    ) -> Result<Vec<Successor>, Unsure> {
        let mut found = self.successors(owner, ids, known_by).await?;
        let allowed = self.admit(owner, found.iter().map(|s| s.new)).await?;
        found.retain(|s| allowed.contains(&s.new));
        Ok(found)
    }

    /// Whether the last approval is `id`, by the approvals readable here. The
    /// chain may run through edits that are not.
    async fn approved(
        &self,
        owner: &Owner,
        id: u64,
        known_by: Option<Moment>,
    ) -> Result<bool, Unsure> {
        let mut seen = HashSet::from([id]);
        let mut pending = vec![id];
        while !pending.is_empty() {
            let mut retracts = HashSet::new();
            let mut next = Vec::new();
            for Successor { old, new, why, .. } in
                self.successors(owner, &pending, known_by).await?
            {
                if old == id && matches!(why, Why::Corrected | Why::Ended) {
                    retracts.insert(new);
                }
                if seen.insert(new) {
                    next.push(new);
                }
            }
            let rows = self.claims_at(owner, &next, known_by).await?;
            if rows.iter().any(|row| {
                row.claim.revision_state == Some(RevisionState::Approved)
                    || retracts.contains(&row.seq)
            }) {
                return Ok(false);
            }
            pending = next;
        }
        Ok(true)
    }

    /// Apply `scope` to claims taken as stated, using only the decisions this
    /// workspace can read. With `near`, also rank by the resulting period.
    async fn settle(
        &self,
        owner: &Owner,
        hits: Vec<Hit>,
        scope: Scope,
        near: Option<Span>,
    ) -> Result<Vec<Hit>, Unsure> {
        let ids: Vec<_> = hits
            .iter()
            .filter_map(|hit| match hit.item {
                Item::Claim(id) => Some(id),
                Item::Said(_) => None,
            })
            .collect();
        let rows = self.claims_at(owner, &ids, scope.known_by).await?;
        let mut ends = HashMap::<u64, Moment>::new();
        for next in self.readable(owner, &ids, scope.known_by).await? {
            if matches!(next.why, Why::Changed | Why::Ended)
                && let Some(end) = next.end
            {
                let first = ends.entry(next.old).or_insert(end);
                *first = end.min(*first);
            }
        }
        let mut periods = HashMap::new();
        for row in rows {
            let claim = &row.claim;
            let mut held = claim.held;
            let fits = match scope.edition {
                None => scope.replaced || row.replaced_by.is_none(),
                Some(Edition::Latest) => {
                    claim.revision_state.is_some()
                        && row.replaced_by.is_none()
                        && row.undecided.is_empty()
                }
                Some(Edition::Approved) => {
                    claim.revision_state == Some(RevisionState::Approved)
                        && self.approved(owner, row.seq, scope.known_by).await?
                }
            };
            // An approved document keeps its own period.
            if scope.edition != Some(Edition::Approved)
                && let Some(&end) = ends.get(&row.seq)
            {
                held.to = Some(held.to.map_or(end, |old| old.min(end)));
            }
            let period = if held == Span::default() {
                Some(Interval::point(claim.said_at.unwrap_or(claim.learned_at)))
            } else {
                Interval::span(held)
            };
            let window = scope.within.map(Interval::span);
            if fits
                && let Some(period) = period
                && window.is_none_or(|w| w.is_some_and(|w| period.distance(w) == 0))
            {
                periods.insert(row.seq, period);
            }
        }
        let near = near.and_then(Interval::span);
        let mut settled: Vec<_> = hits
            .into_iter()
            .filter_map(|mut hit| {
                match &hit.item {
                    Item::Said(_) if scope.edition.is_some() => return None,
                    Item::Said(_) => {}
                    Item::Claim(id) => {
                        let period = periods.get(id)?;
                        if let Some(near) = near {
                            hit.score = period.closeness(near);
                        }
                    }
                }
                Some(hit)
            })
            .collect();
        if near.is_some() {
            settled.sort_by(|a, b| (b.score.total_cmp(&a.score)).then_with(|| a.item.cmp(&b.item)));
        }
        Ok(settled)
    }

    /// Hidden matches must not use up the limit, or a busy project elsewhere
    /// would crowd out this one. Nor may a decision made there hide a claim
    /// or end it early, so the base offers claims as stated.
    async fn fill<'a>(
        &'a self,
        owner: &'a Owner,
        scope: Scope,
        limit: usize,
        near: Option<Span>,
        search: impl Fn(Scope, usize) -> Reply<'a, Vec<Hit>>,
    ) -> Result<Vec<Hit>, Unsure> {
        let settle = !scope.stated
            && (!scope.replaced
                || scope.edition.is_some()
                || scope.within.is_some()
                || near.is_some());
        let wide = Scope {
            stated: scope.stated || settle,
            ..scope
        };
        let mut ask = limit;
        loop {
            let found = search(wide, ask).await?;
            let last = found.len() < ask || ask == usize::MAX;
            // The base offers the widest period a claim can have. Nothing
            // further down can come closer than the last one offered.
            let bound = found.last().map(|hit| hit.score).filter(|_| near.is_some());
            let mut hits = self.hits(owner, found).await?;
            if settle {
                hits = self.settle(owner, hits, scope, near).await?;
            }
            let enough = hits.len() >= limit
                && bound.is_none_or(|b| limit == 0 || hits[limit - 1].score >= b);
            if last || enough {
                hits.truncate(limit);
                return Ok(hits);
            }
            ask = ask.saturating_mul(4);
        }
    }

    /// Drop hidden claims, and every trace of one from those that stay. A
    /// decision made elsewhere must not retire what holds here.
    async fn rows(
        &self,
        owner: &Owner,
        mut rows: Vec<Kept>,
        known_by: Option<Moment>,
    ) -> Result<Vec<Kept>, Unsure> {
        let allowed = self.admit(owner, rows.iter().map(|row| row.seq)).await?;
        rows.retain(|row| allowed.contains(&row.seq));
        let peers: Vec<_> = rows.iter().flat_map(related).collect();
        let peers = self.admit(owner, peers).await?;
        let retired: Vec<_> = rows
            .iter()
            .filter(|row| row.replaced_by.is_some_and(|id| !peers.contains(&id)))
            .map(|row| row.seq)
            .collect();
        // The view names one successor. Another one may be readable here.
        let mut successors = HashMap::<u64, u64>::new();
        if !retired.is_empty() {
            for Successor { old, new, .. } in self.readable(owner, &retired, known_by).await? {
                let first = successors.entry(old).or_insert(new);
                *first = new.min(*first);
            }
        }
        for row in &mut rows {
            if row.replaced_by.is_some_and(|id| !peers.contains(&id)) {
                row.replaced_by = successors.get(&row.seq).copied();
            }
            row.undecided.retain(|id| peers.contains(id));
            row.repeats.retain(|id| peers.contains(id));
            row.claim
                .replaces
                .take_if(|old| sequence(&old.claim).is_none_or(|id| !peers.contains(&id)));
        }
        Ok(rows)
    }
}

fn related(row: &Kept) -> impl Iterator<Item = u64> + '_ {
    row.replaced_by
        .into_iter()
        .chain(row.undecided.iter().copied())
        .chain(row.repeats.iter().copied())
        .chain(row.claim.replaces.iter().filter_map(|r| sequence(&r.claim)))
}

// Inspections of the whole ledger keep the default, which refuses.
impl View for Scoped {
    fn mark<'a>(&'a self, o: &'a Owner) -> Reply<'a, Mark> {
        self.base.mark(o)
    }
    fn peer_entries<'a>(&'a self, o: &'a Owner, target: &'a str) -> Reply<'a, Option<PeerRows>> {
        self.base.peer_entries(o, target)
    }
    fn has_retired<'a>(&'a self, o: &'a Owner, sources: &'a [Ref]) -> Reply<'a, bool> {
        self.base.has_retired(o, sources)
    }
    fn retired_records<'a>(&'a self, o: &'a Owner) -> Reply<'a, Vec<u64>> {
        self.base.retired_records(o)
    }
    fn apply<'a>(&'a self, _: &'a Owner, _: &'a Batch) -> Reply<'a, ()> {
        Box::pin(async { Err(Unsure("read only".into())) })
    }
    fn clear<'a>(&'a self, _: &'a Owner) -> Reply<'a, ()> {
        Box::pin(async { Err(Unsure("read only".into())) })
    }
    fn by_meaning<'a>(
        &'a self,
        o: &'a Owner,
        q: &'a [f32],
        s: Scope,
        l: usize,
    ) -> Reply<'a, Vec<Hit>> {
        Box::pin(self.fill(o, s, l, None, move |s, l| self.base.by_meaning(o, q, s, l)))
    }
    fn by_words<'a>(&'a self, o: &'a Owner, q: &'a str, s: Scope, l: usize) -> Reply<'a, Vec<Hit>> {
        Box::pin(self.fill(o, s, l, None, move |s, l| self.base.by_words(o, q, s, l)))
    }
    fn by_links<'a>(
        &'a self,
        o: &'a Owner,
        q: &'a [Item],
        n: &'a [String],
        s: Scope,
        l: usize,
    ) -> Reply<'a, Vec<Hit>> {
        Box::pin(self.fill(o, s, l, None, move |s, l| self.base.by_links(o, q, n, s, l)))
    }
    fn by_time<'a>(&'a self, o: &'a Owner, q: Span, s: Scope, l: usize) -> Reply<'a, Vec<Hit>> {
        Box::pin(self.fill(o, s, l, Some(q), move |s, l| self.base.by_time(o, q, s, l)))
    }
    fn claims_at<'a>(
        &'a self,
        o: &'a Owner,
        q: &'a [u64],
        known_by: Option<Moment>,
    ) -> Reply<'a, Vec<Kept>> {
        Box::pin(async move {
            let rows = self.base.claims_at(o, q, known_by).await?;
            self.rows(o, rows, known_by).await
        })
    }
    fn recallable_at<'a>(
        &'a self,
        o: &'a Owner,
        q: &'a [u64],
        known_by: Option<Moment>,
    ) -> Reply<'a, Vec<Kept>> {
        Box::pin(async move {
            let rows = self.base.recallable_at(o, q, known_by).await?;
            self.rows(o, rows, known_by).await
        })
    }
    fn versions<'a>(&'a self, o: &'a Owner, q: u64) -> Reply<'a, Vec<Kept>> {
        Box::pin(async move {
            let rows = self.base.versions(o, q).await?;
            self.rows(o, rows, None).await
        })
    }
    fn verdicts<'a>(&'a self, o: &'a Owner, q: &'a [u64]) -> Reply<'a, Vec<(u64, Verdict)>> {
        Box::pin(async move {
            let mut found = self.base.verdicts(o, q).await?;
            let ends = |v: &Verdict| [sequence(&v.earlier), sequence(&v.later)];
            let ids: Vec<_> = found.iter().flat_map(|(_, v)| ends(v)).flatten().collect();
            let allowed = self.admit(o, ids).await?;
            found.retain(|(_, v)| {
                ends(v)
                    .iter()
                    .all(|id| id.is_some_and(|id| allowed.contains(&id)))
            });
            Ok(found)
        })
    }
    /// Lines from elsewhere appear only as the literal words of a personal
    /// statement already read through this view, and without neighbors. A
    /// copy of a withdrawn rule is the same words under another identity.
    fn lines<'a>(&'a self, o: &'a Owner, q: &'a [Ref], around: usize) -> Reply<'a, Vec<Said>> {
        Box::pin(async move {
            self.locate(o, q).await?;
            let (here, away): (Vec<_>, Vec<_>) = {
                let seen = self.seen();
                q.iter()
                    .cloned()
                    .partition(|line| seen.lines.get(&line.id) == Some(&true))
            };
            let mut found = if here.is_empty() {
                vec![]
            } else {
                self.base.lines(o, &here, around).await?
            };
            let copied = |line: &Said| match &line.of {
                Some(Of::Copy(source) | Of::Relay(source)) => self.withdrew(source),
                None => false,
            };
            self.locate(o, found.iter().map(|line| &line.source))
                .await?;
            let excerpts: HashMap<_, _> = {
                let seen = self.seen();
                found
                    .retain(|line| seen.lines.get(&line.source.id) == Some(&true) && !copied(line));
                away.iter()
                    .filter_map(|line| Some((line, seen.excerpts.get(line)?.clone())))
                    .collect()
            };
            let away: Vec<_> = excerpts.keys().map(|&line| line.clone()).collect();
            if away.is_empty() {
                return Ok(found);
            }
            for line in self.base.lines(o, &away, 0).await? {
                if copied(&line) {
                    continue;
                }
                let quotes: Vec<_> = excerpts
                    .get(&line.source)
                    .into_iter()
                    .flatten()
                    .filter(|(quote, text)| line.passage(quote) == Some(text))
                    .map(|(quote, _)| quote.clone())
                    .collect();
                found.extend(line.quoted(&quotes));
            }
            found.sort_by(|a, b| {
                (&a.session, a.place, &a.source).cmp(&(&b.session, b.place, &b.source))
            });
            Ok(found)
        })
    }
}

#[cfg(test)]
mod tests;
