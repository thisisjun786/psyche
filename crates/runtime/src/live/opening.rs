// SPDX-License-Identifier: AGPL-3.0-only
use super::{driver::Driver, workers::Workers, *};
use crate::host::session::opening_batch;
use psys_session_journal::Session;
use psys_types::{At, Cancel, Entry, Item};

#[path = "recovery.rs"]
mod recovery;

/// The settings that hold now, after every recorded change of the model.
#[must_use]
pub fn current(original: &Opening, items: &[Item]) -> Opening {
    let mut actual = original.clone();
    for item in items {
        if let Entry::ModelChanged {
            model,
            format,
            effort,
            thinking,
            ..
        } = &item.event
        {
            actual.model.clone_from(model);
            actual.format = *format;
            actual.effort.clone_from(effort);
            actual.thinking.clone_from(thinking);
        }
    }
    actual
}

fn settings(
    original: &Opening,
    items: &[Item],
    mut supplied: Opening,
    [fixed, tail]: [usize; 2],
) -> Result<(), Error> {
    let actual = current(original, items);
    supplied.tools.sort_by(|a, b| a.name.cmp(&b.name));
    macro_rules! compare {($($f:ident),*)=>{$(if actual.$f!=supplied.$f{return Err(Error::Setting(stringify!($f)))} )*};}
    compare!(max_output, tools, lane, shape, grant, parent);
    // A child keeps the model it opened with. The host may resolve the same
    // hint differently after a restart.
    if actual.parent.is_none() {
        compare!(format, model, effort, thinking);
    }
    // A legacy child may still have workers to reconcile. Its old instructions
    // are never replayed to a model (see Job::drive).
    if actual.parent.is_some() {
        return Ok(());
    }
    let (Some(caller_fixed), Some(caller_tail)) =
        (actual.fixed.get(..fixed), actual.tail.get(..tail))
    else {
        return Err(Error::Invalid("invalid instruction lengths"));
    };
    let supplied = (supplied.fixed.as_str(), supplied.tail.as_str());
    let recorded = (actual.fixed.as_str(), actual.tail.as_str());
    if supplied != (caller_fixed, caller_tail) && supplied != recorded {
        return Err(Error::Setting("instructions"));
    }
    Ok(())
}

fn remaining_retry_ms(
    items: &[Item],
    run_id: RunId,
    failures: u64,
    waited: impl Fn(At) -> u64,
) -> u64 {
    // Replay already counted the failure. Older journals can lack its marker.
    let fallback = crate::retry_ms(failures.saturating_sub(1), None);
    for item in items.iter().rev().filter(|item| item.run == run_id) {
        let delay = match item.event {
            Entry::Retrying { after_ms, .. } => crate::retry_ms(0, Some(after_ms)),
            Entry::Loop(psys_loop::Event::Failed { .. }) => fallback,
            _ => continue,
        };
        return delay.saturating_sub(waited(item.at));
    }
    fallback
}

pub(super) struct Deferred {
    clean: bool,
}

impl Driver {
    pub(super) async fn resume_deferred(&mut self) -> Result<Status, Error> {
        let Some(restart) = &self.deferred else {
            return Ok(Status::Late);
        };
        let items = self.session.items()?.to_vec();
        if self.run.retry {
            self.delay = remaining_retry_ms(&items, self.session.run(), self.run.fails, |at| {
                self.app.parts.plugs.waited_ms(at)
            });
        }
        // Failed recovery still owns a crash, not a clean park. Keep the
        // marker through reconciliation and the last health check.
        self.resume(&items, None, restart.clean).await?;
        self.check_health()?;
        self.deferred = None;
        Ok(Status::Taken)
    }

