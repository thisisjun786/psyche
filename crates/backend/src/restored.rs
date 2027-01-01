// SPDX-License-Identifier: AGPL-3.0-only
//! What the parts do with rows that came back from a backup.
#[cfg(feature = "channel")]
use crate::delivery::Deliveries;
use crate::{approval, clock::Clock};
use psys_outlets::{
    BoxFuture,
    rows::{RowError, RowStore, Settle},
};
use psys_types::At;

/// Settles the clock, the deliveries and the approvals. Give it to a store that can
/// be restored, such as `PgStore` in `psys-ledger-pg`.
///
/// - What was still to be sent may have gone out since the backup. The store's ledger
///   of attempts tells, and what it does not know becomes
///   [`State::Uncertain`](crate::delivery::State::Uncertain).
///   A build without the feature `channel` refuses such rows, because it cannot tell.
/// - Schedules go on with their next slot.
/// - Open questions come back. A given permission goes, because its act may have run.
///   The core asks again.
#[derive(Clone, Copy, Debug, Default)]
pub struct Restored;

impl Settle for Restored {
    fn settle<'a>(
        &'a self,
        store: &'a dyn RowStore,
        now: At,
    ) -> BoxFuture<'a, Result<(), RowError>> {
        Box::pin(async move {
            #[cfg(feature = "channel")]
            Deliveries::new(store).settle_restored(now).await?;
            // Opening the store would count them as settled, and a later build with the
            // feature could send them again.
            #[cfg(not(feature = "channel"))]
            if !store.scan(crate::OPEN).await?.is_empty() {
                return Err(RowError::Invalid(
                    "the backup holds open deliveries: build with the feature channel",
                ));
            }
            Clock::new(store).settle_restored(now).await?;
            approval::settle_restored(store).await?;
            Ok(())
        })
    }
}
