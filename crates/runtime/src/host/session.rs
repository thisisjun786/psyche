// SPDX-License-Identifier: AGPL-3.0-only
//! Bind dispatch to the current session writer. The session owner retains
//! the lock, the loop, policy decisions and the scheduling of notifications.
use super::dispatch::{Dispatcher, Failure, Notes, Report};
use super::history::{Gone, known, survives};
use psys_outlets::{Cancel, Json, outlets::*, store::StoreError};
use psys_session_journal::{Session, Store};
use psys_types::{Call, Entry, Item, Kind, MessageId, Opening as Settings, SessionKey, Shortened};
use std::collections::HashSet;

// For unranked answers each plug contributes one contiguous group.
// Ranked offers can interleave, so also compare individual retained notes.
fn previous<'a>(items: &'a [Item], name: &str, gone: &Gone) -> Vec<&'a Note> {
    let Some(last) = items
        .iter()
        .rposition(|item| matches!(&item.event, Entry::Note(plug, _) if plug == name))
    else {
        return vec![];
    };
    let cut = items
        .iter()
        .rev()
        .find_map(|i| match &i.event {
            Entry::Shortened(s) => Some(s.cut),
            _ => None,
        })
        .unwrap_or_default();
    let mut group = Vec::new();
    for i in items[..=last].iter().rev() {
        let Entry::Note(plug, note) = &i.event else {
            break;
        };
        if plug != name {
            break;
        }
        if i.seq <= cut || !survives(&note.from, gone) {
            return vec![];
        }
        group.push(note);
    }
    group.reverse();
    group
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Unavailable(crate::Module),
    Instructions(Vec<Failure>),
    Cancelled,
    Sequence,
    Record(StoreError),
}
impl From<StoreError> for Error {
    fn from(value: StoreError) -> Self {
        Self::Record(value)
    }
}

/// Only Recorded consumes the pending words. Recheck sources before each send.
#[derive(Debug, PartialEq, Eq)]
#[must_use]
pub enum Placement {
    Recorded,
    NeedsCompaction,
    /// A retained note or summary no longer suits this audience. Rebuild first.
    UnavailableHistory,
}

// Summaries carry lineage but their anonymous notes cannot credit a plug.
#[derive(Default)]
struct Retained<'a> {
    notes: Notes,
    summary_len: usize,
    sources: HashSet<&'a SourceRef>,
}

impl<'a> Retained<'a> {
    fn read<S: Store>(session: &Session<S>, items: &'a [Item], gone: &Gone) -> Option<Self> {
        let mut view = Self::default();
        let summary = items
            .iter()
            .enumerate()
            .rev()
            .find_map(|(i, item)| match &item.event {
                Entry::Shortened(s) => Some((i, s)),
                _ => None,
            });
        let mut cut = 0;
        if let Some((index, summary)) = summary {
            // Older summaries may cite only notes. A word withdrawn after
            // summarization also forces history::prepare to replace the text.
            let prior = &items[..index];
            if !survives(&summary.from, gone)
                || (!gone.is_empty()
                    && super::history::word_sources(session, prior, &known(prior))
                        .iter()
                        .any(|s| gone.contains(s)))
            {
                return None;
            }
            cut = summary.cut;
            view.sources.extend(&summary.from);
            for note in &summary.notes {
                if survives(&note.from, gone) {
                    view.sources.extend(&note.from);
                    view.notes.push((String::new(), note.clone()));
                }
            }
            view.summary_len = view.notes.len();
        }
        for item in items.iter().filter(|i| i.seq > cut) {
            if let Entry::Note(name, note) = &item.event
                && survives(&note.from, gone)
            {
                view.sources.extend(&note.from);
                view.notes.push((name.clone(), note.clone()));
            }
        }
        Some(view)
    }

    fn allowed(&self, policy: &dyn SelectNotes, input: &HeardIn) -> bool {
        self.sources.iter().all(|s| policy.allows(input, s))
    }

    fn deliveries(&self) -> &[(String, Note)] {
        &self.notes[self.summary_len..]
    }
}

type Restore<'a> = dyn Fn(&SessionKey, &[(String, Note)]) + Sync + 'a;

// Some collectors update a scratch view while answering. Replace it even if
// dispatch is dropped or times out. The journal alone establishes delivery.
struct Collection<'a>(&'a (dyn Fn() + Sync));

impl Drop for Collection<'_> {
    fn drop(&mut self) {
        (self.0)();
    }
}

pub struct SessionOutlets<'a, S> {
    pub session: &'a mut Session<S>,
    pub plugs: &'a Dispatcher,
    pub cancel: &'a Cancel,
}

fn failures(errors: Vec<Failure>) -> Vec<Entry> {
    errors
        .into_iter()
        .map(|f| Entry::PlugFailed {
            plug: f.plug,
            outlet: f.outlet,
            why: format!("{:?}", f.reason),
        })
        .collect()
}

/// The notes beside the latest summary. No plug name was recorded for them,
/// so theirs is empty.
fn summary_notes(items: &[Item], gone: &Gone) -> Notes {
    let latest = items.iter().rev().find_map(|i| match &i.event {
        Entry::Shortened(s) => Some(&s.notes),
        _ => None,
    });
    let notes = latest.into_iter().flatten();
    notes
        .filter(|note| survives(&note.from, gone))
        .map(|note| (String::new(), note.clone()))
        .collect()
}

