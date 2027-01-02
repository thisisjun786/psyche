// SPDX-License-Identifier: AGPL-3.0-only
//! What falls when the person has messages deleted.
use super::engine::NAME;
use psys_outlets::{Owner, commit::Unsure, past::Past, seat::SessionSeat};

const PAGE: usize = 256;

/// Withdraw every record of this memory that rests on a deleted line, with what
/// was made from it. The line itself is not withdrawn, so what other engines
/// learned stays. Repeating it is safe and finishes the rest.
///
/// # Errors
/// The seat or the conversations could not be read, or a withdrawal is not confirmed.
pub async fn withdraw_deleted(
    seat: &dyn SessionSeat,
    past: &dyn Past,
    owner: &Owner,
) -> Result<(), Unsure> {
    let mut after = 0;
    loop {
        let page = seat.read(NAME, owner, after, PAGE).await?;
        let Some(last) = page.last() else {
            return Ok(());
        };
        after = last.seq;
        let sources: Vec<_> = (page.iter())
            .flat_map(|record| &record.proposal.made_from)
            .cloned()
            .collect();
        let gone = past.gone(owner, &sources).await?;
        for record in page {
            let from = &record.proposal.made_from;
            if from.iter().any(|source| gone.contains(source)) {
                seat.withdraw_source(&format!("record:{}", record.seq))
                    .await?;
            }
        }
    }
}
