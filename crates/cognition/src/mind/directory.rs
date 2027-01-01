// SPDX-License-Identifier: AGPL-3.0-only
//! Which accounts belong to one person, team or organization. Nobody can tell
//! that from a name alone, so a model only proposes and the owner confirms.
//!
//! These are originals that nothing else can rebuild. They are records of the
//! seat, which is backed up and restored whole, and never rows of a view.
//! Every change states the whole entry it sets, so a later one stands without
//! the earlier ones.
use super::claim::number;
use psys_outlets::{
    At, Json, Owner,
    commit::{Claimed, Committed, Proposal, Refusal, Step, StepKey, Unsure},
    outlets::SourceRef,
    seat::SessionSeat,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
};

/// The engine name of these records.
pub const NAME: &str = "directory";
const PROPOSED: &str = "directory_proposed";
const DECIDED: &str = "directory_decided";
const ENTRY: &str = "directory_entry";
const SPLIT: &str = "directory_split";
const PAGE: usize = 1024;
/// Another writer took the number first. The change is then checked again.
const RACES: usize = 16;
/// The longest name, account or reason, in characters.
pub const TEXT: usize = 200;
const ACCOUNTS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Person,
    Team,
    Organization,
    Other,
}

/// What is known of one person, team or organization.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
    pub kind: Kind,
    pub name: String,
    /// Addresses as the source spells them, such as `slack:U123` or
    /// `mail:ada@example.com`. One account is in one entry at most.
    pub accounts: BTreeSet<String>,
    /// The entries this one is part of, such as the team of a person.
    pub member_of: BTreeSet<u64>,
    /// Entries that turned out to be this one.
    #[serde(default)]
    pub was: BTreeSet<u64>,
    /// The changes that tied accounts together, each with all that it tied.
    #[serde(default)]
    ties: BTreeMap<u64, BTreeSet<String>>,
}

/// A link that waits for the owner. Nothing uses it before.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Link {
    /// The entry to add to. Without one a new entry begins.
    #[serde(default)]
    pub entry: Option<u64>,
    /// For a new entry, or to change the one that is there.
    #[serde(default)]
    pub kind: Option<Kind>,
    #[serde(default)]
    pub name: Option<String>,
    /// An account of another entry brings that whole entry along.
    #[serde(default)]
    pub accounts: BTreeSet<String>,
    #[serde(default)]
    pub member_of: BTreeSet<u64>,
    /// What speaks for it, in the words the owner reads.
    #[serde(default)]
    pub why: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub id: u64,
    pub link: Link,
}

#[derive(Serialize, Deserialize)]
struct Decided {
    proposal: u64,
    accepted: bool,
}

/// The entries that a split leaves, and what it takes back.
#[derive(Serialize, Deserialize)]
struct Split {
    entries: [Entry; 2],
    ties: BTreeSet<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Cut {
    step: u64,
    /// The accounts that stayed, and those that left.
    sides: [BTreeSet<String>; 2],
    ties: BTreeSet<u64>,
}

/// Everything that stands, in the order it was made.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Book {
    pub entries: BTreeMap<u64, Entry>,
    /// What still waits for the owner.
    pub pending: Vec<Pending>,
    /// The record of each tie, for [`Book::basis`].
    records: BTreeMap<u64, SourceRef>,
    splits: Vec<Cut>,
    next: u64,
}

impl Book {
    /// The entry of this account.
    #[must_use]
    pub fn of(&self, account: &str) -> Option<&Entry> {
        let mut entries = self.entries.values();
        entries.find(|entry| entry.accounts.contains(account))
    }

    /// The entries whose name or account has these words.
    pub fn find(&self, words: &str) -> impl Iterator<Item = &Entry> {
        let words = words.trim().to_lowercase();
        self.entries.values().filter(move |entry| {
            let mut texts = std::iter::once(&entry.name).chain(&entry.accounts);
            texts.any(|text| text.to_lowercase().contains(&words))
        })
    }

    /// The records to name in `made_from` by whoever concludes something from
    /// these accounts being one. A split withdraws them, and that with them.
    #[must_use]
    pub fn basis(&self, entry: &Entry) -> Vec<SourceRef> {
        let ties = entry.ties.keys();
        ties.filter_map(|tie| self.records.get(tie).cloned())
            .collect()
    }

    /// The entry of this number, or the one that it turned out to be.
    #[must_use]
    pub fn entry(&self, id: u64) -> Option<&Entry> {
        let merged = || self.entries.values().find(|entry| entry.was.contains(&id));
        self.entries.get(&id).or_else(merged)
    }

