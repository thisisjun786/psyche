// SPDX-License-Identifier: AGPL-3.0-only
//! Validate opening changes through Session before committing one Store batch.
//! No live command, launch or model send runs while the batch is open.
use super::*;
use tokio::sync::Mutex as AsyncMutex;

#[derive(Clone)]
pub(super) struct Journal {
    store: Arc<dyn Store>,
    state: Arc<AsyncMutex<State>>,
}

struct State {
    writer: Option<Writer>,
    opening: Option<Vec<Json>>,
}

impl Journal {
    pub(super) fn new(store: impl Store + 'static) -> Self {
        Self {
            store: Arc::new(store),
            state: Arc::new(AsyncMutex::new(State {
                writer: None,
                opening: Some(Vec::new()),
            })),
        }
    }

    pub(super) async fn commit_open(
        &self,
        after: u64,
        caller_bytes: Option<[usize; 2]>,
        dedicated_worker: bool,
    ) -> Result<(), StoreError> {
        let mut state = self.state.lock().await;
        let mut batch = state.opening.take().ok_or(StoreError::Taken)?;
        // Keep the boundaries on the opening envelope so forks retain them
        // even when the first entry is the entire copied history.
        if caller_bytes.is_some() || dedicated_worker {
            let first = batch.first_mut().ok_or(StoreError::Taken)?;
            let mut line: serde_json::Value =
                serde_json::from_str(&first.0).map_err(|_| StoreError::Damaged { seq: 1 })?;
            if let Some(lengths) = caller_bytes {
                line["caller_bytes"] = serde_json::json!(lengths);
            }
            if dedicated_worker {
                // Only new, separately assembled child openings have this provenance.
                line["dedicated_worker"] = true.into();
            }
            first.0 = line.to_string();
        }
        if !batch.is_empty() {
            let writer = state.writer.as_mut().ok_or(StoreError::Taken)?;
            let end = self.store.append(writer, after, &batch).await?;
            if end != after + batch.len() as u64 {
                return Err(StoreError::Unsure("unexpected opening sequence".into()));
            }
        }
        Ok(())
    }
}

impl Store for Journal {
    fn open(&self, key: SessionKey) -> BoxFuture<'_, Result<Opened, StoreError>> {
        Box::pin(async move {
            let mut state = self.state.lock().await;
            let mut opened = self.store.open(key).await?;
            // The underlying store retains the real fence across run changes.
            // A second run in the same opening must also see the staged end.
            if let Some(batch) = &state.opening {
                opened.lines.extend_from_slice(batch);
            }
            let token = opened.writer.take_token();
            state.writer = Some(std::mem::replace(&mut opened.writer, token));
            Ok(opened)
        })
    }

    fn append<'a>(
        &'a self,
        token: &'a mut Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            let mut state = self.state.lock().await;
            let State { writer, opening } = &mut *state;
            let writer = writer.as_mut().ok_or(StoreError::Taken)?;
            if token != writer {
                return Err(StoreError::Taken);
            }
            if let Some(batch) = opening {
                batch.extend_from_slice(lines);
                return Ok(after + lines.len() as u64);
            }
            self.store.append(writer, after, lines).await
        })
    }
}
