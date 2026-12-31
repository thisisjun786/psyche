// SPDX-License-Identifier: AGPL-3.0-only
//! What this product does with the shared clock, messenger channels and approval relay:
//! a tide report every morning, and a question before a gate is opened.
use crate::{Failure, failure};
use psys_backend::{
    Error,
    channel::{Channels, Outbound, Place},
    clock::{Clock, Fire, Misfire, Plan, When},
    delivery::{Deliveries, State},
    store::Store,
};
use psys_types::At;

pub const REPORT: &str = "tide-report";

/// Declare this product's routine. Call it at every start.
///
/// # Errors
/// Fails if the store does.
pub async fn declare(store: &dyn Store, now: At) -> Result<(), Failure> {
    let when = When::Cron {
        expression: "0 6 * * *".into(),
        zone: "Europe/Amsterdam".into(),
    };
    let plan = Plan::new(when, Misfire::CoalesceOne);
    let clock = Clock::new(store);
    clock
        .put(REPORT, plan, now)
        .await
        .map(drop)
        .map_err(failure)
}

/// Run what is due, also what a crash left unfinished, and send what is ready.
/// Returns the reports that arrived.
///
/// # Errors
/// Fails if the store or a delivery does.
pub async fn tick(
    store: &dyn Store,
    channels: &Channels,
    keeper: &Place,
    write: impl Fn(&Fire) -> String,
    now: At,
) -> Result<Vec<String>, Failure> {
    let (clock, ledger) = (Clock::new(store), Deliveries::new(store));
    clock.poll(now).await.map_err(failure)?;
    for fire in clock.unfinished().await.map_err(failure)? {
        // The fire names the delivery, so repeating this step adds nothing.
        if ledger.get(&fire.id).await.map_err(failure)?.is_none() {
            let report = Outbound::text(keeper.clone(), write(&fire));
            let queued = ledger.enqueue(&fire.id, &report, now);
            queued.await.map_err(failure)?;
        }
        clock.finish(&fire.id).await.map_err(failure)?;
    }
    let mut arrived = Vec::new();
    for waiting in ledger.open().await.map_err(failure)? {
        match channels.deliver(store, &waiting.id, now).await {
            Ok(sent) if matches!(sent.state, State::Confirmed(_)) => arrived.push(waiting.id),
            // One that has to wait holds up no other.
            Ok(_) | Err(Error::NotYet(_)) => {}
            Err(error) => return Err(failure(error)),
        }
    }
    Ok(arrived)
}