fn live_notes(items: &[Item], gone: &Gone) -> Notes {
    let cut = items
        .iter()
        .rev()
        .find_map(|i| match &i.event {
            Entry::Shortened(s) => Some(s.cut),
            _ => None,
        })
        .unwrap_or_default();
    items
        .iter()
        .filter(|i| i.seq > cut)
        .filter_map(|i| match &i.event {
            Entry::Note(name, note) if survives(&note.from, gone) => {
                Some((name.clone(), note.clone()))
            }
            _ => None,
        })
        .collect()
}

/// The most characters that verbatim notes take beside a summary.
pub(crate) const BESIDE_SUMMARY: usize = 16_000;

/// Keep what the plugs give beside a summary, in their order. The plugs are
/// asked afresh at each cut and the notes of an earlier summary are replaced,
/// so nothing piles up. A note stays whole or is left out, because its sources
/// cover all of it. A withdrawn one is left out, and so is one that the
/// summary or the messages after the cut already show.
fn promote(summary: &mut Shortened, offered: Notes, items: &[Item], chars: usize) {
    let gone = known(items);
    let size = |note: &Note| note.text.chars().count();
    let mut left = chars.saturating_sub(summary.notes.iter().map(size).sum());
    for (_, note) in offered {
        let shown = summary.notes.contains(&note)
            || items
                .iter()
                .rev()
                .take_while(|item| item.seq > summary.cut)
                .any(|item| matches!(&item.event, Entry::Note(_, old) if *old == note));
        if shown || !survives(&note.from, &gone) || note.text.trim().is_empty() {
            continue;
        }
        if let Some(rest) = left.checked_sub(size(&note)) {
            left = rest;
            summary.notes.push(note);
        }
    }
}

fn add_notes(batch: &mut Vec<Entry>, notes: Notes) {
    batch.extend(notes.into_iter().map(|(name, n)| Entry::Note(name, n)));
}

/// Resolve creation before opening a file. The caller writes the returned
/// entries together with `Session::record_batch` only on successful creation.
pub async fn opening_batch(
    key: &SessionKey,
    plugs: &Dispatcher,
    cancel: &Cancel,
    mut settings: Settings,
) -> Result<Vec<Entry>, Error> {
    if settings.affinity.owner != key.owner {
        return Err(Error::Sequence);
    }
    if settings.parent.is_some() {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        // The caller supplies the shared fixed prefix. Session instructions
        // and all plug contributions belong only to the parent.
        settings.tail.clear();
        return Ok(vec![Entry::Opened(Box::new(settings))]);
    }
    let input = || OpeningIn {
        owner: key.owner.clone(),
        session: key.name.clone(),
    };
    // A failed instruction must not consume uncommitted recall notes.
    let required = plugs.instructing(input(), cancel).await;
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let Some(parts) = required.value else {
        return Err(Error::Instructions(required.failures));
    };
    let reset = || {
        if let Some(restore) = &plugs.restore {
            restore(key, &[]);
        }
    };
    reset();
    let _guard = Collection(&reset);
    let notes = plugs.opening_notes(input(), cancel).await?;
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    for (_, part) in parts {
        settings.fixed.push_str(&part.fixed);
        settings.tail.push_str(&part.session);
    }
    let mut batch = vec![Entry::Opened(Box::new(settings))];
    batch.extend(failures(notes.failures));
    add_notes(&mut batch, notes.value);
    Ok(batch)
}

impl<'a, S: Store> SessionOutlets<'a, S> {
    fn parent(&self) -> Result<Option<&SessionKey>, Error> {
        match self.session.items()?.first().map(|i| &i.event) {
            Some(Entry::Opened(o)) => Ok(o.parent.as_ref().map(|first| &first.parent)),
            _ => Err(Error::Sequence),
        }
    }

    fn input(&self) -> OpeningIn {
        OpeningIn {
            owner: self.session.key().owner.clone(),
            session: self.session.key().name.clone(),
        }
    }
    async fn recorded<T>(&mut self, report: Report<T>) -> Result<T, Error> {
        self.session.record_batch(failures(report.failures)).await?;
        Ok(report.value)
    }

    /// Resume uses the frozen settings and calls no outlet. The session
    /// owner checks Create/Resume and compares caller-supplied settings.
    pub async fn open(&mut self, settings: Settings) -> Result<(), Error> {
        if !self.session.items()?.is_empty() {
            return Ok(());
        }
        let batch = opening_batch(self.session.key(), self.plugs, self.cancel, settings).await?;
        self.session.record_batch(batch).await?;
        // Each placement rebuilds the delivered ranges from the journal.
        Ok(())
    }

    /// The owner records Words at arrival, even while waiting for tools.
    pub async fn place(&mut self, id: MessageId) -> Result<(), Error> {
        let restore = self.plugs.restore.as_deref();
        self.place_inner(id, None, restore.unwrap_or(&|_, _| {}))
            .await
            .map(|_| ())
    }

    /// Use a turn selector and a host callback that replaces the collector's
    /// delivery view with the supplied retained, recorded notes. Scope the
    /// callback to its own plug names. On an uncertain write, reopen first.
    pub async fn place_with(
        &mut self,
        id: MessageId,
        policy: &dyn SelectNotes,
        restore: &Restore<'_>,
    ) -> Result<Placement, Error> {
        self.place_inner(id, Some(policy), restore).await
    }

