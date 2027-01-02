// SPDX-License-Identifier: AGPL-3.0-only
mod cost;
mod early;
mod pieces;
mod quotes;
mod rebuild;

use self::cost::Costs;
use super::{Commit, Error, driver::Driver, stream::Report};
use crate::compact::{Accepted, Budget, Recovery, Reduction, Trigger, plan, recover};
use crate::host::history;
pub use cost::estimate;
pub(super) use early::{Early, Step};
use psys_loop::{Do, Event as Input};
use psys_outlets::replay::replay;
use psys_types::{
    Block, ConversationItem, Entry, Format, Item, ModelError, Receipt, Request, Reset, Role,
    Shortened, SourceRef, Stop,
};
pub(super) use quotes::Quotes;
use quotes::Scored;
use std::{borrow::Cow, collections::BTreeSet};

// Work backwards so a long opening cannot crowd out the last exchange.
// Never turn signed blocks, call arguments or images into instructions.
fn extract(messages: &[ConversationItem]) -> String {
    let mut remaining = 1024usize;
    let mut excerpts = Vec::new();
    'history: for message in messages.iter().rev() {
        for block in message.blocks.iter().rev() {
            let (label, text) = match block {
                Block::Text(text) => match message.role {
                    Role::User => ("User", text),
                    Role::Assistant => ("Assistant", text),
                },
                Block::Result { text, .. } => ("Result", text),
                Block::Call { .. } | Block::Media { .. } | Block::Opaque { .. } => continue,
            };
            if text.trim().is_empty() {
                continue;
            }
            let framing = label.len() + 2 + usize::from(!excerpts.is_empty());
            let most = (remaining - framing).min(256);
            // A failed call names its cause last.
            let part = if matches!(block, Block::Result { error: true, .. }) {
                &text[text.ceil_char_boundary(text.len().saturating_sub(most))..]
            } else {
                &text[..text.floor_char_boundary(most)]
            };
            excerpts.push(format!("{label}: {part}"));
            remaining -= framing + part.len();
            if remaining < 16 {
                break 'history;
            }
        }
    }
    if excerpts.is_empty() {
        return "Earlier exchange omitted.".into();
    }
    excerpts.reverse();
    excerpts.join("\n")
}

fn sources(prefix: &[Item]) -> Vec<SourceRef> {
    let mut gone = BTreeSet::new();
    let mut from = BTreeSet::new();
    for item in prefix {
        match &item.event {
            Entry::Withdrawn { source } => {
                gone.insert(source);
            }
            Entry::Shortened(s) => {
                from.extend(&s.from);
                from.extend(s.notes.iter().flat_map(|n| &n.from));
            }
            Entry::Note(_, note) => from.extend(&note.from),
            _ => {}
        }
    }
    from.difference(&gone).copied().cloned().collect()
}

impl Driver {
    /// Exact words first, then open work, each within its part of `chars`. The
    /// plugs share what is left. Every kind of cut goes through here.
    fn keep_beside(
        &self,
        summary: &mut Shortened,
        scored: Option<Scored>,
        chars: usize,
    ) -> Result<(), Error> {
        let choose = self.app.parts.excerpts.as_ref();
        // A child gets no notes, see `shorten_with`.
        if !self.app.child && (choose.is_some() || scored.is_some()) {
            let mut items = self.session.items()?.to_vec();
            history::Withdrawals::project(&self.session, &mut items);
            let source = |item: &Item, part| self.session.line_source(item, part);
            let mut room = chars / 4;
            if let Some(choose) = choose {
                let notes = choose(crate::compact::ExcerptsIn {
                    items: &items,
                    cut: summary.cut,
                    chars: room,
                    source: &source,
                });
                room = crate::compact::keep_excerpts(summary, notes, &items, room);
            }
            if let Some(scored) = scored {
                let notes = scored.notes(
                    &items,
                    summary.cut,
                    room,
                    &source,
                    self.app.parts.outline.as_deref(),
                );
                crate::compact::keep_excerpts(summary, notes, &items, room);
            }
        }
        self.preserve_work(summary, chars / 2)
    }

    // Every cut replaces prior notes, including a local extract after a
    // refused recovery. Ask the host for still-open work at the final frontier.
    // What does not fit is counted, never a reason to end the session.
    fn preserve_work(&self, summary: &mut Shortened, chars: usize) -> Result<(), Error> {
        let (room, work) = self.open_work()?;
        crate::compact::keep_unfinished(summary, work, room, chars);
        Ok(())
    }

