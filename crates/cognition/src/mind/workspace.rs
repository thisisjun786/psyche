// SPDX-License-Identifier: MIT
//! Two layers of one owner's memory. What the person told about themselves
//! follows them everywhere. Everything else stays in the workspace where it
//! was said.
//!
//! The host names the workspace of an original line. Nothing is copied and no
//! second store exists, so withdrawing a line removes it from both layers.
//! An unknown origin and an unlabeled statement stay hidden elsewhere.
use super::{
    claim::{Layer, Moment, Quote, Ref, Span, Standing, Verdict},
    ports::{Batch, Edition, Hit, Item, Kept, Mark, PeerRows, Said, Scope, View},
    recall::sequence,
};
use psyche_outlets::{BoxFuture, Owner, commit::Unsure};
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
        Arc::new(Scoped {
            base,
            scope: self.clone(),
            seen: Mutex::default(),
        })
    }
}

/// Answers are stable while the view serves one recall.
#[derive(Default)]
struct Seen {
    lines: HashMap<String, bool>,
    /// The evidence of each readable claim, or nothing for a hidden one.
    claims: HashMap<u64, Option<Vec<Quote>>>,
    /// The literal words of personal statements said elsewhere. The rest of
    /// such a line belongs to the other workspace.
    excerpts: HashMap<Ref, Vec<(Quote, String)>>,
}

pub(crate) struct Scoped {
    base: Arc<dyn View>,
    scope: WorkspaceScope,
    seen: Mutex<Seen>,
}

type Reply<'a, T> = BoxFuture<'a, Result<T, Unsure>>;