    async fn place_inner(
        &mut self,
        id: MessageId,
        policy: Option<&dyn SelectNotes>,
        restore: &Restore<'_>,
    ) -> Result<Placement, Error> {
        let mut items = self.session.items()?.to_vec();
        super::history::Withdrawals::project(self.session, &mut items);
        let mut words = None;
        for item in &items {
            match &item.event {
                Entry::Words(m) if m.id == id => words = Some(m.text.clone()),
                Entry::Placed(placed) if *placed == id => return Err(Error::Sequence),
                _ => {}
            }
        }
        let OpeningIn { owner, session } = self.input();
        let input = HeardIn {
            owner,
            session,
            words: words.ok_or(Error::Sequence)?,
        };
        // Do not invoke heard while a provider result slot is still open.
        if policy.is_some() {
            // Replay the prospective placement so the meter includes the
            // new words with the same message boundaries as the real send.
            let last = items.last().ok_or(Error::Sequence)?;
            items.push(Item {
                seq: last.seq.checked_add(1).ok_or(Error::Sequence)?,
                event: Entry::Placed(id),
                ..*last
            });
        }
        let (_, request, _) = psys_outlets::replay::replay(self.session.key(), &items)
            .map_err(|_| Error::Sequence)?;
        let gone = known(&items);
        let child = self.parent()?.is_some();
        let track = !child && (policy.is_some() || self.plugs.restore.is_some());
        let mut retained = if let Some(policy) = policy {
            let Some(view) =
                Retained::read(self.session, &items, &gone).filter(|v| v.allowed(policy, &input))
            else {
                return Ok(Placement::UnavailableHistory);
            };
            view
        } else if track {
            let mut notes = summary_notes(&items, &gone);
            let summary_len = notes.len();
            notes.extend(live_notes(&items, &gone));
            Retained {
                notes,
                summary_len,
                ..Default::default()
            }
        } else {
            Retained::default()
        };
        let report = if child {
            // Meter the approved task without invoking any parent collectors.
            Report {
                value: vec![],
                failures: vec![],
            }
        } else {
            let key = track.then(|| self.session.key().clone());
            let reset = || {
                if let Some(key) = &key {
                    restore(key, &retained.notes);
                }
            };
            reset();
            let _guard = Collection(&reset);
            self.plugs
                .heard_groups(input.clone(), self.cancel, self.session, &reset)
                .await?
        };
        let mut batch = failures(report.failures);
        if self.cancel.is_cancelled() {
            self.session.record_batch(batch).await?;
            return Err(Error::Cancelled);
        }
        batch.push(Entry::Placed(id));
        let mut offers = Notes::new();
        for (name, notes) in report.value {
            if notes.is_empty() {
                continue;
            }
            let last = previous(&items, &name, &gone);
            if last.len() == notes.len()
                && last.iter().zip(&notes).all(|(old, new)| {
                    old.seen == new.seen && old.from == new.from && old.text == new.text
                })
            {
                continue;
            }
            let Some(policy) = policy else {
                batch.extend(
                    notes
                        .into_iter()
                        .map(|note| Entry::Note(name.clone(), note)),
                );
                continue;
            };
            let mut group = Vec::new();
            for note in notes {
                if !survives(&note.from, &gone)
                    || !note.from.iter().all(|s| policy.allows(&input, s))
                {
                    continue;
                }
                group.push(note);
            }
            // A ranked answer may span placements and other plugs. An
            // intervening snapshot outside this answer ends the match, so
            // a mood can change back to an earlier value.
            let snapshots: HashSet<_> = group
                .iter()
                .filter(|n| n.from.is_empty())
                .map(|n| (n.text.as_str(), n.seen == Seen::Everyone))
                .collect();
            let prior = retained
                .deliveries()
                .iter()
                .rev()
                .filter(|(plug, _)| plug == &name)
                .map(|(_, n)| n);
            let repeated: HashSet<_> = prior
                .clone()
                .filter(|n| n.from.is_empty())
                .map(|n| (n.text.as_str(), n.seen == Seen::Everyone))
                .take_while(|key| snapshots.contains(key))
                .collect();
            for note in group {
                let duplicate = if note.from.is_empty() {
                    repeated.contains(&(note.text.as_str(), note.seen == Seen::Everyone))
                } else {
                    prior.clone().any(|old| old == &note)
                };
                if !duplicate {
                    offers.push((name.clone(), note));
                }
            }
        }
        if let Some(policy) = policy {
            // Collection can outlive permission. Do not expose a revoked
            // summary or quotation to the meter or commit the new placement.
            if !retained.allowed(policy, &input) {
                return Ok(Placement::UnavailableHistory);
            }
            let Ok(indices) = policy.select(&input, request, &retained.notes, &offers) else {
                return Ok(Placement::NeedsCompaction);
            };
            if !retained.allowed(policy, &input) {
                return Ok(Placement::UnavailableHistory);
            }
            let mut seen = HashSet::new();
            for index in indices {
                let (name, note) = offers.get(index).ok_or(Error::Sequence)?;
                if !seen.insert(index) || !note.from.iter().all(|s| policy.allows(&input, s)) {
                    return Err(Error::Sequence);
                }
                batch.push(Entry::Note(name.clone(), note.clone()));
            }
        }
        if self.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let recorded = self.session.record_batch(batch).await?;
        if track {
            retained.notes.extend(live_notes(&recorded, &gone));
            restore(self.session.key(), &retained.notes);
        }
        Ok(Placement::Recorded)
    }

