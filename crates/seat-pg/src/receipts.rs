// SPDX-License-Identifier: AGPL-3.0-only
//! Delivery receipts in the recovery ledger, which no restore takes back.
use psys_outlets::{
    commit::Unsure,
    delivery::{Receipts, Sent},
};
use psys_storage::recovery::{Error, Ledger};
use std::io;

/// Restoring an older backup rolls the seat back and leaves this alone, so a
/// promise that went out before the restore never goes out again.
pub struct LedgerReceipts(pub Ledger);

impl Receipts for LedgerReceipts {
    fn once(&self, key: &str, send: &mut dyn FnMut() -> io::Result<()>) -> Result<Sent, Unsure> {
        let mut started = false;
        let result = self.0.dispatch(key, || {
            started = true;
            send()
        });
        match result {
            Ok(()) => Ok(Sent::Now),
            Err(Error::AlreadyStarted) => Ok(Sent::Before),
            Err(_) if started => Ok(Sent::Unconfirmed),
            // The ledger's own words. They name no message.
            Err(error) => Err(Unsure(error.to_string())),
        }
    }
}
