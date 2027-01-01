// SPDX-License-Identifier: AGPL-3.0-only
//! Rebuild a withdrawn handoff on the session writer, before the next send.
use super::*;
use crate::compact::{
    HANDOFF,
    fold::{Fold, FoldError, Piece, Step},
};
use crate::live::{delegation, forget, model::Call, opening};
use psys_types::{Cancel, output::Display};

fn failure(error: history::Error) -> Error {
    match error {
        history::Error::Source(_) => Error::Unavailable(crate::Module::Mnemosyne),
        history::Error::Store(error) => Error::Store(error),
        other => Error::Failure(format!("request preparation failed: {other:?}")),
    }
}

fn invalid(error: FoldError) -> Error {
    Error::Failure(format!("cannot rebuild summary: {error:?}"))
}

fn words(text: &str) -> ConversationItem {
    ConversationItem {
        role: Role::User,
        blocks: vec![Block::Text(text.into())],
    }
}

fn prompt(
    base: &Request,
    view: &history::Rebuild,
    gone: &[SourceRef],
    piece: &Piece<'_>,
) -> Result<Request, Error> {
    let mut request = base.clone();
    if let Some(previous) = piece.previous() {
        request.messages.push(words(previous));
    }
    let mut lines = piece.items();
    let first = lines.next().expect("nonempty fold piece");
    let last = lines.last().unwrap_or(first);
    let items = &view.items;
    let prefix = &items[..items.partition_point(|i| i.seq <= last)];
    let narrowed = Shortened {
        views: piece.views().to_vec(),
        marked: true,
        ..view.previous.clone()
    };
    let display = Display::new(None, Some(&narrowed));
    let messages = psys_outlets::replay::original_messages(prefix, first, gone, &display)
        .map_err(|e| failure(e.into()))?;
    request.messages.extend(messages);
    let mut instruction = HANDOFF.to_owned();
    if let Some(notice) = piece.notice() {
        instruction.push('\n');
        instruction.push_str(notice);
    }
    request.messages.push(words(&instruction));
    Ok(request)
}

impl Driver {
    pub(super) async fn prepared_request(
        &mut self,
        seat: Option<&dyn Commit>,
    ) -> Result<(Format, Request, Option<Reset>), Error> {
        loop {
            let view = match history::inspect(&mut self.session, seat)
                .await
                .map_err(failure)?
            {
                history::Preparation::Ready(ready) => return Ok(ready),
                history::Preparation::Rebuild(view) => view,
            };
            self.end_early().await?;
            if let Some(replacement) = self.rebuild(&view, seat).await? {
                let ready = view
                    .finish(&mut self.session, seat, replacement)
                    .await
                    .map_err(failure)?;
                // A withdrawal can arrive while saving the last piece or
                // publishing the cut. Do not hand out that stale request.
                tokio::select! {
                    biased;
                    change = self.inbox.withdrawal() => self.interrupt_rebuild(change).await?,
                    () = std::future::ready(()) => return Ok(ready),
                }
            }
            self.sync_withdrawals(None).await?;
        }
    }