    pub(super) async fn open(
        app: Icarus,
        key: SessionKey,
        opening: Opening,
        how: How,
        first: Option<(String, Delivery)>,
        feed: Feed,
        stop: Arc<StopSignal>,
    ) -> Result<Self, Error> {
        let parts = &app.parts;
        if opening.affinity.owner != key.owner {
            return Err(Error::Setting("owner"));
        }
        if opening.parent.is_some() != app.child {
            return Err(Error::Invalid("child sessions require their parent"));
        }
        let cancel = Cancel::default();
        // A required plug can fail. Resolve explicit creation before an
        // exclusive store factory reserves the session name.
        let creation = if how == How::Create {
            Some(opening_batch(&key, &parts.plugs, &cancel, opening.clone()).await?)
        } else {
            None
        };
        // The synchronous factory can create a file and sync its directory
        // before Store::open starts. Drop cancels a still-queued reservation.
        let mut pending = tokio::task::JoinSet::new();
        let factory = parts.clone();
        let requested = key.clone();
        pending.spawn_blocking(move || (factory.sessions)(&requested));
        let journal = pending
            .join_next()
            .await
            .expect("one session factory")
            .map_err(|_| Error::Failure("Could not open session storage.".into()))??;
        let session = Session::open(key.clone(), RunId(1), &parts.gate, journal.clone())
            .await?
            .with_arrival(app.arrival());
        let mut session = parts.plugs.on_clock(session);
        let opened = session.read().len() as u64;
        let items = session.items()?.to_vec();
        let limits = opening.grant.limits.effective();
        let mut run_id = RunId(1);
        let mut active = false;
        let mut held = None;
        let mut caller_bytes = None;
        let caller;
        if let Some(first) = items.first() {
            if how == How::Create {
                return Err(Error::Exists);
            }
            let Entry::Opened(saved) = &first.event else {
                return Err(Error::Invalid("missing opening"));
            };
            caller = session.caller_bytes()?;
            settings(saved, &items, opening, caller)?;
            run_id = items.last().map_or(first.run, |item| item.run);
            if app.child {
                // A continued child gives each call a run of its own.
                let earlier = app.task_sources.len().saturating_sub(1) as u64;
                let wanted = RunId(first.run.0.saturating_add(earlier));
                if run_id.0.checked_add(1) == Some(wanted.0)
                    && items
                        .iter()
                        .any(|i| i.run == run_id && matches!(i.event, Entry::Ended { .. }))
                {
                    run_id = wanted;
                }
                if run_id != wanted {
                    return Err(Error::Invalid("child does not match start"));
                }
            }
            active = items
                .iter()
                .rev()
                .take_while(|i| i.run == run_id)
                .any(|i| matches!(i.event, Entry::Words(_) | Entry::Loop(_)));
            let end = items
                .iter()
                .rev()
                .find(|i| i.run == run_id && matches!(i.event, Entry::Ended { .. }));
            if !app.child
                && end.is_some_and(|i| {
                    matches!(
                        i.event,
                        Entry::Ended {
                            answer: Some(_),
                            ..
                        }
                    )
                })
                && Publication::pending(session.read(), run_id)
            {
                held = Some(Vec::new());
            } else if !app.child && end.is_some() {
                run_id = RunId(
                    run_id
                        .0
                        .checked_add(1)
                        .ok_or(Error::Invalid("run id exhausted"))?,
                );
                active = false;
            }
            if active {
                // A crash can leave a dependency note without its arrival. A fork
                // can keep the arrival without the note. Prefer the first accepted
                // words when the host recorded their dependency atomically.
                let mut started_without_world = false;
                if !app.child
                    && !app.health.required().contains(&Module::CRADLE)
                    && let Some(first) = items
                        .iter()
                        .find(|item| item.run == run_id && matches!(item.event, Entry::Words(_)))
                {
                    match session.arrival(first)?.and_then(|a| a.world_required) {
                        None => {} // Older hosts recorded only the dependency note.
                        Some(false) => started_without_world = true,
                        Some(true) => return Err(Error::Unavailable(Module::CRADLE)),
                    }
                }
                for line in session
                    .read()
                    .iter()
                    .rev()
                    .filter(|line| line.0.contains(psys_session_journal::arrival::REQUIRES))
                {
                    let raw: serde_json::Value = serde_json::from_str(&line.0)
                        .map_err(|_| Error::Invalid("invalid journal metadata"))?;
                    if raw["run"] == run_id.0
                        && let Some(part) = raw["note"].as_str().and_then(Module::from_marker)
                        && !(part == Module::CRADLE && started_without_world)
                        && !app.health.required().contains(&part)
                    {
                        return Err(Error::Unavailable(part));
                    }
                }
            }
            if run_id != session.run() {
                session.enter_run(&key, run_id, &parts.gate)?;
            }
        } else {
            if how == How::Resume {
                return Err(Error::Missing);
            }
            caller = [opening.fixed.len(), opening.tail.len()];
            let batch = match creation {
                Some(entries) => entries,
                None => opening_batch(&key, &parts.plugs, &cancel, opening).await?,
            };
            // Plugs append their instructions after the caller's own.
            if let Some(Entry::Opened(saved)) = batch.first()
                && [saved.fixed.len(), saved.tail.len()] != caller
            {
                caller_bytes = Some(caller);
            }
            session.record_batch(batch).await?;
        }
        let bounds = psys_loop::Limits {
            // A program proposes calls in turns, but no model answers them, so a
            // limit on answers says nothing about it.
            turns: match app.script {
                Some(_) => u64::MAX,
                None => limits.turns,
            },
            retries: limits.retries,
            deaths: limits.deaths,
            all_deaths: limits.all_deaths,
        };
        let (run, clean) = recovery::restore(bounds, &mut session, &items).await?;
        let delay = if run.retry {
            remaining_retry_ms(&items, run_id, run.fails, |at| parts.plugs.waited_ms(at))
        } else {
            0
        };
        let workers = app
            .hands
            .clone()
            .map(|tools| Workers::new(tools, app.above.clone()));
        let mut d = Self {
            app,
            session,
            journal,
            caller,
            run,
            opened,
            feed,
            active,
            deferred: None,
            held,
            workers,
            children: Default::default(),
            tasks: Default::default(),
            timeout: std::time::Duration::from_millis(limits.ms),
            cancel,
            stop,
            queue: Default::default(),
            inbox: Default::default(),
            flight: None,
            program: None,
            unstarted: Default::default(),
            cut_receipt: None,
            summary: None,
            early: None,
            quotes: None,
            parent_filter: None,
            waiting: None,
            compact: None,
            wake: None,
            answer: items.iter().rev().find_map(|i| match &i.event {
                Entry::Answer { answer, .. }
                    if i.run == run_id && answer.end == Some(psys_types::Stop::Done) =>
                {
                    Some(super::stream::visible(
                        &mut answer.blocks.clone(),
                        String::new(),
                    ))
                }
                _ => None,
            }),
            trouble: None,
            refused: Default::default(),
            allowed: Default::default(),
            projector: Default::default(),
            // Opening publishes the entire history once, including any stop
            // completed below. Suppress incremental publication until then.
            published: u64::MAX,
            delay,
            closing: false,
            notices: None,
            told: opened,
            // The last run may have ended with a stop that nobody could confirm.
            unsure: items
                .iter()
                .rev()
                .find_map(|i| match &i.event {
                    Entry::Loop(psys_loop::Event::Go) => Some(false),
                    Entry::Ended { why, .. } => Some(why == "StillRunning"),
                    _ => None,
                })
                .unwrap_or_default(),
            purged: 0,
            first: None,
            rest: None,
        };
        // Only a worker that exhausted its retries owes a probe. If a crash
        // left no failure count, recheck every declared worker. An inline
        // engine is not among them, since nothing could report for it.
        if d.held.is_some() && !d.needs_repair() {
            d.held = Some(d.worker_counts().map(|(part, _)| part).collect());
        }
        let finished = d.app.child
            && items
                .iter()
                .any(|i| i.run == run_id && matches!(i.event, Entry::Ended { .. }));
        if finished {
            d.active = false;
        } else if active && !d.app.child && !d.app.parts.auto_resume {
            if first.is_some() {
                return Err(Error::Busy);
            }
            d.deferred = Some(Deferred { clean });
        } else {
            let first = first.filter(|_| !d.app.child || !d.active);
            d.resume(&items, first, clean).await?;
        }
        if opened > 0 {
            d.record_withdrawals().await?;
        }
        let dedicated_worker = opened == 0 && d.app.child && d.app.dedicated;
        d.journal
            .commit_open(opened, caller_bytes, dedicated_worker)
            .await?;
        if opened > 0 {
            d.purge_withdrawals().await?;
        }
        Ok(d)
    }
    pub(super) fn publish_open(&mut self) -> Result<usize, Error> {
        let items = self.session.items()?;
        self.feed.follow(items);
        let history = self.projector.advance(items, self.session.read());
        let start = history
            .iter()
            .take_while(|e| e.seq.is_some_and(|n| n <= self.opened))
            .count();
        // Stopping leftover children during opening can report their calls
        // before this history. `start` counts only recorded events, so put
        // those reports right after it, where new readers begin.
        let early = std::mem::take(&mut self.feed.log.lock().expect("event log").kept);
        let mut history = history.into_iter();
        for e in history.by_ref().take(start) {
            self.feed.push(e)
        }
        for (_, e) in early {
            self.feed.push(e)
        }
        for e in history {
            self.feed.push(e)
        }
        self.published = self.session.read().len() as u64;
        for item in items.iter().filter(|i| i.run == self.session.run()) {
            if let Entry::Question { id, .. } = item.event
                && !items.iter().any(|i| {
                    i.run == item.run && matches!(i.event,Entry::QuestionClosed{id:q,..} if q==id)
                })
            {
                let event = self
                    .feed
                    .log
                    .lock()
                    .expect("event log")
                    .kept
                    .iter()
                    .find(|(_, e)| e.seq == Some(item.seq))
                    .map(|(_, e)| e.clone());
                if let Some(e) = event {
                    self.feed.push(e)
                }
            }
        }
        Ok(start)
    }
}