impl Scoped {
    fn seen(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn locate(
        &self,
        owner: &Owner,
        lines: impl IntoIterator<Item = &Ref>,
    ) -> Result<(), Unsure> {
        let unknown: BTreeSet<_> = {
            let seen = self.seen();
            lines
                .into_iter()
                .filter(|line| !seen.lines.contains_key(&line.id))
                .map(|line| line.id.clone())
                .collect()
        };
        let local = self.scope.local(owner, unknown.clone()).await?;
        let mut seen = self.seen();
        for line in unknown {
            let here = local.contains(&line);
            seen.lines.insert(line, here);
        }
        Ok(())
    }

    /// The claims this workspace may read. A direct statement needs all of
    /// its lines here or the personal layer. Anything made from other claims
    /// needs every one of them, however it is labeled.
    pub(crate) async fn admit(
        &self,
        owner: &Owner,
        ids: impl IntoIterator<Item = u64>,
    ) -> Result<HashSet<u64>, Unsure> {
        let asked: Vec<_> = ids.into_iter().collect();
        let mut rows = HashMap::<u64, Kept>::new();
        let mut wanted: BTreeSet<_> = asked.iter().copied().collect();
        let mut order = BTreeSet::new();
        loop {
            {
                let seen = self.seen();
                wanted.retain(|id| !seen.claims.contains_key(id) && order.insert(*id));
            }
            if wanted.is_empty() {
                break;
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
        // A claim always follows what it was made from.
        for id in order {
            let allowed = rows.get(&id).is_some_and(|row| {
                let claim = &row.claim;
                let here = |quote: &Quote| seen.lines.get(&quote.line.id) == Some(&true);
                if claim.derived_from.is_empty() {
                    return claim.layer == Layer::Personal
                        || !claim.evidence.is_empty() && claim.evidence.iter().all(here);
                }
                let parents: Option<Vec<_>> = claim
                    .derived_from
                    .iter()
                    .map(|parent| seen.claims.get(&sequence(parent)?)?.as_ref())
                    .collect();
                parents.is_some_and(|parents| {
                    let cited = |quote: &Quote| parents.iter().any(|p| p.contains(quote));
                    claim.evidence.iter().all(|q| here(q) || cited(q))
                })
            });
            let evidence = rows
                .get(&id)
                .filter(|_| allowed)
                .map(|row| row.claim.evidence.clone());
            seen.claims.insert(id, evidence);
            if let Some(row) = rows.get(&id).filter(|row| {
                allowed && row.claim.derived_from.is_empty() && row.claim.layer == Layer::Personal
            }) {
                for quote in &row.claim.evidence {
                    let excerpt = (quote.clone(), row.claim.text.clone());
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

    /// Whether a claim is current is decided here, by the successors and
    /// disputes this workspace can read.
    async fn current(
        &self,
        owner: &Owner,
        mut hits: Vec<Hit>,
        scope: Scope,
    ) -> Result<Vec<Hit>, Unsure> {
        let claims: Vec<_> = hits
            .iter()
            .filter_map(|hit| match hit.item {
                Item::Claim(id) => Some(id),
                Item::Said(_) => None,
            })
            .collect();
        let latest = scope.edition == Some(Edition::Latest);
        let rows = self.claims_at(owner, &claims, scope.known_by).await?;
        let current: HashSet<_> = rows
            .iter()
            .filter(|row| {
                row.replaced_by.is_none()
                    && (!latest || row.claim.revision_state.is_some() && row.undecided.is_empty())
            })
            .map(|row| row.seq)
            .collect();
        hits.retain(|hit| match &hit.item {
            Item::Claim(id) => current.contains(id),
            Item::Said(_) => !latest,
        });
        Ok(hits)
    }

    /// Hidden matches must not use up the limit, or a busy project elsewhere
    /// would crowd out this one. The base also counts successors that are
    /// hidden here, so it is asked for replaced claims too.
    async fn fill<'a>(
        &'a self,
        owner: &'a Owner,
        scope: Scope,
        limit: usize,
        search: impl Fn(Scope, usize) -> Reply<'a, Vec<Hit>>,
    ) -> Result<Vec<Hit>, Unsure> {
        let narrow = match scope.edition {
            None => !scope.replaced,
            Some(edition) => edition == Edition::Latest,
        };
        let wide = if narrow {
            Scope {
                replaced: true,
                edition: None,
                ..scope
            }
        } else {
            scope
        };
        let mut ask = limit;
        loop {
            let found = search(wide, ask).await?;
            let last = found.len() < ask || ask == usize::MAX;
            let mut hits = self.hits(owner, found).await?;
            if narrow {
                hits = self.current(owner, hits, scope).await?;
            }
            if last || hits.len() >= limit {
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
            for (_, verdict) in self.verdicts(owner, &retired).await? {
                if matches!(verdict.standing, Standing::Replaces(_))
                    && known_by.is_none_or(|cut| verdict.learned_at <= cut)
                    && let (Some(old), Some(new)) =
                        (sequence(&verdict.earlier), sequence(&verdict.later))
                {
                    let first = successors.entry(old).or_insert(new);
                    *first = new.min(*first);
                }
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
        Box::pin(self.fill(o, s, l, move |s, l| self.base.by_meaning(o, q, s, l)))
    }
    fn by_words<'a>(&'a self, o: &'a Owner, q: &'a str, s: Scope, l: usize) -> Reply<'a, Vec<Hit>> {
        Box::pin(self.fill(o, s, l, move |s, l| self.base.by_words(o, q, s, l)))
    }
    fn by_links<'a>(
        &'a self,
        o: &'a Owner,
        q: &'a [Item],
        n: &'a [String],
        s: Scope,
        l: usize,
    ) -> Reply<'a, Vec<Hit>> {
        Box::pin(self.fill(o, s, l, move |s, l| self.base.by_links(o, q, n, s, l)))
    }
    fn by_time<'a>(&'a self, o: &'a Owner, q: Span, s: Scope, l: usize) -> Reply<'a, Vec<Hit>> {
        Box::pin(self.fill(o, s, l, move |s, l| self.base.by_time(o, q, s, l)))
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
    /// statement already read through this view, and without neighbors.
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
            self.locate(o, found.iter().map(|line| &line.source))
                .await?;
            let excerpts: HashMap<_, _> = {
                let seen = self.seen();
                found.retain(|line| seen.lines.get(&line.source.id) == Some(&true));
                away.iter()
                    .filter_map(|line| Some((line, seen.excerpts.get(line)?.clone())))
                    .collect()
            };
            let away: Vec<_> = excerpts.keys().map(|&line| line.clone()).collect();
            if away.is_empty() {
                return Ok(found);
            }
            for line in self.base.lines(o, &away, 0).await? {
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
