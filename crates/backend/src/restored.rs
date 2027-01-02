// SPDX-License-Identifier: AGPL-3.0-only
//! What the parts do with rows that came back from a backup.
#[cfg(feature = "channel")]
use crate::delivery::Deliveries;
use psys_outlets::{
    BoxFuture,
    rows::{RowError, RowStore, Settle},
};
use psys_types::At;

/// Settles the deliveries. Give it to a store that can be restored, such as
/// `PgStore` in `psys-ledger-pg`.
///
/// - What was still to be sent may have gone out since the backup. The store's ledger
///   of attempts tells, and what it never saw can go out now. Without such a ledger
///   each becomes [`State::Uncertain`](crate::delivery::State::Uncertain).
///   A build without the feature `channel` refuses such rows, because it cannot tell.
/// - Schedules stay as they were too. Slots since the backup passed while nothing
///   polled, so each schedule's misfire rule decides about them, and one that was
///   handed out after the backup can wake again.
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
            #[cfg(feature = "channel")]
            Deliveries::new(store).settle_restored(now).await?;
            // Opening the store would count them as settled, and a later build with the
            // feature could send them again.
            #[cfg(not(feature = "channel"))]
            let _ = now;
            #[cfg(not(feature = "channel"))]
            if !store.scan(crate::OPEN).await?.is_empty() {
                return Err(RowError::Invalid(
                    "the backup holds open deliveries: build with the feature channel",
                ));
            }
            Ok(())
        })
    }
}
