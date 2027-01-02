// SPDX-License-Identifier: AGPL-3.0-only
//! Delivery receipts in the recovery ledger, which no restore takes back.
use psys_outlets::{
    BoxFuture,
    commit::Unsure,
    delivery::{Attempts, Receipts, Sent, Stage, Standing},
};
use psys_storage::recovery::{self, Error, Ledger};
use std::{io, time::Duration};

/// Restoring an older backup rolls the seat back and leaves this alone, so a
/// promise that went out before the restore never goes out again.
pub struct LedgerReceipts(pub Ledger);

// The ledger's own words. They name no message.
fn unsure(error: Error) -> Unsure {
    Unsure(error.to_string())
}

impl Receipts for LedgerReceipts {
    fn once(&self, key: &str, send: &mut dyn FnMut() -> io::Result<()>) -> Result<Sent, Unsure> {
        let mut started = false;
        let result = self.0.dispatch(key, || {
            started = true;
            send()
        });
        match result {
            Ok(()) => Ok(Sent::Now),
            Err(Error::AlreadyDelivered) => Ok(Sent::Before),
            // That it began says nothing about whether it arrived.
            Err(Error::AlreadyStarted) => Ok(Sent::Unconfirmed),
            Err(_) if started => Ok(Sent::Unconfirmed),
            Err(error) => Err(unsure(error)),
        }
    }
}

/// The attempts of one store's deliveries in the recovery ledger.
pub struct LedgerAttempts {
    ledger: Ledger,
    store: String,
}

impl LedgerAttempts {
    /// `store` keeps the deliveries of one store apart from those of another. Use
    /// the same name after a restore.
    #[must_use]
    pub fn new(ledger: Ledger, store: impl Into<String>) -> Self {
        Self {
            ledger,
            store: store.into(),
        }
    }

    /// The name under which the ledger keeps a delivery. Stored, so it never changes.
    #[must_use]
    pub fn key(&self, id: &str) -> String {
        format!("delivery/{}:{}/{id}", self.store.len(), self.store)
    }

    /// Where the ledger keeps what this ID names. It is the proof of an entry that is
    /// no delivery, so that earlier versions read the ledger as before. Stored too.
    fn content_key(&self, id: &str) -> String {
        format!("content/{}:{}/{id}", self.store.len(), self.store)
    }

    /// Another program holds the ledger for moments, or for the whole of a restore.
    async fn patient<T>(&self, work: impl Fn(&Ledger) -> Result<T, Error>) -> Result<T, Unsure> {
        for _ in 0..40 {
            match work(&self.ledger) {
                Err(Error::Busy) => tokio::time::sleep(Duration::from_millis(50)).await,
                done => return done.map_err(unsure),
            }
        }
        Err(unsure(Error::Busy))
    }
}

impl Attempts for LedgerAttempts {
    fn standing<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Option<Standing>, Unsure>> {
        Box::pin(async move {
            let key = self.key(id);
            let found = self.patient(|log| log.standing(&key)).await?;
            Ok(found.map(|(attempt, stage)| Standing {
                attempt,
                stage: match stage {
                    recovery::Stage::Planned => Stage::Planned,
                    recovery::Stage::Dispatching => Stage::Dispatching,
                    recovery::Stage::Uncertain => Stage::Uncertain,
                    recovery::Stage::Delivered(proof) => Stage::Delivered(proof),
                    recovery::Stage::Failed { retry_ms } => Stage::Failed { retry_ms },
                },
            }))
        })
    }

    fn content<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Option<String>, Unsure>> {
        Box::pin(async move {
            let key = self.content_key(id);
            let found = self.patient(|log| log.standing(&key)).await?;
            Ok(found.and_then(|(_, stage)| match stage {
                recovery::Stage::Delivered(content) => Some(content),
                _ => None,
            }))
        })
    }

    fn name<'a>(&'a self, id: &'a str, content: &'a str) -> BoxFuture<'a, Result<(), Unsure>> {
        Box::pin(async move {
            let key = self.content_key(id);
            let named = recovery::Stage::Delivered(content.into());
            self.patient(|log| log.record(&key, 1, named.clone())).await
        })
    }

    fn begin<'a>(&'a self, id: &'a str, attempt: u32) -> BoxFuture<'a, Result<(), Unsure>> {
        Box::pin(async move {
            let key = self.key(id);
            self.patient(|log| log.begin(&key, attempt)).await
        })
    }

    fn record<'a>(
        &'a self,
        id: &'a str,
        attempt: u32,
        stage: Stage,
    ) -> BoxFuture<'a, Result<(), Unsure>> {
        Box::pin(async move {
            let key = self.key(id);
            let stage = match stage {
                Stage::Planned => recovery::Stage::Planned,
                Stage::Dispatching => recovery::Stage::Dispatching,
                Stage::Uncertain => recovery::Stage::Uncertain,
                Stage::Delivered(proof) => recovery::Stage::Delivered(proof),
                Stage::Failed { retry_ms } => recovery::Stage::Failed { retry_ms },
            };
            self.patient(|log| log.record(&key, attempt, stage.clone()))
                .await
        })
    }
}