    /// Characters that verbatim notes may take beside a summary. They never
    /// use up what the cut just freed.
    fn beside_summary(&self, overflow: bool) -> Result<usize, Error> {
        let items = self.session.items()?;
        let opened = super::delegation::settings(items)?;
        let model = super::opening::current(opened, items).model;
        Ok(match self.app.window(self.session.key(), &model) {
            Some(window) => usize::try_from(window / 8)
                .unwrap_or(usize::MAX)
                .min(crate::host::session::BESIDE_SUMMARY),
            // The window is unknown and was just exceeded.
            None if overflow => crate::host::session::BESIDE_SUMMARY / 4,
            None => crate::host::session::BESIDE_SUMMARY,
        })
    }

    pub(super) async fn shorten(&mut self, words: String) -> Result<(), Error> {
        if self.active {
            return Err(Error::Busy);
        }
        let items = self.session.items()?;
        let cut = items.last().ok_or(Error::Missing)?.seq;
        let anchors = crate::compact::outstanding(items);
        // A result that stays for unfinished work stays as short as it was.
        let views = crate::compact::views(items, cut, &anchors, false)
            .map_err(|e| Error::Failure(format!("cannot shorten: {e:?}")))?;
        let mut summary = Shortened {
            summary: words + crate::compact::notice(items, &views),
            views,
            cut,
            from: sources(items),
            notes: vec![],
            anchors,
            reason: "requested".into(),
            marked: true,
        };
        let chars = self.beside_summary(false)?;
        self.keep_beside(&mut summary, None, chars)?;
        self.replace(summary, vec![], chars).await?;
        // These words are the summary the person wants.
        self.compact = None;
        Ok(())
    }

    /// Put the summary in place, and drop what programs kept before its cut.
    async fn replace(
        &mut self,
        summary: Shortened,
        batch: Vec<Entry>,
        chars: usize,
    ) -> Result<(), crate::host::session::Error> {
        let cut = summary.cut;
        self.outlets().shorten_with(summary, batch, chars).await?;
        if !self.app.child {
            self.app.shelf.lock().expect("shelf").shorten(cut);
        }
        self.quotes = None;
        // It would replace text that this cut has already replaced.
        self.discard_early();
        Ok(())
    }

    pub(super) async fn request(&mut self) -> Result<(Format, Request, Option<Reset>), Error> {
        self.check_storage().await?;
        self.sync_withdrawals(None).await?;
        let seat = self.storage(self.stop.token.clone());
        self.prepared_request(seat.as_ref().map(|seat| seat as &dyn Commit))
            .await
            .map_err(|error| match &seat {
                Some(seat) => seat.cause(error),
                None => error,
            })
            .map(|(format, mut request, reset)| {
                // A file that this model gets only by name must not count as one.
                let reads = self.app.model(self.session.key()).reads(&request.model);
                psys_outlets::media::admit(&mut request.messages, reads);
                (format, request, reset)
            })
    }
}

pub(super) fn plan_summary(
    (app, session): (&super::Icarus, &psys_types::SessionKey),
    compacted: bool,
    items: &[Item],
    request: Request,
    asked: Option<&str>,
) -> Result<(Request, Option<Summary>), Error> {
    let known = app.window(session, &request.model);
    // A person can ask for a summary even if nobody knows the window.
    let Some(window) = known.or(asked.map(|_| USUAL_WINDOW)) else {
        return Ok((request, None));
    };
    let trigger = match asked {
        Some(focus) => Trigger::Manual { focus },
        None => Trigger::Automatic {
            used: Costs::new(items).used(items, &request),
        },
    };
    let Some(reduction) = reduce(compacted, items, budget(window, &request), trigger)? else {
        return Ok((request, None));
    };
    let prompt = reduction
        .request(&request)
        .ok_or(Error::Invalid("missing summary prompt"))?;
    Ok((prompt, Some(Summary::Automatic(reduction))))
}