    fn set(&mut self, entry: Entry) {
        for old in &entry.was {
            self.entries.remove(old);
            for other in self.entries.values_mut() {
                if other.member_of.remove(old) {
                    other.member_of.insert(entry.id);
                }
            }
        }
        self.entries.insert(entry.id, entry);
    }

    /// The entry that this link makes, or why it cannot.
    fn apply(&self, link: &Link, step: u64) -> Result<Entry, Refused> {
        let mut entry = match link.entry {
            Some(id) => self.entry(id).cloned().ok_or(Refused::NoEntry(id))?,
            None => Entry {
                id: step,
                kind: link.kind.ok_or(Refused::NoKind)?,
                name: link.name.clone().ok_or(Refused::NoName)?,
                accounts: BTreeSet::new(),
                member_of: BTreeSet::new(),
                was: BTreeSet::new(),
                ties: BTreeMap::new(),
            },
        };
        if let Some(kind) = link.kind {
            entry.kind = kind;
        }
        if let Some(name) = &link.name {
            entry.name.clone_from(name);
        }
        for account in &link.accounts {
            match self.of(account) {
                Some(other) if other.id != entry.id => {
                    entry.accounts.extend(other.accounts.iter().cloned());
                    entry.member_of.extend(&other.member_of);
                    entry.was.insert(other.id);
                    entry.was.extend(&other.was);
                    entry.ties.extend(other.ties.clone());
                }
                _ => {
                    entry.accounts.insert(account.clone());
                }
            }
        }
        for id in &link.member_of {
            let whole = self.entry(*id).ok_or(Refused::NoEntry(*id))?;
            entry.member_of.insert(whole.id);
        }
        let own: BTreeSet<u64> = entry.was.iter().copied().chain([entry.id]).collect();
        if let Some(id) = entry.member_of.iter().find(|id| self.above(**id, &own)) {
            return Err(Refused::Circle(*id));
        }
        if entry.accounts.len() > ACCOUNTS {
            return Err(Refused::TooLong);
        }
        Ok(entry)
    }

    /// Whether `id` is one of `top` or a part of one.
    fn above(&self, id: u64, top: &BTreeSet<u64>) -> bool {
        let (mut seen, mut left) = (BTreeSet::new(), vec![id]);
        while let Some(id) = left.pop() {
            if top.contains(&id) {
                return true;
            }
            if seen.insert(id)
                && let Some(entry) = self.entries.get(&id)
            {
                left.extend(&entry.member_of);
            }
        }
        false
    }
}

/// Why a change was not made. Nothing was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    NoEntry(u64),
    NoProposal(u64),
    NoKind,
    NoName,
    /// The entry would be a part of itself through this one.
    Circle(u64),
    /// The account is in this entry already.
    Taken(u64),
    /// It names nothing to link.
    Empty,
    /// A name or account is blank, too long or has control characters.
    TooLong,
    /// A split has to leave at least one account on each side.
    NothingToSplit,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoEntry(id) => write!(f, "there is no entry {id}"),
            Self::NoProposal(id) => write!(f, "no proposal {id} is waiting"),
            Self::NoKind => f.write_str("a new entry needs a kind"),
            Self::NoName => f.write_str("a new entry needs a name"),
            Self::Circle(id) => write!(f, "entry {id} is itself a part of this one"),
            Self::Taken(id) => write!(f, "entry {id} has one of these accounts already"),
            Self::Empty => f.write_str("it names nothing to link"),
            Self::TooLong => write!(
                f,
                "a name, account or reason is blank, over {TEXT} characters or has control \
                 characters, or there are over {ACCOUNTS} accounts"
            ),
            Self::NothingToSplit => f.write_str(
                "name accounts of this entry, and leave at least one of its accounts in it",
            ),
        }
    }
}

#[derive(Debug)]
pub enum Error {
    Refused(Refused),
    Store(Unsure),
}

impl From<Unsure> for Error {
    fn from(error: Unsure) -> Self {
        Self::Store(error)
    }
}

impl From<Refused> for Error {
    fn from(error: Refused) -> Self {
        Self::Refused(error)
    }
}

/// Where a source outside of these records came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    Account(String),
    /// It repeats these records, such as an answer of a lookup.
    Records(Vec<SourceRef>),
}

/// Tells the origin of a source, if it has one that matters to a split.
pub type OriginOf<'a> = dyn Fn(&SourceRef) -> Option<Origin> + Send + Sync + 'a;

/// Reads and changes the directory of one owner.
pub struct Directory {
    seat: Arc<dyn SessionSeat>,
    owner: Owner,
}