    /// A successful response still requires the permission gate and begin.
    pub async fn before(&mut self, call: &Call) -> Result<Narrow, Error> {
        let input = |key: &SessionKey| ActIn {
            owner: key.owner.clone(),
            session: key.name.clone(),
            tool: call.tool.clone(),
            args: Json(call.args.clone()),
            outward: call.act.kind == Kind::Outward,
        };
        // A child inherits objections from the delegating session as well
        // as its own. No plug can turn either objection into permission.
        let mut report = self
            .plugs
            .act_before(input(self.session.key()), self.cancel)
            .await;
        if let Some(parent) = self.parent()? {
            let inherited = self.plugs.act_before(input(parent), self.cancel).await;
            report.value = report.value.with(inherited.value);
            report.failures.extend(inherited.failures);
        }
        let objection = self.recorded(report).await?;
        if self.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        Ok(objection)
    }

    /// Called once by the loop after all results of one answer are durable.
    pub async fn after(&mut self, settled: Vec<Settled>) -> Result<(), Error> {
        let batch = self.after_entries(settled).await?;
        self.session.record_batch(batch).await?;
        Ok(())
    }

    pub(crate) async fn after_entries(&self, settled: Vec<Settled>) -> Result<Vec<Entry>, Error> {
        if settled.is_empty() {
            return Err(Error::Sequence);
        }
        if self.parent()?.is_some() {
            return Ok(vec![]);
        }
        let OpeningIn { owner, session } = self.input();
        let report = self
            .plugs
            .acts_after(
                ActsIn {
                    owner,
                    session,
                    settled,
                },
                self.cancel,
            )
            .await;
        let mut batch = failures(report.failures);
        add_notes(&mut batch, report.value);
        Ok(batch)
    }

    pub async fn shorten(&mut self, summary: Shortened) -> Result<(), Error> {
        self.shorten_with(summary, Vec::new(), BESIDE_SUMMARY).await
    }

    pub(crate) async fn shorten_with(
        &mut self,
        mut summary: Shortened,
        mut batch: Vec<Entry>,
        chars: usize,
    ) -> Result<(), Error> {
        if self.parent()?.is_some() {
            summary.notes.clear();
        } else {
            let OpeningIn { owner, session } = self.input();
            let report = self
                .plugs
                .shortening(ShorteningIn { owner, session }, self.cancel)
                .await;
            batch.extend(failures(report.failures));
            promote(&mut summary, report.value, self.session.items()?, chars);
        }
        if self.cancel.is_cancelled() {
            self.session.record_batch(batch).await?;
            return Err(Error::Cancelled);
        }
        if !super::history::known(self.session.items()?).is_empty() {
            super::history::Withdrawals::project(self.session, &mut self.session.items()?.to_vec())
                .redact(&mut summary.summary);
        }
        batch.push(Entry::Shortened(summary));
        self.session.record_batch(batch).await?;
        Ok(())
    }

    pub async fn child_ended(
        &mut self,
        child: String,
        how: How,
        carry: Option<Json>,
    ) -> Result<(), Error> {
        let OpeningIn {
            owner,
            session: parent,
        } = self.input();
        let report = self
            .plugs
            .child_ended(
                ChildIn {
                    owner,
                    parent,
                    child,
                    how,
                    carry,
                },
                self.cancel,
            )
            .await;
        self.recorded(report).await
    }

    /// Tell of a stop, also when its end is not certain yet.
    pub async fn stopped(&mut self, confirmed: bool) -> Result<(), Error> {
        let OpeningIn { owner, session } = self.input();
        let input = StoppedIn {
            owner,
            session,
            confirmed,
        };
        let report = self.plugs.stopped(input, self.cancel).await;
        self.recorded(report).await
    }

    /// Tell of an outward act whose recorded outcome is unknown. This permits no repeat.
    pub async fn uncertain(&mut self, call_id: String, call: Call) -> Result<(), Error> {
        let OpeningIn { owner, session } = self.input();
        let input = UncertainIn {
            owner,
            session,
            call_id,
            tool: call.tool,
            args: Json(call.args),
        };
        let report = self.plugs.uncertain(input, self.cancel).await;
        self.recorded(report).await
    }

    pub async fn ended(&mut self, label: String) -> Result<Look, Error> {
        let OpeningIn { owner, session } = self.input();
        let report = self
            .plugs
            .ended(
                EndedIn {
                    owner,
                    session: Some(session),
                    label,
                },
                self.cancel,
            )
            .await;
        self.recorded(report).await
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    use psys_outlets::{BoxFuture, model::Request};
    use psys_outlets::{replay::replay, wire::wire};
    use psys_permission::{Gate, Rules};
    use psys_session_journal::FileStore;
    use psys_types::{
        Block, ChildGrant, Delivery, Format, Lane, Limits, Message, Owner, Reset, RunId,
    };
    use std::{
        path::Path,
        sync::{Arc, Mutex},
    };

    struct Deny;
    impl Rules for Deny {
        fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
            Some(false)
        }
    }

    fn key() -> SessionKey {
        SessionKey {
            owner: Owner::new("product", "reader", "agent").unwrap(),
            name: "discussion".into(),
        }
    }

    async fn open(path: &Path) -> Session<FileStore> {
        open_as(path, false).await
    }

