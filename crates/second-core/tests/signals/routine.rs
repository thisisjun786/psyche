// SPDX-License-Identifier: AGPL-3.0-only
//! What this product does with the shared clock, messenger channels and approval relay:
//! a tide report every morning, and a question before a gate is opened.
use psys_backend::{
    Error,
    channel::{Channels, Outbound, Place},
    clock::{Clock, Fire, Misfire, Plan, When},
    delivery::{Deliveries, State},
    store::Store,
};
use psys_types::At;

pub const REPORT: &str = "tide-report";

/// Declare this product's routine and mark what a crash cut off while sending.
/// Call it once at every start, before [`tick`].
///
/// # Errors
/// Fails if the store does.
pub async fn declare(store: &dyn Store, now: At) -> Result<(), Error> {
    let when = When::Cron {
        expression: "0 6 * * *".into(),
        zone: "Europe/Amsterdam".into(),
    };
    let plan = Plan::new(when, Misfire::CoalesceOne);
    Deliveries::new(store).recover(now).await?;
    let clock = Clock::new(store);
    clock.put(REPORT, plan, now).await.map(drop)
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
) -> Result<Vec<String>, Error> {
    let (clock, ledger) = (Clock::new(store), Deliveries::new(store));
    clock.poll(now).await?;
    for fire in clock.unfinished().await? {
        // The fire names the delivery, so repeating this step adds nothing.
        if ledger.get(&fire.id).await?.is_none() {
            let report = Outbound::text(keeper.clone(), write(&fire));
            ledger.enqueue(&fire.id, &report, now).await?;
        }
        clock.finish(&fire.id).await?;
    }
    let mut arrived = Vec::new();
    for waiting in ledger.open().await? {
        match channels.deliver(store, &waiting.id, &|| now).await {
            Ok(sent) if matches!(sent.state, State::Delivered(_)) => arrived.push(waiting.id),
            // One that has to wait holds up no other.
            Ok(_) | Err(Error::NotYet(_)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(arrived)
}