fn fits(text: &str) -> bool {
    !text.trim().is_empty() && text.chars().count() <= TEXT && !text.contains(char::is_control)
}

fn valid(link: &Link) -> Result<(), Refused> {
    let named = link.name.iter().chain(&link.accounts);
    let why = link.why.is_empty() || fits(&link.why);
    if !why || !named.map(String::as_str).all(fits) || link.accounts.len() > ACCOUNTS {
        return Err(Refused::TooLong);
    }
    if link.entry.is_some()
        && link.accounts.is_empty()
        && link.member_of.is_empty()
        && link.name.is_none()
        && link.kind.is_none()
    {
        return Err(Refused::Empty);
    }
    Ok(())
}

fn row(kind: &str, body: &impl Serialize, at: At) -> Result<Proposal, Unsure> {
    let body = serde_json::to_string(body).map_err(|_| Unsure("invalid directory".into()))?;
    Ok(Proposal {
        kind: kind.into(),
        at,
        body: Json(body),
        made_from: vec![],
    })
}

impl Directory {
    #[must_use]
    pub fn new(seat: Arc<dyn SessionSeat>, owner: Owner) -> Self {
        Self { seat, owner }
    }

    /// What stands now.
    ///
    /// # Errors
    /// The seat could not be read, or a newer version wrote a record.
    pub async fn book(&self) -> Result<Book, Unsure> {
        let mut book = Book::default();
        let mut after = 0;
        loop {
            // A number stays taken after its record is withdrawn.
            let page = self.seat.done(NAME, &self.owner, after, PAGE).await?;
            let Some((last, _)) = page.last() else { break };
            after = *last;
            let taken = page.iter().filter_map(|(_, key)| key.0.parse::<u64>().ok());
            book.next = taken.map(|n| n + 1).max().unwrap_or(0).max(book.next);
        }
        let mut pending = BTreeMap::new();
        after = 0;
        loop {
            let page = self.seat.read(NAME, &self.owner, after, PAGE).await?;
            let Some(last) = page.last() else { break };
            after = last.seq;
            for record in page {
                let step = record.key.0.parse::<u64>();
                let body = &record.proposal.body.0;
                let unread = || Unsure(format!("record {}: unreadable", record.seq));
                fn read<T: DeserializeOwned>(body: &str) -> Option<T> {
                    serde_json::from_str(body).ok()
                }
                let step = step.map_err(|_| unread())?;
                match record.proposal.kind.as_str() {
                    PROPOSED => {
                        let link = read(body).ok_or_else(unread)?;
                        pending.insert(step, Pending { id: step, link });
                    }
                    DECIDED => {
                        let decided: Decided = read(body).ok_or_else(unread)?;
                        pending.remove(&decided.proposal);
                    }
                    ENTRY => {
                        book.records.insert(
                            step,
                            SourceRef {
                                id: format!("record:{}", record.seq),
                                revision: 1,
                            },
                        );
                        book.set(read(body).ok_or_else(unread)?);
                    }
                    SPLIT => {
                        let Split { entries, ties } = read(body).ok_or_else(unread)?;
                        let sides = entries.each_ref().map(|entry| entry.accounts.clone());
                        book.splits.push(Cut { step, sides, ties });
                        for entry in entries {
                            book.set(entry);
                        }
                    }
                    _ => return Err(unread()),
                }
            }
        }
        book.pending = pending.into_values().collect();
        Ok(book)
    }

    /// Make one change on top of everything before it. Without records it stays as it is.
    async fn change<T>(
        &self,
        now: At,
        make: impl Fn(&Book) -> Result<(T, Vec<Proposal>), Error>,
    ) -> Result<(u64, T), Error> {
        for _ in 0..RACES {
            let book = self.book().await?;
            let (made, rows) = make(&book)?;
            if rows.is_empty() {
                return Ok((book.next.max(1), made));
            }
            let step = Step {
                engine: NAME.into(),
                owner: self.owner.clone(),
                key: StepKey(book.next.max(1).to_string()),
                basis: vec![],
                seen: None,
            };
            let claim = match self.seat.claim(step, now, 30_000, u8::MAX).await? {
                Claimed::Yours(claim) => claim,
                Claimed::Already => continue,
                Claimed::Held(_) => {
                    return Err(Unsure("another process changes the directory".into()).into());
                }
                Claimed::GiveUp(claim) => {
                    self.seat.release(claim).await?;
                    return Err(Unsure("the directory could not be written".into()).into());
                }
                Claimed::No(why) => return Err(Unsure(format!("refused: {why:?}")).into()),
            };
            match self.seat.commit(claim, rows).await? {
                Committed::Written(_) => return Ok((book.next.max(1), made)),
                Committed::Already(_) | Committed::Refused(Refusal::Changed) => {}
                Committed::Refused(why) => {
                    return Err(Unsure(format!("refused: {why:?}")).into());
                }
            }
        }
        Err(Unsure("the directory kept changing".into()).into())
    }

