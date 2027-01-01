// SPDX-License-Identifier: AGPL-3.0-only
//! What the parts do with rows that came back from a backup.
use crate::{clock::Clock, delivery::Deliveries};
use psys_outlets::{
    BoxFuture,
    rows::{RowError, RowStore, Settle},
};
use psys_types::At;

/// Settles the clock and the deliveries. Give it to a store that can
/// be restored, such as `PgStore` in `psys-ledger-pg`.
///
/// - What was still to be sent may have gone out since the backup. The store's ledger
///   of attempts tells, and what it never saw can go out now. Without such a ledger
///   each becomes [`State::Uncertain`](crate::delivery::State::Uncertain).
/// - Schedules go on with their next slot.
/// - Approvals stay as they were, open or given, so nobody is asked again. The ledger
///   already keeps a message from going out twice, and a core looks up what became of
///   an act that it started.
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
            Ok(())
        })
    }
}