/// Where a cut would go now, if one is due and would help.
fn reduce(
    compacted: bool,
    items: &[Item],
    budget: Budget,
    trigger: Trigger<'_>,
) -> Result<Option<Reduction>, Error> {
    // A cut is durable before the next send. PowerOn, retries and the
    // post-cut Ready do not themselves create more conversation work. The
    // person can always ask, or a message that is too long would stay for good.
    let asked = matches!(trigger, Trigger::Manual { .. });
    if !asked && (compacted || !new_work(items)) {
        return Ok(None);
    }
    let costs = Costs::apart(items);
    // The newest group always survives a cut. That has to be what the person
    // just said, so the list of running children after it does not count here.
    let words = items
        .iter()
        .rposition(|i| matches!(i.event, Entry::Placed(_)))
        .unwrap_or_default();
    let listed = items[words..]
        .iter()
        .position(|i| matches!(&i.event, Entry::Note(name, _) if name == super::actions::RUNNING));
    let planned = match listed {
        Some(at) => Cow::Owned([&items[..words + at], &items[words + at + 1..]].concat()),
        None => Cow::Borrowed(items),
    };
    match plan(&planned, (budget, trigger), |i| costs.item(i)) {
        Ok(reduction) => Ok(reduction),
        Err(crate::compact::Error::NoProgress) => Ok(None),
        Err(e) => Err(Error::Failure(format!("cannot plan shortening: {e:?}"))),
    }
}

impl Driver {
    pub(super) async fn recover_length(&mut self, attempt: u64) -> Result<(), Error> {
        let (format, _, reset) = self.request().await?;
        let mut items = self.session.items()?.to_vec();
        history::Withdrawals::project(&self.session, &mut items);
        // The receipt and cut share a batch. A crash can leave the reducer
        // waiting for Compacted even though the writer already synced both.
        if synced_recovery(&items, self.session.run()) {
            return self
                .input(Input::Compacted {
                    attempt,
                    success: true,
                })
                .await;
        }
        let Some((through, accepted, receipt)) = self.accepted(&items)? else {
            return self.no_room(attempt).await;
        };
        // The rejected suffix is never sent to the summarizer. The accepted
        // front may still fit with the short prompt. If admission is denied,
        // the original length refusal permits local recovery.
        let prior = Accepted {
            through,
            request: &accepted,
            room: u64::MAX,
        };
        let recovery = recover(&items, Some(prior), cost::message)
            .map_err(|e| Error::Failure(format!("cannot recover context: {e:?}")))?;
        let Some(prompt) = recovery.request().cloned() else {
            return self.no_room(attempt).await;
        };
        self.discard_early();
        self.quote(recovery.through)?;
        let summary = Summary::Overflow(Box::new(recovery), receipt);
        let used = prompt_tokens(&items, &prompt, Some(&summary));
        let Some(summary) = self.fold_first(summary, &prompt, used)? else {
            return Ok(());
        };
        self.summary = Some(summary);
        self.launch_model(format, prompt, reset, Some(&items))?;
        Ok(())
    }

    fn accepted(&self, items: &[Item]) -> Result<Option<(u64, Request, Receipt)>, Error> {
        // Used and Answer are committed together. Ready alone can precede
        // an automatic cut, and late results may arrive before the receipt.
        for (index, item) in items.iter().enumerate().rev() {
            match &item.event {
                Entry::Withdrawn { .. } | Entry::Shortened(_) | Entry::ModelChanged { .. } => break,
                Entry::Answer {
                    answer,
                    request,
                    attempt,
                } if matches!(answer.end, Some(Stop::Done | Stop::Calls)) => {
                    let Some((used, before)) = items[..index].split_last() else {
                        break;
                    };
                    let Entry::Used(receipt) = &used.event else {
                        break;
                    };
                    if (receipt.request, receipt.attempt) != (*request, *attempt) {
                        break;
                    }
                    let Some(front) = before.iter().rposition(|i| {
                        matches!(
                            i.event,
                            Entry::Loop(Input::Ready { .. })
                                | Entry::Shortened(_)
                                | Entry::ModelChanged { .. }
                        )
                    }) else {
                        break;
                    };
                    let (_, request, _) =
                        replay(self.session.key(), &items[..=front]).map_err(|e| {
                            Error::Failure(format!("cannot replay accepted request: {e:?}"))
                        })?;
                    return Ok(Some((items[front].seq, request, (**receipt).clone())));
                }
                _ => {}
            }
        }
        Ok(None)
    }

    async fn no_room(&mut self, attempt: u64) -> Result<(), Error> {
        self.failure("The current request exceeds the model context and no earlier exchange can be shortened safely.".into());
        self.input(Input::Compacted {
            attempt,
            success: false,
        })
        .await
    }