    async fn rebuild(
        &mut self,
        view: &history::Rebuild,
        seat: Option<&dyn Commit>,
    ) -> Result<Option<Shortened>, Error> {
        let items = &view.items;
        let gone: Vec<_> = view.gone.iter().cloned().collect();
        let costs = Costs::originals(items);
        let fold = Fold::new(items, &gone, |i| costs.item(i)).map_err(invalid)?;
        let key = self.session.key();
        let settings = delegation::settings(items)?;
        let open = opening::current(settings, items);
        let first = Item {
            event: Entry::Opened(Box::new(open)),
            ..items[0]
        };
        let (format, mut base, _) = replay(key, &[first]).map_err(|e| failure(e.into()))?;
        base.shape = None;
        let route = self.app.parts.summary_for(key);
        let window = self
            .app
            .parts
            .context_window
            .or_else(|| route.as_ref().and_then(|r| r.window))
            .or_else(|| self.app.window(key, &base.model))
            .unwrap_or(USUAL_WINDOW);
        if let Some(limit) = route.as_ref().and_then(|r| r.profile.max_output) {
            base.max_output = limit;
        }
        let measure = |s: &str| (s.len() as u64).div_ceil(4) + 8;
        let available = window
            .saturating_sub(budget(window, &base).reserve)
            .saturating_sub(estimate(&base) + measure(HANDOFF));
        // The session can reopen with a different summary route but no
        // ModelChanged entry. Only its own receipt identifies a saved piece.
        let model = route.as_ref().map_or(&base.model, |r| &r.profile.model);
        let connection = route
            .as_ref()
            .and_then(|r| {
                r.separate
                    .or_else(|| self.app.link.as_ref().map(|l| l.home))
            })
            .unwrap_or(format);
        let mut saved = self
            .session
            .rebuild_progress(view.target)
            .filter(|_| view.fresh.is_empty())
            .filter(|i| {
                let before = items.partition_point(|j| j.seq < i.seq);
                matches!(items[..before].last().map(|j| &j.event), Some(Entry::Used(r))
                    if r.beside() && r.reset == Some(Reset::Withdrawn)
                        && &r.model == model && r.format == connection)
            })
            .filter(|i| {
                !items.iter().any(|j| {
                    j.seq > i.seq
                        && matches!(
                            j.event,
                            Entry::Withdrawn { .. } | Entry::ModelChanged { .. }
                        )
                })
            })
            .map(|i| i.event.clone());
        loop {
            let mut piece = match fold
                .estimated(saved.as_ref(), available, measure)
                .map_err(invalid)?
            {
                Step::Done(mut summary) => {
                    if summary.summary.trim().is_empty() {
                        summary.summary = "Earlier notes withdrawn.".into();
                    }
                    return Ok(Some(summary));
                }
                Step::Ask(piece) => piece,
            };
            loop {
                let request = prompt(&base, view, &gone, &piece)?;
                let Some(report) = self.ask_piece(format, request, route.clone()).await? else {
                    return Ok(None);
                };
                match view.verify(seat).await {
                    Ok(()) => {}
                    Err(history::Error::Changed) => return Ok(None),
                    Err(error) => return Err(failure(error)),
                }
                if report.error == Some(ModelError::TooLong) {
                    match piece.too_long() {
                        Ok(smaller) => {
                            piece = smaller;
                            continue;
                        }
                        Err(FoldError::TooLong { .. }) => {}
                        Err(error) => return Err(invalid(error)),
                    }
                } else if report.error.is_none()
                    && report.answer.end == Some(Stop::Done)
                    && !report.text.trim().is_empty()
                {
                    let progress = piece.finish(report.text, &gone).map_err(invalid)?;
                    saved = Some(self.session.record(progress).await?.event);
                    break;
                }
                return view
                    .summarize(self.session.key(), |messages| {
                        std::future::ready(Ok(extract(&messages)))
                    })
                    .await
                    .map(Some)
                    .map_err(failure);
            }
        }
    }

    async fn interrupt_rebuild(
        &mut self,
        change: Option<(SourceRef, crate::live::Reply<()>)>,
    ) -> Result<(), Error> {
        let Some((source, reply)) = change else {
            // Let the driver drain through the queued stop or close.
            self.stop.token.cancel();
            return Err(forget::stopped());
        };
        self.withdraw(source, reply).await
    }

    async fn ask_piece(
        &mut self,
        format: Format,
        request: Request,
        summary: Option<crate::live::SummaryModel>,
    ) -> Result<Option<Report>, Error> {
        let journal = self.session.items()?;
        let earlier = journal
            .iter()
            .filter(|i| matches!(&i.event, Entry::Used(r) if r.beside()));
        let send = self.attempt(
            journal,
            Call {
                summary,
                format,
                used: estimate(&request),
                request,
                reset: Some(Reset::Withdrawn),
                number: Receipt::BESIDE,
                attempt: earlier.count() as u64 + 1,
            },
        );
        let cancel = Cancel::default();
        let sent = send.send(cancel.clone(), |_| {});
        tokio::pin!(sent);
        let mut report = tokio::select! {
            biased;
            withdrawal = self.inbox.withdrawal() => {
                cancel.cancel();
                let mut interrupted = sent.await;
                self.receipt(&mut interrupted).await?;
                self.interrupt_rebuild(withdrawal).await?;
                return Ok(None);
            }
            report = &mut sent => report,
        };
        self.receipt(&mut report).await?;
        self.check_health()?;
        if self.stop.token.is_cancelled() {
            return Err(forget::stopped());
        }
        Ok(Some(report))
    }
}