    /// Put a link before the owner. It changes nothing until they confirm it.
    /// The same link is proposed once.
    ///
    /// # Errors
    /// [`Refused`] if it could not be confirmed either.
    pub async fn propose(&self, link: &Link, now: At) -> Result<u64, Error> {
        valid(link)?;
        let made = self.change(now, |book| {
            if let Some(waits) = book.pending.iter().find(|p| p.link == *link) {
                return Ok((waits.id, vec![]));
            }
            let id = book.next.max(1);
            book.apply(link, id)?;
            Ok((id, vec![row(PROPOSED, link, now)?]))
        });
        Ok(made.await?.1)
    }

    /// The owner names a new entry. It takes no account from another one.
    ///
    /// # Errors
    /// [`Refused`] if an account is taken or the link does not fit.
    pub async fn add(&self, link: &Link, now: At) -> Result<Entry, Error> {
        valid(link)?;
        let made = self.change(now, |book| {
            let mut accounts = link.accounts.iter();
            if let Some(entry) = accounts.find_map(|account| book.of(account)) {
                return Err(Refused::Taken(entry.id).into());
            }
            let step = book.next.max(1);
            let mut entry = book.apply(link, step)?;
            if !link.accounts.is_empty() {
                entry.ties.insert(step, entry.accounts.clone());
            }
            let mut rows = vec![row(ENTRY, &entry, now)?];
            // The model may have asked for the same.
            for waits in book.pending.iter().filter(|p| p.link == *link) {
                let decided = Decided {
                    proposal: waits.id,
                    accepted: true,
                };
                rows.push(row(DECIDED, &decided, now)?);
            }
            Ok((entry, rows))
        });
        Ok(made.await?.1)
    }

    /// The owner says that it is so.
    ///
    /// # Errors
    /// [`Refused`] if it does not wait or no longer fits what stands.
    pub async fn confirm(&self, proposal: u64, now: At) -> Result<Entry, Error> {
        let made = self.change(now, |book| {
            let pending = book.pending.iter().find(|p| p.id == proposal);
            let pending = pending.ok_or(Refused::NoProposal(proposal))?;
            let step = book.next.max(1);
            let mut entry = book.apply(&pending.link, step)?;
            if !pending.link.accounts.is_empty() {
                entry.ties.insert(step, entry.accounts.clone());
            }
            let decided = Decided {
                proposal,
                accepted: true,
            };
            let rows = vec![row(DECIDED, &decided, now)?, row(ENTRY, &entry, now)?];
            Ok((entry, rows))
        });
        Ok(made.await?.1)
    }

    /// The owner says that it is not so.
    ///
    /// # Errors
    /// [`Refused`] if it does not wait.
    pub async fn decline(&self, proposal: u64, now: At) -> Result<(), Error> {
        let made = self.change(now, |book| {
            if !book.pending.iter().any(|p| p.id == proposal) {
                return Err(Refused::NoProposal(proposal).into());
            }
            let decided = Decided {
                proposal,
                accepted: false,
            };
            Ok(((), vec![row(DECIDED, &decided, now)?]))
        });
        made.await.map(|(_, done)| done)
    }

