// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Recall for one conversation, without repeating what it already shows.
use super::Mind;
use psyche_cognition::mind::claim::{Quote, Ref};
use psyche_outlets::BoxFuture;
use psyche_outlets::commit::RecordReader;
use psyche_outlets::outlets::{Cx, Heard, HeardIn, Plug, PlugError};
use psyche_record::Sessions;
use psyche_types::{Note, SessionKey};
use std::sync::Arc;

/// The engine can recall any ended run, including earlier runs of this very
/// session. Tell it before each message which lines the request still holds.
/// Reading the journal covers a reopened session, a later message and a
/// shortened history alike.
pub(super) struct CurrentTalk {
    pub engine: Mind,
    pub db: Sessions,
    pub seat: Arc<dyn RecordReader>,
}

impl CurrentTalk {
    async fn refresh(&self, input: &HeardIn) -> Result<(), PlugError> {
        let error = |e: String| PlugError(format!("cannot read this conversation: {e}"));
        let key = SessionKey {
            owner: input.owner.clone(),
            name: input.session.clone(),
        };
        let shown = self.db.shown(&key).map_err(|e| error(format!("{e:?}")))?;
        let mut notes: Vec<Note> = shown
            .notes
            .into_iter()
            .filter(|(plug, _)| plug.is_empty() || plug.starts_with("moirai."))
            .map(|(_, note)| note)
            .collect();
        // A withdrawn source takes its whole note out of the request, so its
        // other memories may return.
        let sources: Vec<_> = notes.iter().flat_map(|n| n.from.clone()).collect();
        let gone = psyche_runtime::host::fallen(self.seat.as_ref(), &sources)
            .await
            .map_err(|e| error(e.0))?;
        notes.retain(|n| n.from.iter().all(|source| !gone.contains(source)));
        let mut ranges = Vec::with_capacity(shown.lines.len());
        for (source, range) in &shown.lines {
            let byte = |at| u32::try_from(at).map_err(|_| error("line too long".into()));
            ranges.push(Quote {
                line: Ref::from(source),
                start: byte(range.start)?,
                end: byte(range.end)?,
            });
        }
        self.engine
            .show(&input.owner, &input.session, &notes, &ranges);
        Ok(())
    }
}

impl Plug<Heard> for CurrentTalk {
    fn name(&self) -> &str {
        Plug::<Heard>::name(&self.engine)
    }

    fn at<'a>(
        &'a self,
        input: &'a HeardIn,
        cx: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            self.refresh(input).await?;
            Plug::<Heard>::at(&self.engine, input, cx).await
        })
    }
}

#[cfg(test)]
mod tests;
