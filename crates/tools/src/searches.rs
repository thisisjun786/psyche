// SPDX-License-Identifier: AGPL-3.0-only
//! One receipt for each request to a search service. Only the worker knows
//! which services it asked, and only the host keeps receipts. So the worker
//! leaves a note before and after each request, and the host turns them into
//! receipts. A note never holds the query, an address or a key.
use psys_outlets::capability::Lane;
use psys_outlets::receipt::{LaneReceipt, Outcome};
use std::time::{SystemTime, UNIX_EPOCH};

/// The host's own service, whose address may hold a key.
pub const OWN: &str = "own";
pub const STENCIL: &str = "stencil";
pub const DUCKDUCKGO: &str = "duckduckgo";

/// Every note of a search starts like this, on a line of its own.
pub const START: &str = "\n[psyche: search ";

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |time| time.as_millis() as u64)
}

/// What a worker says right before it asks a service.
#[must_use]
pub fn asked(service: &str) -> String {
    format!("{START}asked {service} {}]\n", now())
}

/// What it says once that service answered or failed.
#[must_use]
pub fn ended(answered: bool) -> String {
    let how = if answered { "answered" } else { "failed" };
    format!("{START}{how} {}]\n", now())
}

/// A receipt for every request in `notes`. The last one has no end if the
/// worker had to stop, and `stopped` says whether the caller wanted that.
pub(crate) fn receipts(notes: &str, stopped: bool) -> Vec<LaneReceipt> {
    let mut sends: Vec<LaneReceipt> = Vec::new();
    for line in notes.lines() {
        let Some(said) = line
            .strip_prefix(START.trim_start())
            .and_then(|line| line.strip_suffix(']'))
        else {
            continue;
        };
        match *said.split(' ').collect::<Vec<_>>() {
            ["asked", service, at] => sends.extend(at.parse().ok().map(|at| LaneReceipt {
                lane: Lane::Search,
                requested_model: "web-search".into(),
                resolved_model: None,
                account: service.into(),
                provider_request_id: None,
                ticket: None,
                input_tokens: None,
                cache_read: None,
                cache_write: None,
                output_tokens: None,
                units: Vec::new(),
                cost_usd: None,
                sent_ms: at,
                ended_ms: now().max(at),
                outcome: if stopped {
                    Outcome::Cancelled
                } else {
                    Outcome::Unknown
                },
                status: None,
                error: None,
            })),
            [how @ ("answered" | "failed"), at] => {
                if let (Some(send), Ok(at)) = (sends.last_mut(), at.parse()) {
                    send.ended_ms = at;
                    send.outcome = if how == "answered" {
                        Outcome::Completed
                    } else {
                        Outcome::Failed
                    };
                }
            }
            _ => {}
        }
    }
    sends
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_request_of_a_search_gets_its_own_receipt() {
        let told = |notes: &str, stopped| {
            let sends = receipts(notes, stopped);
            sends
                .into_iter()
                .map(|send| (send.account, send.outcome))
                .collect::<Vec<_>>()
        };
        assert_eq!(told("", true), []);
        let first = asked(STENCIL) + &ended(false);
        let rests = crate::stencil::note(std::time::Duration::from_secs(9));
        let notes = first.clone() + &rests + &asked(DUCKDUCKGO) + &ended(true);
        assert_eq!(
            told(&notes, false),
            [
                (STENCIL.into(), Outcome::Failed),
                (DUCKDUCKGO.into(), Outcome::Completed)
            ]
        );
        // The second request was still open when the worker ended.
        let open = first + &asked(DUCKDUCKGO);
        for (stopped, outcome) in [(true, Outcome::Cancelled), (false, Outcome::Unknown)] {
            assert_eq!(told(&open, stopped)[1], (DUCKDUCKGO.into(), outcome));
        }
    }
}
