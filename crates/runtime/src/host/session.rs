// SPDX-License-Identifier: MIT
//! Bind dispatch to the current session writer. The session owner retains
//! the lock, the loop, policy decisions and the scheduling of notifications.
use super::dispatch::{Dispatcher, Failure, Notes, Report};
use super::history::{Gone, known, survives};
use psyche_outlets::{Cancel, Json, outlets::*, store::StoreError};
use psyche_record::{Session, Store};
use psyche_types::{
    Call, Entry, Item, Kind, MessageId, Opening as Settings, SessionKey, Shortened,
};
use std::collections::HashSet;

// Names are unique across the assembly. Each success contributes one
// contiguous group, separated from the next turn by at least Placed.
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
    AmbiguousNoteNames,
    Cancelled,
    Sequence,
    Record(StoreError),
}
impl From<StoreError> for Error {
    fn from(value: StoreError) -> Self {
        Self::Record(value)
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
    let (required, optional) = tokio::join!(
        plugs.instructing(input(), cancel),
        plugs.opening_notes(input(), cancel)
    );
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let optional = optional?;
    let Some(parts) = required.value else {
        return Err(Error::Instructions(
            required
                .failures
                .into_iter()
                .chain(optional.failures)
                .collect(),
        ));
    };
    for (_, part) in parts {
        settings.fixed.push_str(&part.fixed);
        settings.tail.push_str(&part.session);
    }
    let mut batch = vec![Entry::Opened(Box::new(settings))];
    batch.extend(failures(optional.failures));
    add_notes(&mut batch, optional.value);
    Ok(batch)
}

impl<S: Store> SessionOutlets<'_, S> {
    /// Check when binding a dispatcher to a writer. Only the writer knows
    /// which names would become indistinguishable after a restart.
    pub fn validate_names(&self) -> Result<(), Error> {
        let mut names = HashSet::new();
        if self
            .plugs
            .note_names()
            .all(|name| names.insert(self.session.stored_text(name)))
        {
            Ok(())
        } else {
            Err(Error::AmbiguousNoteNames)
        }
    }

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
        self.validate_names()?;
        if !self.session.items()?.is_empty() {
            return Ok(());
        }
        let batch = opening_batch(self.session.key(), self.plugs, self.cancel, settings).await?;
        self.session.record_batch(batch).await?;
        Ok(())
    }

    /// The owner records Words at arrival, even while waiting for tools.
    pub async fn place(&mut self, id: MessageId) -> Result<(), Error> {
        self.validate_names()?;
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
        psyche_model::replay::replay(self.session.key(), &items).map_err(|_| Error::Sequence)?;
        if self.parent()?.is_some() {
            if self.cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            self.session.record(Entry::Placed(id)).await?;
            return Ok(());
        }
        let report = self
            .plugs
            .heard_groups(input, self.cancel, self.session)
            .await?;
        let mut batch = failures(report.failures);
        if self.cancel.is_cancelled() {
            self.session.record_batch(batch).await?;
            return Err(Error::Cancelled);
        }
        batch.push(Entry::Placed(id));
        let gone = known(&items);
        for (name, notes) in report.value {
            if notes.is_empty() {
                continue;
            }
            let stored_name = self.session.stored_text(&name);
            let last = previous(&items, &stored_name, &gone);
            if last.len() == notes.len()
                && last.iter().zip(&notes).all(|(old, new)| {
                    old.seen == new.seen
                        && old.from == new.from
                        && old.text == self.session.stored_text(&new.text)
                })
            {
                continue;
            }
            for note in notes {
                batch.push(Entry::Note(name.clone(), note));
            }
        }
        self.session.record_batch(batch).await?;
        Ok(())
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
        self.validate_names()?;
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
        self.shorten_with(summary, Vec::new()).await
    }

    pub(crate) async fn shorten_with(
        &mut self,
        mut summary: Shortened,
        mut batch: Vec<Entry>,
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
            summary
                .notes
                .extend(report.value.into_iter().map(|(_, n)| n));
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