    async fn open_as(path: &Path, child: bool) -> Session<FileStore> {
        let gate = Gate::new(Box::new(Deny));
        let mut session = Session::open(key(), RunId(1), &gate, FileStore::open(path).unwrap())
            .await
            .unwrap();
        if session.items().unwrap().is_empty() {
            let mut opening = Settings {
                affinity: key(),
                format: Format::Messages,
                model: "model".into(),
                effort: "low".into(),
                thinking: None,
                max_output: 100,
                lane: Lane("chat".into()),
                fixed: "rules".into(),
                tail: "session".into(),
                tools: vec![],
                shape: None,
                parent: None,
                grant: ChildGrant {
                    tools: vec![],
                    folder: "/work".into(),
                    limits: Limits {
                        turns: 5,
                        retries: 1,
                        deaths: 1,
                        all_deaths: 1,
                        ms: 1000,
                    },
                },
            };
            if child {
                opening.tail.clear();
                opening.parent = Some(psys_types::ChildFirst {
                    parent: SessionKey {
                        name: "parent".into(),
                        ..key()
                    },
                    call_id: "call".into(),
                    grant: opening.grant.clone(),
                });
            }
            session
                .record(Entry::Opened(Box::new(opening)))
                .await
                .unwrap();
        }
        session
    }

    fn words(id: u64) -> Entry {
        Entry::Words(Message {
            id: MessageId(id),
            delivery: Delivery::Immediate,
            text: format!("ask {id}"),
            files: vec![],
            speaker: None,
        })
    }

