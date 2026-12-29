// SPDX-License-Identifier: AGPL-3.0-only
use psyche_outlets::{
    BoxFuture, Store,
    store::{Opened, StoreError, Writer},
};
use psyche_types::{Json, SessionKey};

pub struct PausedStore<S>(pub S);

// FileStore's workers run outside Tokio. Keep a blocking task alive for just
// the borrowed operation so the paused clock can't jump to an unrelated timer.
fn during_io<'a, T: Send + 'a>(io: BoxFuture<'a, T>) -> BoxFuture<'a, T> {
    Box::pin(async move {
        let (done, wait) = tokio::sync::oneshot::channel();
        let worker = tokio::task::spawn_blocking(move || wait.blocking_recv());
        let result = io.await;
        done.send(()).unwrap();
        worker.await.unwrap().unwrap();
        result
    })
}

impl<S: Store> Store for PausedStore<S> {
    fn open(&self, key: SessionKey) -> BoxFuture<'_, Result<Opened, StoreError>> {
        during_io(self.0.open(key))
    }

    fn append<'a>(
        &'a self,
        writer: &'a mut Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        during_io(self.0.append(writer, after, lines))
    }
}