    pub(super) async fn finish_summary(
        &mut self,
        summary: Summary,
        mut report: Report,
    ) -> Result<(), Error> {
        let attempt = self.run.attempt;
        let (mut summary, mut pieces) = match summary {
            Summary::Folded(summary, pieces) => (*summary, Some(*pieces)),
            whole => (whole, None),
        };
        let overflow = matches!(summary, Summary::Overflow(..));
        if let Err(error) = self.sync_withdrawals(None).await
            && !self.stopping(&error)
        {
            return Err(error);
        }
        if self.stop.token.is_cancelled() {
            self.cut_receipt = report.receipt;
            return Ok(());
        }
        let unavailable = match &report.error {
            Some(ModelError::BudgetDeferred(reason)) => {
                Some(super::EventKind::SummaryDeferred(*reason))
            }
            Some(ModelError::Refused(_) | ModelError::Fatal(_)) if self.app.parts.summarizes() => {
                Some(super::EventKind::SummaryUnavailable)
            }
            _ => None,
        };
        let out = unavailable.is_some();
        if let Some(event) = unavailable {
            self.feed.transient(self.session.run(), event);
            if !overflow {
                return self.send_unshortened(report).await;
            }
            // The original foreground length refusal authorizes local recovery.
            // Keep any actual summary receipt, never invent one on deferral.
            report.error = Some(ModelError::TooLong);
        }
        // A change in history invalidates summary text, never a provider wait.
        if let Some(error) = report.error.take_if(|e| !matches!(e, ModelError::TooLong)) {
            if !overflow
                && matches!(
                    error,
                    ModelError::Later { .. } | ModelError::MalformedStream(_)
                )
                && !self.run.can_retry()
            {
                return self.send_unshortened(report).await;
            }
            let failed = self.model_failure(error);
            let entries = report
                .receipt
                .into_iter()
                .map(|r| Entry::Used(Box::new(r)))
                .collect();
            return self.transition(failed, entries).await;
        }
        let mut items = self.session.items()?.to_vec();
        history::Withdrawals::project(&self.session, &mut items);
        let through = *summary.through();
        // Unplaced arrivals remain queued in the reducer and are not inputs.
        if items
            .iter()
            .rev()
            .take_while(|i| i.seq > through)
            .any(|i| match &i.event {
                Entry::Words(_) => false,
                // One given up for this summary can end while it is made.
                Entry::Used(receipt) => !receipt.beside(),
                _ => true,
            })
        {
            self.receipt(&mut report).await?;
            self.queue.push_back(if overflow {
                Do::Compact { attempt }
            } else {
                Do::CallModel { attempt }
            });
            return Ok(());
        }
        // What a summary in parts has read, and what it has not.
        let mut rest = None;
        let said = report.error.is_none()
            && report.answer.end == Some(Stop::Done)
            && !report.text.trim().is_empty();
        let long = report.error.is_some() && !out;
        match &mut pieces {
            Some(pieces) if said => pieces.read(std::mem::take(&mut report.text)),
            Some(pieces) if long => pieces.refused(),
            // The estimate allowed the whole, and the model did not. An accepted
            // request that is refused now keeps its one attempt.
            None if long && !overflow => pieces = self.pieces(&summary, true)?,
            _ => {}
        }
        if (said || long)
            && let Some(mut parts) = pieces.take()
        {
            if let Some(next) = parts.ask() {
                self.receipt(&mut report).await?;
                // This receipt is no change to what the summary covers.
                let last = self.session.items()?.last().ok_or(Error::Missing)?.seq;
                *summary.through() = last;
                return self.launch_piece(summary, parts, next);
            }
            let (read, unread) = parts.end();
            match read {
                Some(text) if unread.is_empty() => report.text = text,
                read => {
                    report.error = Some(ModelError::TooLong);
                    rest = Some((read, unread));
                }
            }
        }
        let text = match report.error.take() {
            Some(ModelError::TooLong) => None,
            None if report.answer.end == Some(Stop::Done) && !report.text.trim().is_empty() => {
                Some(std::mem::take(&mut report.text))
            }
            _ if overflow => {
                self.receipt(&mut report).await?;
                return self.no_room(attempt).await;
            }
            _ => return self.send_unshortened(report).await,
        };
        let local = text.is_none();
        let mut shortened = match summary {
            Summary::Automatic(r) => {
                const NOTICE: &str =
                    "Summary exceeded the context limit. Details are missing here.";
                let summary = text.unwrap_or_else(|| NOTICE.into());
                r.finish(Some(summary), vec![])
                    .map_err(|_| Error::Invalid("empty summary"))?
            }
            Summary::Folded(..) => return Err(Error::Invalid("nested summary")),
            Summary::Overflow(r, _) => r
                .finish(text.ok_or(ModelError::TooLong), vec![])
                .map_err(|_| Error::Invalid("invalid recovery summary"))?,
        };
        if local {
            // Extract only from the omitted prefix. Later withdrawals must
            // still apply, even if the note itself lies before this cut.
            let (read, unread) = match rest {
                Some(rest) => rest,
                None => (
                    None,
                    pieces::front(self.session.key(), items, shortened.cut)?,
                ),
            };
            for text in read.into_iter().chain([extract(&unread)]) {
                shortened.summary.push('\n');
                shortened.summary.push_str(&text);
            }
        }
        let batch = report
            .receipt
            .into_iter()
            .map(|r| Entry::Used(Box::new(r)))
            .collect();
        if !self.commit_cut(shortened, batch, overflow).await? {
            return Ok(());
        }
        if overflow {
            self.input(Input::Compacted {
                attempt,
                success: true,
            })
            .await?;
        } else {
            self.queue.push_back(Do::CallModel { attempt });
        }
        Ok(())
    }