    // Like a recalling plug, this collector suppresses ranges in its current view.
    #[derive(Clone, Default)]
    struct Memory(Arc<Mutex<Vec<String>>>);
    impl Memory {
        fn dispatcher(&self) -> Dispatcher {
            Dispatcher::new(Plugs {
                heard: vec![Box::new(self.clone())],
                ..Default::default()
            })
            .unwrap()
        }
        fn restore(&self, key: &SessionKey, notes: &[(String, Note)]) {
            assert_eq!(key.owner.person(), "reader");
            *self.0.lock().unwrap() = notes
                .iter()
                .filter(|(name, _)| name == "memory")
                .map(|(_, n)| n.text.clone())
                .collect();
        }
    }
    impl Plug<Heard> for Memory {
        fn name(&self) -> &str {
            "memory"
        }
        fn at<'a>(
            &'a self,
            input: &'a HeardIn,
            _: &'a Cx,
        ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
            Box::pin(async move {
                let mut visible = self.0.lock().unwrap();
                let mut notes = vec![];
                for span in ["0..5", "6..9"] {
                    // A stateless source can offer the whole group again.
                    if input.words == "ask 2" || !visible.iter().any(|s| s == span) {
                        visible.push(span.into());
                        notes.push(Note {
                            text: span.into(),
                            seen: Seen::ModelOnly,
                            from: vec![SourceRef {
                                id: "line".into(),
                                revision: 3,
                            }],
                        });
                    }
                }
                Ok(notes)
            })
        }
    }

    type Inspect<'a> = dyn Fn(&[(String, Note)]) -> Result<(), NeedsCompaction> + Sync + 'a;
    struct Pick<'a>(&'a Inspect<'a>, &'a (dyn Fn() -> bool + Sync));
    impl SelectNotes for Pick<'_> {
        fn allows(&self, _: &HeardIn, _: &SourceRef) -> bool {
            (self.1)()
        }
        fn select(
            &self,
            input: &HeardIn,
            request: Request,
            retained: &[(String, Note)],
            candidates: &[(String, Note)],
        ) -> Result<Vec<usize>, NeedsCompaction> {
            assert_eq!(
                request.messages.last().unwrap().blocks.last(),
                Some(&Block::Text(input.words.clone()))
            );
            (self.0)(retained)?;
            Ok((0..candidates.len().min(1)).collect())
        }
    }

    #[tokio::test]
    async fn partial_sourceless_answers_resume_without_repeating_or_freezing_snapshots() {
        struct Desk;
        impl Plug<Heard> for Desk {
            fn name(&self) -> &str {
                "desk"
            }
            fn at<'a>(
                &'a self,
                input: &'a HeardIn,
                _: &'a Cx,
            ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
                Box::pin(async move {
                    let texts = match input.words.as_str() {
                        "ask 4" => vec!["excited"],
                        "ask 5" => vec!["calm"],
                        _ => vec!["report", "calm"],
                    };
                    Ok(texts
                        .into_iter()
                        .map(|text| Note {
                            text: text.into(),
                            seen: Seen::ModelOnly,
                            from: vec![],
                        })
                        .collect())
                })
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let dispatcher = Dispatcher::new(Plugs {
            heard: vec![Box::new(Desk)],
            ..Default::default()
        })
        .unwrap();
        for (id, expected) in [
            (1, vec!["report"]),
            (2, vec!["calm"]),
            (3, vec![]),
            (4, vec!["excited"]),
            (5, vec!["calm"]),
        ] {
            let mut session = open(&path).await;
            session.record(words(id)).await.unwrap();
            let start = session.items().unwrap().len();
            let mut host = SessionOutlets {
                session: &mut session,
                plugs: &dispatcher,
                cancel: &Cancel::default(),
            };
            let result = host
                .place_with(MessageId(id), &Pick(&|_| Ok(()), &|| true), &|_, _| {})
                .await
                .unwrap();
            assert_eq!(result, Placement::Recorded);
            let notes: Vec<_> = session.items().unwrap()[start..]
                .iter()
                .filter_map(|item| match &item.event {
                    Entry::Note(_, note) => Some(note.text.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(notes, expected, "turn {id}");
        }
    }

    #[tokio::test]
    async fn a_child_is_metered_without_collecting_or_restoring_parent_notes() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = open_as(&dir.path().join("journal"), true).await;
        let memory = Memory::default();
        let dispatcher = memory.dispatcher();
        let mut host = SessionOutlets {
            session: &mut session,
            plugs: &dispatcher,
            cancel: &Cancel::default(),
        };
        host.session.record(words(1)).await.unwrap();
        let restore = |_: &SessionKey, _: &[(String, Note)]| panic!("parent delivery");
        let compact = Pick(&|_| Err(NeedsCompaction), &|| true);
        assert_eq!(
            host.place_with(MessageId(1), &compact, &restore)
                .await
                .unwrap(),
            Placement::NeedsCompaction
        );
        let accept = Pick(&|_| Ok(()), &|| true);
        assert_eq!(
            host.place_with(MessageId(1), &accept, &restore)
                .await
                .unwrap(),
            Placement::Recorded
        );
        assert!(memory.0.lock().unwrap().is_empty());
        assert!(
            host.session
                .items()
                .unwrap()
                .iter()
                .all(|i| !matches!(i.event, Entry::Note(..)))
        );
    }

    #[tokio::test]
    async fn only_recorded_ranges_survive_follow_up_withdrawal_and_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let mut session = open(&path).await;
        let memory = Memory::default();
        let dispatcher = memory.dispatcher();
        let cancel = Cancel::default();
        let mut host = SessionOutlets {
            session: &mut session,
            plugs: &dispatcher,
            cancel: &cancel,
        };
        let restore = |key: &SessionKey, notes: &[(String, Note)]| {
            // Notes beside the summary come without a plug name.
            assert!(
                notes
                    .iter()
                    .all(|(name, _)| name == "memory" || name.is_empty())
            );
            memory.restore(key, notes)
        };
        let mut requests = vec![];
        for id in 1..=4 {
            host.session.record(words(id)).await.unwrap();
            let old = memory.0.lock().unwrap().clone();
            let check = |retained: &[(String, Note)]| {
                let evidence: Vec<_> = retained
                    .iter()
                    .map(|(name, n)| (name.as_str(), n.text.as_str()))
                    .collect();
                match id {
                    2 => assert_eq!(evidence, [("memory", "0..5")]),
                    3 => assert_eq!(evidence, [("", "amount=25")]),
                    _ => assert!(evidence.is_empty()),
                }
                if id <= 2 {
                    assert_eq!(*memory.0.lock().unwrap(), old)
                }
                Ok(())
            };
            assert_eq!(
                host.place_with(MessageId(id), &Pick(&check, &|| true), &restore)
                    .await
                    .unwrap(),
                Placement::Recorded
            );
            let (_, request, reset) = replay(&key(), host.session.items().unwrap()).unwrap();
            match id {
                1 => assert_eq!(*memory.0.lock().unwrap(), ["0..5"]),
                2 => {
                    assert_eq!(*memory.0.lock().unwrap(), ["0..5", "6..9"]);
                    for format in [Format::Messages, Format::Responses] {
                        assert!(
                            wire(&requests[0], format, "test")
                                .unwrap()
                                .is_continued_by(&wire(&request, format, "test").unwrap())
                        );
                    }
                    host.shorten(Shortened {
                        cut: host.session.items().unwrap().last().unwrap().seq,
                        summary: "summary".into(),
                        views: vec![],
                        from: vec![],
                        notes: vec![Note {
                            text: "amount=25".into(),
                            seen: Seen::ModelOnly,
                            from: vec![SourceRef {
                                id: "line".into(),
                                revision: 3,
                            }],
                        }],
                        anchors: Default::default(),
                        reason: "limit".into(),
                        marked: false,
                    })
                    .await
                    .unwrap();
                }
                3 => {
                    assert_eq!(reset, Some(Reset::Shortened));
                    assert_eq!(*memory.0.lock().unwrap(), ["0..5"]);
                    host.session
                        .record(Entry::Withdrawn {
                            source: SourceRef {
                                id: "line".into(),
                                revision: 3,
                            },
                        })
                        .await
                        .unwrap();
                }
                _ => {
                    assert_eq!(reset, Some(Reset::Withdrawn));
                    assert!(memory.0.lock().unwrap().is_empty());
                    assert!(
                        !request
                            .messages
                            .iter()
                            .flat_map(|m| &m.blocks)
                            .any(|b| matches!(b, Block::Text(s) if s.contains("..")))
                    );
                }
            }
            requests.push(request);
        }
    }

    #[tokio::test]
    async fn selected_recall_retries_from_recorded_notes_and_keeps_its_budget_on_reopen() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        struct Recall(Memory, AtomicUsize, usize);
        impl Plug<Heard> for Recall {
            fn name(&self) -> &str {
                "moirai.heard"
            }

            fn at<'a>(
                &'a self,
                input: &'a HeardIn,
                cx: &'a Cx,
            ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
                Box::pin(async move {
                    // The collector advanced its view before delivery failed.
                    let notes = self.0.at(input, cx).await?;
                    if self.1.fetch_add(1, SeqCst) < self.2 {
                        return Err(PlugError("delivery failed".into()));
                    }
                    Ok(notes)
                })
            }
        }

        for (failures, counts) in [(1, &[1][..]), (4, &[3, 4, 4][..])] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("journal");
            let memory = Memory::default();
            let dispatcher = Dispatcher::new(Plugs {
                heard: vec![Box::new(Recall(memory.clone(), 0.into(), failures))],
                declared: vec![(
                    "moirai.heard".into(),
                    Declaration {
                        required: Some(Required::engine("Moirai").order(1)),
                        recalls: true,
                    },
                )],
                ..Default::default()
            })
            .unwrap();
            let restore = |_: &SessionKey, notes: &[(String, Note)]| {
                *memory.0.lock().unwrap() = notes.iter().map(|(_, n)| n.text.clone()).collect();
            };
            open(&path).await.record(words(1)).await.unwrap();
            for (attempt, &expected) in counts.iter().enumerate() {
                let mut session = open(&path).await;
                let result = SessionOutlets {
                    session: &mut session,
                    plugs: &dispatcher,
                    cancel: &Cancel::default(),
                }
                .place_with(MessageId(1), &Pick(&|_| Ok(()), &|| true), &restore)
                .await;
                let items = session.items().unwrap();
                assert_eq!(
                    items
                        .iter()
                        .filter(|i| matches!(i.event, Entry::PlugFailed { .. }))
                        .count(),
                    expected
                );
                if attempt + 1 == counts.len() {
                    assert_eq!(result, Ok(Placement::Recorded));
                    assert_eq!(*memory.0.lock().unwrap(), ["0..5"]);
                    break;
                }
                assert_eq!(result, Err(Error::Unavailable(crate::Module::MOIRAI)));
                assert!(memory.0.lock().unwrap().is_empty());
                assert!(
                    !items
                        .iter()
                        .any(|i| matches!(i.event, Entry::Placed(_) | Entry::Note(..)))
                );
            }
        }
    }

    #[tokio::test]
    async fn live_placement_only_advances_recall_after_a_durable_append() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal");
        let moved = dir.path().join("offline");
        let memory = Memory::default();
        let cursor = memory.clone();
        let dispatcher = memory
            .dispatcher()
            .with_delivery_restore(move |key, notes| cursor.restore(key, notes));
        let cancel = Cancel::default();
        let mut session = open(&path).await;
        session.record(words(1)).await.unwrap();
        std::fs::rename(&path, &moved).unwrap();
        let result = SessionOutlets {
            session: &mut session,
            plugs: &dispatcher,
            cancel: &cancel,
        }
        .place(MessageId(1))
        .await;
        assert!(matches!(result, Err(Error::Record(StoreError::Unsure(_)))));
        drop(session);
        assert!(memory.0.lock().unwrap().is_empty());
        std::fs::rename(&moved, &path).unwrap();
        let mut session = open(&path).await;
        for id in [1, 3] {
            if id == 3 {
                session.record(words(id)).await.unwrap();
            }
            SessionOutlets {
                session: &mut session,
                plugs: &dispatcher,
                cancel: &cancel,
            }
            .place(MessageId(id))
            .await
            .unwrap();
            assert_eq!(*memory.0.lock().unwrap(), ["0..5", "6..9"]);
            assert_eq!(
                session
                    .items()
                    .unwrap()
                    .iter()
                    .filter(|i| matches!(i.event, Entry::Note(..)))
                    .count(),
                2
            );
        }
    }

    #[tokio::test]
    async fn cancellation_and_failed_append_leave_the_same_range_available_on_reopen() {
        for stop in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("journal");
            let moved = dir.path().join("moved");
            let memory = Memory::default();
            let dispatcher = memory.dispatcher();
            let restore = |key: &SessionKey, notes: &[(String, Note)]| memory.restore(key, notes);
            let mut session = open(&path).await;
            session.record(words(1)).await.unwrap();
            let cancel = Cancel::default();
            let interrupt = |_: &[(String, Note)]| {
                if stop {
                    cancel.cancel()
                } else {
                    std::fs::rename(&path, &moved).unwrap()
                }
                Ok(())
            };
            let result = SessionOutlets {
                session: &mut session,
                plugs: &dispatcher,
                cancel: &cancel,
            }
            .place_with(MessageId(1), &Pick(&interrupt, &|| true), &restore)
            .await;
            drop(session);
            if stop {
                assert_eq!(result, Err(Error::Cancelled));
            } else {
                assert!(matches!(result, Err(Error::Record(StoreError::Unsure(_)))));
                std::fs::rename(&moved, &path).unwrap();
            }
            assert!(memory.0.lock().unwrap().is_empty());
            let mut session = open(&path).await;
            let outcome = SessionOutlets {
                session: &mut session,
                plugs: &dispatcher,
                cancel: &Cancel::default(),
            }
            .place_with(MessageId(1), &Pick(&|_| Ok(()), &|| true), &restore)
            .await
            .unwrap();
            assert_eq!(outcome, Placement::Recorded);
            assert_eq!(*memory.0.lock().unwrap(), ["0..5"]);
        }
    }

    #[tokio::test]
    async fn shortening_requests_and_changed_audiences_leave_words_pending() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = open(&dir.path().join("journal")).await;
        let memory = Memory::default();
        let dispatcher = memory.dispatcher();
        let restore = |key: &SessionKey, notes: &[(String, Note)]| memory.restore(key, notes);
        let mut host = SessionOutlets {
            session: &mut session,
            plugs: &dispatcher,
            cancel: &Cancel::default(),
        };
        host.session.record(words(1)).await.unwrap();
        let compact = Pick(&|_| Err(NeedsCompaction), &|| true);
        assert_eq!(
            host.place_with(MessageId(1), &compact, &restore)
                .await
                .unwrap(),
            Placement::NeedsCompaction
        );
        assert!(memory.0.lock().unwrap().is_empty());
        let accept = Pick(&|_| Ok(()), &|| true);
        assert_eq!(
            host.place_with(MessageId(1), &accept, &restore)
                .await
                .unwrap(),
            Placement::Recorded
        );
        let pending = words(2);
        host.session.record(pending.clone()).await.unwrap();
        let allowed = std::sync::atomic::AtomicBool::new(true);
        use std::sync::atomic::Ordering::SeqCst;
        let may_read = || allowed.load(SeqCst);
        let revoke = |_: &[(String, Note)]| {
            allowed.store(false, SeqCst);
            Ok(())
        };
        for _ in 0..2 {
            // First lose access during selection, then retry without it.
            assert_eq!(
                host.place_with(MessageId(2), &Pick(&revoke, &may_read), &restore)
                    .await
                    .unwrap(),
                Placement::UnavailableHistory
            );
        }
        assert_eq!(host.session.items().unwrap().last().unwrap().event, pending);
    }

    struct Lasting(Vec<Note>);
    impl Plug<Shortening> for Lasting {
        fn name(&self) -> &str {
            "lasting"
        }
        fn at<'a>(
            &'a self,
            _: &'a ShorteningIn,
            _: &'a Cx,
        ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
            Box::pin(async { Ok(self.0.clone()) })
        }
    }

    #[tokio::test]
    async fn repeated_cuts_keep_each_standing_note_once_with_its_sources() {
        let note = |text: &str, id: &str| Note {
            text: text.into(),
            from: vec![SourceRef {
                id: id.into(),
                revision: 1,
            }],
            seen: Seen::ModelOnly,
        };
        let long = "가".repeat(BESIDE_SUMMARY);
        let [fact, gone, task] = [
            note("fact", "record:1"),
            note("gone", "record:2"),
            note("open", "record:3"),
        ];
        let dispatcher = Dispatcher::new(Plugs {
            shortening: vec![Box::new(Lasting(vec![
                note(&long, "record:4"),
                gone.clone(),
                task.clone(),
                fact.clone(),
                fact.clone(),
            ]))],
            ..Default::default()
        })
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut session = open(&dir.path().join("journal")).await;
        let mut host = SessionOutlets {
            session: &mut session,
            plugs: &dispatcher,
            cancel: &Cancel::default(),
        };
        let mut expected = vec![task.clone(), gone.clone(), fact.clone()];
        for cut in 0..3 {
            if cut == 1 {
                let source = gone.from[0].clone();
                let withdrawn = Entry::Withdrawn { source };
                host.session.record(withdrawn).await.unwrap();
                expected.retain(|n| *n != gone);
            }
            let seq = host.session.items().unwrap().last().unwrap().seq;
            if cut == 2 {
                // Still in the messages after the cut.
                let shown = Entry::Note("memory".into(), fact.clone());
                host.session.record(shown).await.unwrap();
                expected.retain(|n| *n != fact);
            }
            host.shorten(Shortened {
                cut: seq,
                summary: "handoff".into(),
                views: vec![],
                from: vec![],
                notes: vec![task.clone()],
                anchors: Default::default(),
                reason: "limit".into(),
                marked: false,
            })
            .await
            .unwrap();
            let Entry::Shortened(s) = &host.session.items().unwrap().last().unwrap().event else {
                panic!("expected a cut");
            };
            assert_eq!(s.notes, expected, "cut {cut}");
        }
        // A collector sees what stands beside the summary.
        host.session.record(words(1)).await.unwrap();
        let seen = Mutex::new(vec![]);
        let accept = Pick(&|_| Ok(()), &|| true);
        let placed = host
            .place_with(MessageId(1), &accept, &|_, notes| {
                *seen.lock().unwrap() = notes.to_vec();
            })
            .await
            .unwrap();
        assert_eq!(placed, Placement::Recorded);
        assert_eq!(
            *seen.lock().unwrap(),
            [(String::new(), task), ("memory".into(), fact)]
        );
    }

    #[tokio::test]
    async fn a_withdrawn_message_requires_rebuilding_its_summary_before_metering() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = open(&dir.path().join("journal")).await;
        let dispatcher = Dispatcher::new(Plugs::default()).unwrap();
        let mut host = SessionOutlets {
            session: &mut session,
            plugs: &dispatcher,
            cancel: &Cancel::default(),
        };
        let arrival = host.session.record(words(1)).await.unwrap();
        let source = host.session.line_source(&arrival, 0);
        host.place(MessageId(1)).await.unwrap();
        host.shorten(Shortened {
            cut: host.session.items().unwrap().last().unwrap().seq,
            summary: "ask 1".into(),
            views: vec![],
            from: vec![],
            notes: vec![],
            anchors: Default::default(),
            reason: "limit".into(),
            marked: false,
        })
        .await
        .unwrap();
        host.session
            .record(Entry::Withdrawn { source })
            .await
            .unwrap();
        host.session.record(words(2)).await.unwrap();
        let outcome = host
            .place_with(MessageId(2), &Pick(&|_| Ok(()), &|| true), &|_, _| {})
            .await
            .unwrap();
        assert_eq!(outcome, Placement::UnavailableHistory);
        crate::host::history::prepare(host.session, None, |_| async {
            Ok("Rebuilt summary".into())
        })
        .await
        .unwrap();
        assert_eq!(
            host.place_with(MessageId(2), &Pick(&|_| Ok(()), &|| true), &|_, _| {})
                .await
                .unwrap(),
            Placement::Recorded
        );
    }
}
