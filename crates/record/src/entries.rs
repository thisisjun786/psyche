// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Typed entries share the session sequence with starts and launch receipts.
use crate::{Session, Store, StoreError, codec};
use psyche_types::*;
use serde_json::{Value, json};
use std::collections::{HashSet, VecDeque};

struct State {
    children: ChildHistory,
    questions: HashSet<(RunId, QuestionId)>,
    closed: HashSet<(RunId, QuestionId)>,
    pending: VecDeque<String>,
}
impl State {
    fn check(&mut self, item: &Item) -> bool {
        match &item.event {
            Entry::Opened(_) => false,
            Entry::Question { id, .. } => self.questions.insert((item.run, *id)),
            Entry::QuestionClosed { id, .. } => {
                self.questions.contains(&(item.run, *id)) && self.closed.insert((item.run, *id))
            }
            Entry::ChildStarted(start) => self.children.start(start.clone()).is_ok(),
            Entry::ChildSettled(end) => {
                self.children.settle(end.clone()).is_ok()
                    && self.pending.pop_front().as_ref() == Some(&end.call_id)
            }
            Entry::ToolResult { id, text, view, .. } => {
                text.get(view.clone()).is_some() && self.pending.pop_front().as_ref() == Some(id)
            }
            Entry::Words(_) | Entry::Note(_, _) => self.pending.is_empty(),
            Entry::Answer { answer, .. } => {
                if !self.pending.is_empty() {
                    return false;
                }
                if answer.end == Some(Stop::Calls) {
                    for b in &answer.blocks {
                        if let Block::Call { id, .. } = b {
                            if id.is_empty() || self.pending.contains(id) {
                                return false;
                            }
                            self.pending.push_back(id.clone())
                        }
                    }
                    return !self.pending.is_empty();
                }
                true
            }
            Entry::Shortened(s) => s.cut < item.seq && !s.reason.is_empty(),
            Entry::ModelChanged { reason, .. } => !reason.is_empty(),
            Entry::Loop(_)
            | Entry::Withdrawn { .. }
            | Entry::Ended { .. }
            | Entry::Used(_)
            | Entry::Retrying { .. } => true,
        }
    }
}
fn validate(key: &SessionKey, items: &[Item]) -> Result<(), StoreError> {
    let Some(first) = items.first() else {
        return Ok(());
    };
    let bad = StoreError::Damaged { seq: 1 };
    let Entry::Opened(o) = &first.event else {
        return Err(bad);
    };
    if first.seq != 1
        || o.affinity.owner != key.owner
        || o.tools.windows(2).any(|t| t[0].name >= t[1].name)
        || o.parent
            .as_ref()
            .is_some_and(|p| p.grant != o.grant || p.parent.owner != key.owner)
    {
        return Err(bad);
    }
    let mut state = State {
        children: ChildHistory::new(key.clone(), o.grant.clone()),
        questions: HashSet::new(),
        closed: HashSet::new(),
        pending: VecDeque::new(),
    };
    for item in &items[1..] {
        if !state.check(item) {
            return Err(StoreError::Damaged { seq: item.seq });
        }
    }
    Ok(())
}
impl<S: Store> Session<S> {
    pub fn items(&self) -> Result<Vec<Item>, StoreError> {
        let mut items = vec![];
        for (index, line) in self.read().iter().enumerate() {
            let seq = index as u64 + 1;
            let bad = StoreError::Damaged { seq };
            let value: Value = serde_json::from_str(&line.0).map_err(|_| bad.clone())?;
            if let Some(raw) = value.get("item") {
                let item = codec::decode(raw).map_err(|e| match e {
                    StoreError::Damaged { .. } => bad.clone(),
                    other => other,
                })?;
                if item.seq != seq {
                    return Err(bad);
                }
                items.push(item);
            } else if !["allowed", "launched", "note"]
                .iter()
                .any(|k| value.get(k).is_some())
            {
                return Err(bad);
            }
        }
        validate(self.key(), &items)?;
        Ok(items)
    }
    /// Callers group parallel results by call order before appending. Refuse a
    /// misplaced result or intervening text instead of moving it during replay.
    pub async fn record(&mut self, event: Entry) -> Result<Item, StoreError> {
        let elapsed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| StoreError::Unsure("invalid clock".into()))?;
        self.record_at(
            At(elapsed
                .as_millis()
                .try_into()
                .map_err(|_| StoreError::Unsure("time overflow".into()))?),
            event,
        )
        .await
    }
    pub async fn record_at(&mut self, at: At, mut event: Entry) -> Result<Item, StoreError> {
        let mask = |s: &mut String| {
            *s = psyche_masking::file_content(&psyche_masking::exact(&self.hidden, s), false)
        };
        match &mut event {
            Entry::Opened(o) => o.tools.sort_by(|a, b| a.name.cmp(&b.name)),
            Entry::Note(_, n) => mask(&mut n.text),
            Entry::ToolResult { text, view, .. } => {
                mask(text);
                view.start = text.ceil_char_boundary(view.start);
                view.end = text.floor_char_boundary(view.end);
                if view.start > view.end {
                    view.start = view.end;
                }
            }
            Entry::ChildSettled(c) => mask(&mut c.result),
            Entry::Shortened(s) => {
                for n in &mut s.notes {
                    mask(&mut n.text)
                }
            }
            Entry::Loop(_)
            | Entry::Words(_)
            | Entry::Answer { .. }
            | Entry::Used(_)
            | Entry::Question { .. }
            | Entry::QuestionClosed { .. }
            | Entry::Withdrawn { .. }
            | Entry::ModelChanged { .. }
            | Entry::ChildStarted(_)
            | Entry::Retrying { .. }
            | Entry::Ended { .. } => {}
        }
        let item = Item {
            at,
            revision: 1,
            seq: self.read().len() as u64 + 1,
            run: self.run,
            event,
        };
        let data = codec::encode(&item);
        if codec::decode(&data).as_ref() != Ok(&item) {
            return Err(StoreError::Damaged { seq: item.seq });
        }
        let mut items = self.items()?;
        items.push(item.clone());
        validate(self.key(), &items)?;
        self.append(json!({"item":data})).await?;
        Ok(item)
    }
}