    /// Record a finished summary with everything that stays beside it. False if
    /// a stop came first, which leaves the conversation as it was.
    async fn commit_cut(
        &mut self,
        mut shortened: Shortened,
        batch: Vec<Entry>,
        overflow: bool,
    ) -> Result<bool, Error> {
        let chars = self.beside_summary(overflow)?;
        let scored = match self.quotes.take() {
            // Its time ran beside the summary, so this rarely waits.
            Some(quotes) => tokio::select! {
                biased;
                () = self.stop.token.cancelled() => {
                    // The summary is lost, but its call is paid for.
                    for entry in batch {
                        if let Entry::Used(receipt) = entry {
                            self.cut_receipt = Some(*receipt);
                        }
                    }
                    return Ok(false);
                }
                scored = quotes.scores() => scored,
            },
            None => None,
        };
        self.keep_beside(&mut shortened, scored, chars)?;
        match self.replace(shortened, batch, chars).await {
            Err(crate::host::session::Error::Cancelled) if self.stop.token.is_cancelled() => {
                return Ok(false);
            }
            result => result?,
        }
        self.compact = None;
        Ok(true)
    }

    async fn send_unshortened(&mut self, mut report: Report) -> Result<(), Error> {
        self.compact = None;
        self.receipt(&mut report).await?;
        // Bypass planning once. An actual length refusal can still trigger Compact.
        let (format, request, reset) = self.request().await?;
        self.launch_model(format, request, reset, None)?;
        Ok(())
    }
}

pub(super) enum Summary {
    Automatic(Reduction),
    Overflow(Box<Recovery>, Receipt),
    /// One of these in parts, for a model that cannot read the whole.
    Folded(Box<Summary>, Box<pieces::Pieces>),
}

impl Summary {
    /// The last item that it knows of.
    fn through(&mut self) -> &mut u64 {
        match self {
            Self::Automatic(r) => &mut r.through,
            Self::Overflow(r, _) => &mut r.through,
            Self::Folded(whole, _) => whole.through(),
        }
    }

    /// Whether the conversation can go on without it.
    pub(super) fn automatic(&self) -> bool {
        match self {
            Self::Automatic(_) => true,
            Self::Overflow(..) => false,
            Self::Folded(whole, _) => whole.automatic(),
        }
    }
}

// A local budget cut has no model receipt. For a masked reason recognize
// the writer's Used, PlugFailed*, Shortened batch as before.
fn synced_recovery(items: &[Item], run: psys_types::RunId) -> bool {
    let mut tail = items
        .iter()
        .rev()
        .take_while(|i| i.run == run && !matches!(i.event, Entry::Loop(Input::Failed { .. })));
    while let Some(i) = tail.next() {
        if matches!(&i.event, Entry::Shortened(s) if s.reason == "request too long") {
            return true;
        }
        if matches!(i.event, Entry::Shortened(_))
            && tail
                .clone()
                .find(|p| !matches!(p.event, Entry::PlugFailed { .. }))
                .is_some_and(|p| matches!(&p.event, Entry::Used(r) if !r.beside()))
        {
            return true;
        }
    }
    false
}

