// SPDX-License-Identifier: AGPL-3.0-only
//! What the parts do with rows that came back from a backup.
use crate::{approval, clock::Clock, delivery::Deliveries};
use psys_outlets::{
    BoxFuture,
    rows::{RowError, RowStore, Settle},
};
use psys_types::At;

/// Settles the clock, the deliveries and the approvals. Give it to a store that can
/// be restored, such as `PgStore` in `psys-ledger-pg`.
///
/// - What was still to be sent may have gone out since the backup, so it becomes
///   [`State::Unknown`](crate::delivery::State::Unknown).
/// - Schedules go on with their next slot.
/// - Open questions and given permissions go. The core asks again.
#[derive(Clone, Copy, Debug, Default)]
pub struct Restored;

impl Settle for Restored {
    fn settle<'a>(
        &'a self,
        store: &'a dyn RowStore,
        now: At,
    ) -> BoxFuture<'a, Result<(), RowError>> {
        Box::pin(async move {
            Deliveries::new(store).settle_restored(now).await?;
            Clock::new(store).settle_restored(now).await?;
            approval::settle_restored(store).await?;
            Ok(())
        })
    }
}