    /// Two were taken for one. Give these accounts an entry of their own, and
    /// take back what was concluded from both sides together: the records of
    /// `engines` that rest on the link, on an answer that told it, or on sources
    /// of an account from each side. What rests on one side alone stays. Returns the new entry and how
    /// many conclusions went. Asking again after an error finishes the rest.
    ///
    /// # Errors
    /// [`Refused`] if it leaves a side without an account.
    pub async fn split(
        &self,
        entry: u64,
        accounts: &BTreeSet<String>,
        name: &str,
        (engines, origin_of): (&[&str], &OriginOf<'_>),
        now: At,
    ) -> Result<(Entry, usize), Error> {
        if !fits(name) {
            return Err(Refused::TooLong.into());
        }
        let book = self.book().await?;
        // A split that was cut off between its record and the clearing. Its two
        // sides can be one entry again since, whichever of them took the other.
        let made = book.splits.iter().rev().find(|cut| {
            let [stay, left] = &cut.sides;
            let new = book.entries.get(&cut.step);
            left == accounts
                && new.is_some_and(|new| left.is_subset(&new.accounts))
                && (book.entry(entry))
                    .is_some_and(|old| old.id != cut.step && !old.accounts.is_disjoint(stay))
        });
        let cut = match made {
            Some(made) => made.clone(),
            None => {
                let made = self.change(now, |book| {
                    let old = book.entry(entry).ok_or(Refused::NoEntry(entry))?;
                    if accounts.is_empty()
                        || !accounts.is_subset(&old.accounts)
                        || accounts.len() == old.accounts.len()
                    {
                        return Err(Refused::NothingToSplit.into());
                    }
                    let mut stays = old.clone();
                    stays.accounts.retain(|account| !accounts.contains(account));
                    let mut new = Entry {
                        id: book.next.max(1),
                        kind: old.kind,
                        name: name.trim().into(),
                        accounts: accounts.clone(),
                        // Whether the other one belongs there too is for the owner.
                        member_of: BTreeSet::new(),
                        was: BTreeSet::new(),
                        ties: BTreeMap::new(),
                    };
                    // A tie within one side is still true.
                    let mut ties = BTreeSet::new();
                    for (tie, tied) in std::mem::take(&mut stays.ties) {
                        if tied.is_disjoint(accounts) {
                            stays.ties.insert(tie, tied);
                        } else if tied.is_subset(accounts) {
                            new.ties.insert(tie, tied);
                        } else {
                            ties.insert(tie);
                        }
                    }
                    let sides = [stays.accounts.clone(), new.accounts.clone()];
                    let split = Split {
                        entries: [stays, new],
                        ties: ties.clone(),
                    };
                    Ok(((sides, ties), vec![row(SPLIT, &split, now)?]))
                });
                let (step, (sides, ties)) = made.await?;
                Cut { step, sides, ties }
            }
        };
        let before = self.made_from(engines).await?;
        let book = self.book().await?;
        let ties = cut.ties.iter().filter_map(|tie| book.records.get(tie));
        let ties: Vec<_> = ties.cloned().collect();
        for seq in joint(&before, (&cut.sides, &ties), origin_of) {
            self.seat.withdraw_source(&format!("record:{seq}")).await?;
        }
        for tie in &ties {
            self.seat.withdraw_source(&tie.id).await?;
        }
        let gone = before.len() - self.made_from(engines).await?.len().min(before.len());
        let new = self.book().await?.entries.remove(&cut.step);
        let new = new.ok_or_else(|| Unsure("the directory kept changing".into()))?;
        Ok((new, gone))
    }

    /// Every standing record of these engines with its sources, oldest first.
    async fn made_from(&self, engines: &[&str]) -> Result<Vec<(u64, Vec<SourceRef>)>, Unsure> {
        let mut rows = vec![];
        for engine in engines {
            let mut after = 0;
            loop {
                let page = self.seat.read(engine, &self.owner, after, PAGE).await?;
                let Some(last) = page.last() else { break };
                after = last.seq;
                rows.extend(page.into_iter().map(|r| (r.seq, r.proposal.made_from)));
            }
        }
        rows.sort_unstable_by_key(|(seq, _)| *seq);
        Ok(rows)
    }
}

/// The first records that rest on both sides or repeat a tie. What was made from them falls
/// along with them.
fn joint(
    rows: &[(u64, Vec<SourceRef>)],
    (sides, ties): (&[BTreeSet<String>; 2], &[SourceRef]),
    origin_of: &OriginOf<'_>,
) -> Vec<u64> {
    let mut touched = HashMap::<u64, [bool; 2]>::new();
    let mut joint = vec![];
    // A record only rests on earlier ones.
    for (seq, from) in rows {
        let (mut own, mut fell) = ([false; 2], false);
        for source in from {
            if let Some(other) = number(&source.id).and_then(|seq| touched.get(&seq)) {
                fell |= other[0] && other[1];
                own = [own[0] || other[0], own[1] || other[1]];
                continue;
            }
            match origin_of(source) {
                Some(Origin::Account(account)) => {
                    own[0] |= sides[0].contains(&account);
                    own[1] |= sides[1].contains(&account);
                }
                Some(Origin::Records(told)) if told.iter().any(|one| ties.contains(one)) => {
                    own = [true; 2];
                }
                _ => {}
            }
        }
        if own[0] && own[1] && !fell {
            joint.push(*seq);
        }
        touched.insert(*seq, own);
    }
    joint
}

#[cfg(test)]
mod tests;