/// Assumed only for a summary the person asked for.
const USUAL_WINDOW: u64 = 200_000;
/// Kept free because prompt sizes are estimates.
const MARGIN: u64 = 4096;
/// Room for an answer beyond any thinking budget. With less than this the
/// answer would be cut, so a length refusal and a shorter prompt serve better.
const ANSWER: u64 = 4096;

/// Lower the output limit to the room its prompt leaves in the window.
///
/// The limit precedes the messages in the encoded request, so each new value
/// breaks the match with the cached prefix. Halving changes it only rarely.
/// Without room for an answer the limit stays, and a refusal starts recovery.
pub(super) fn fit_output(window: Option<u64>, used: u64, request: &mut Request) {
    let Some(window) = window.filter(|n| *n > 0) else {
        return;
    };
    let Some((room, least)) = room_to_answer(window, used, request) else {
        return;
    };
    let mut fitted = u64::from(request.max_output);
    while fitted > room {
        fitted = (fitted / 2).max(least);
    }
    // Never above the original limit, which is a u32.
    request.max_output = fitted as u32;
}

/// Tokens left for an answer and the least that one needs, if it has them.
fn room_to_answer(window: u64, used: u64, request: &Request) -> Option<(u64, u64)> {
    let room = window.saturating_sub(used).saturating_sub(MARGIN);
    let thinking = psys_outlets::thinking::budget(request.thinking.as_ref())
        .filter(|_| request.effort != "none")
        .map_or(0, u64::from);
    let least = u64::from(request.max_output).min(thinking + ANSWER);
    (room >= least).then_some((room, least))
}

/// Tokens that the files of one step can take. The fixed prompt and the answer
/// that called for them stay beside them even after everything else is cut,
/// and the next answer needs its room.
pub(super) fn room_for_files(
    key: &psys_types::SessionKey,
    items: &[Item],
    window: u64,
) -> Result<u64, Error> {
    let model = |item: &&Item| matches!(item.event, Entry::ModelChanged { .. });
    let front: Vec<_> = items
        .first()
        .into_iter()
        .chain(items.iter().rev().find(model))
        .cloned()
        .collect();
    let (_, request, _) = replay(key, &front).map_err(|_| Error::Invalid("invalid opening"))?;
    let answer = |item: &&Item| matches!(item.event, Entry::Answer { .. });
    let answer = items.iter().rev().find(answer);
    let used = cost::estimate(&request) + answer.map_or(0, |item| Costs::new(items).item(item));
    Ok(room_to_answer(window, used, &request).map_or(0, |(room, least)| room - least))
}

/// Estimate the prompt of a request about to be sent.
pub(super) fn prompt_tokens(items: &[Item], request: &Request, summary: Option<&Summary>) -> u64 {
    match summary {
        // This prompt stops at the last accepted input, not at the last item.
        Some(Summary::Overflow(_, accepted)) => psys_outlets::usage::total(accepted)
            .unwrap_or_else(|| Costs::new(&[]).used(&[], request)),
        // Nothing has measured a part yet.
        Some(Summary::Folded(..)) => estimate(request),
        _ => Costs::new(items).used(items, request),
    }
}

fn budget(window: u64, request: &Request) -> Budget {
    let mut budget = Budget::new(window);
    // Shorten before the output limit has to shrink, but never give up more
    // than half of a window for it. `fit_output` covers the rest.
    let output = u64::from(request.max_output) + MARGIN;
    budget.reserve = budget.reserve.max(output.min(window / 2));
    if budget.reserve >= window {
        budget.reserve = window / 2;
    }
    budget
}

fn new_work(items: &[Item]) -> bool {
    // A message that no model could take ended its run without an answer. What
    // the person says next can push it out of the way.
    let last = |found: fn(&Entry) -> bool| items.iter().rposition(|i| found(&i.event));
    let cut = last(|e| matches!(e, Entry::Shortened(_)));
    let ended = last(|e| matches!(e, Entry::Ended { .. }));
    if ended > cut && last(|e| matches!(e, Entry::Placed(_))) > ended {
        return true;
    }
    items
        .iter()
        .rev()
        .take_while(|i| !matches!(i.event, Entry::Shortened(_)))
        .any(|i| match &i.event {
            Entry::Answer { answer, .. } => matches!(answer.end, Some(Stop::Done | Stop::Calls)),
            _ => false,
        })
}

#[cfg(test)]
mod tests;
