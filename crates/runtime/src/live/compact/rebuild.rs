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
        let view = match history::inspect(&mut self.session, seat)
            .await
            .map_err(failure)?
        {
            history::Preparation::Ready(ready) => return Ok(ready),
            history::Preparation::Rebuild(view) => view,
        };
        self.end_early().await?;
        let replacement = self.rebuild(&view, seat).await?;
        view.finish(&mut self.session, seat, replacement)
            .await
            .map_err(failure)
    }

    async fn rebuild(
        &mut self,
        view: &history::Rebuild,
        seat: Option<&dyn Commit>,
    ) -> Result<Shortened, Error> {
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
        if let Some(limit) = route.and_then(|r| r.profile.max_output) {
            base.max_output = limit;
        }
        let measure = |s: &str| (s.len() as u64).div_ceil(4) + 8;
        let available = window
            .saturating_sub(budget(window, &base).reserve)
            .saturating_sub(estimate(&base) + measure(HANDOFF));
        let mut saved = self
            .session
            .rebuild_progress(view.target)
            .filter(|_| view.fresh.is_empty())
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
                    return Ok(summary);
                }
                Step::Ask(piece) => piece,
            };
            loop {
                let request = prompt(&base, view, &gone, &piece)?;
                let report = self.ask_piece(format, request).await?;
                view.verify(seat).await.map_err(failure)?;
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
                    .map_err(failure);
            }
        }
    }

    async fn ask_piece(&mut self, format: Format, request: Request) -> Result<Report, Error> {
        let journal = self.session.items()?;
        let earlier = journal
            .iter()
            .filter(|i| matches!(&i.event, Entry::Used(r) if r.beside()));
        let send = self.attempt(
            journal,
            Call {
                summary: true,
                format,
                used: estimate(&request),
                request,
                reset: Some(Reset::Withdrawn),
                number: Receipt::BESIDE,
                attempt: earlier.count() as u64 + 1,
            },
        );
        let mut report = send.send(Cancel::default(), |_| {}).await;
        self.receipt(&mut report).await?;
        self.check_health()?;
        if self.stop.token.is_cancelled() {
            return Err(forget::stopped());
        }
        Ok(report)
    }
}
