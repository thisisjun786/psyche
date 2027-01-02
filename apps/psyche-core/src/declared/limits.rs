// SPDX-License-Identifier: AGPL-3.0-only
//! The limit that a product declared for one space, counted from the receipts of its model
//! calls. A space without one is never asked about here.
use psys_contract::core::Limit;
use psys_outlets::{At, BoxFuture, Owner, run::WorkerError};
use psys_runtime::drive::receipts::{Attempt, FileReceipts, Mark};
use psys_world::space::Allowance;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, PoisonError},
};

/// Receipts read at once.
const PAGE: usize = 1024;

pub(crate) struct Allowed {
    limit: Limit,
    receipts: Arc<FileReceipts>,
    owner: Owner,
    /// What was sent within the time of the limit, with its tokens.
    spent: Mutex<(Mark, VecDeque<(u64, u64)>)>,
}

fn tokens(attempt: &Attempt) -> u64 {
    let of = &attempt.receipt;
    let all = [of.plain, of.read, of.written, of.output];
    all.into_iter().flatten().fold(0, u64::saturating_add)
}

impl Allowed {
    pub fn new(limit: Limit, receipts: Arc<FileReceipts>, owner: Owner) -> Self {
        Self {
            limit,
            receipts,
            owner,
            spent: Mutex::default(),
        }
    }

    fn span(&self) -> u64 {
        u64::from(self.limit.every_hours.get()) * 3_600_000
    }

    /// When enough of it is so long ago that the next step is within the limit, with all of its
    /// `next` calls. A step that is larger than the whole limit goes once nothing else was spent,
    /// or the space would stand still for ever.
    fn held(&self, spent: &VecDeque<(u64, u64)>, next: u64) -> Option<At> {
        let (mut calls, mut used) = (spent.len() as u64, 0_u64);
        used = spent
            .iter()
            .fold(used, |sum, (_, one)| sum.saturating_add(*one));
        let over = |calls: u64, used: u64| {
            self.limit
                .calls
                .is_some_and(|most| calls.saturating_add(next) > most.get())
                || self.limit.tokens.is_some_and(|most| used >= most.get())
        };
        let mut until = None;
        for (sent, tokens) in spent {
            if !over(calls, used) {
                break;
            }
            until = Some(At(sent.saturating_add(self.span())));
            calls -= 1;
            used = used.saturating_sub(*tokens);
        }
        until
    }
}

impl Allowance for Allowed {
    fn until(&self, now: At, calls: usize) -> BoxFuture<'_, Result<Option<At>, WorkerError>> {
        Box::pin(async move {
            let mut spent = self.spent.lock().unwrap_or_else(PoisonError::into_inner);
            let (mark, sent) = &mut *spent;
            loop {
                let page = self.receipts.after(&self.owner, mark, PAGE);
                let page = page.map_err(|_| WorkerError("cannot read the receipts".into()))?;
                let last = page.len() < PAGE;
                // A request that the provider turned away used nothing.
                let counts = page.iter().map(|(_, one)| one);
                let counts = counts.filter(|one| !one.receipt.rejected);
                sent.extend(counts.map(|one| (one.receipt.sent_ms, tokens(one))));
                if last {
                    break;
                }
            }
            let past = |(at, _): &(u64, u64)| at.saturating_add(self.span()) <= now.0;
            sent.retain(|one| !past(one));
            Ok(self.held(sent, calls as u64))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::{NonZeroU32, NonZeroU64};

    const HOUR: u64 = 3_600_000;

    fn allowed(calls: Option<u64>, tokens: Option<u64>) -> Allowed {
        let limit = Limit {
            calls: calls.and_then(NonZeroU64::new),
            tokens: tokens.and_then(NonZeroU64::new),
            every_hours: NonZeroU32::new(24).unwrap(),
        };
        let receipts = Arc::new(FileReceipts::at("nowhere"));
        Allowed::new(limit, receipts, crate::index::owner())
    }

    #[test]
    fn the_next_call_waits_until_enough_of_the_declared_time_has_passed() {
        let spent = VecDeque::from([(HOUR, 100), (2 * HOUR, 700), (3 * HOUR, 100)]);
        let held = |calls, tokens, next| allowed(calls, tokens).held(&spent, next);
        let until = |calls, tokens| held(calls, tokens, 1).map(|at| at.0 / HOUR);
        assert_eq!(until(Some(4), None), None);
        assert_eq!(until(Some(3), None), Some(25));
        assert_eq!(until(Some(1), None), Some(27));
        assert_eq!(until(None, Some(901)), None);
        assert_eq!(until(None, Some(900)), Some(25));
        assert_eq!(until(None, Some(300)), Some(26));
        assert_eq!(until(Some(3), Some(300)), Some(26));
        // A step of several calls needs room for all of them.
        let step = |calls, next| held(Some(calls), None, next).map(|at| at.0 / HOUR);
        assert_eq!(step(5, 2), None);
        assert_eq!(step(4, 2), Some(25));
        assert_eq!(step(4, 4), Some(27));
        assert_eq!(step(1, 2), Some(27));
        assert_eq!(allowed(Some(1), None).held(&VecDeque::new(), 2), None);
    }

    #[tokio::test]
    async fn a_space_that_never_asked_is_not_held_back() {
        let dir = tempfile::tempdir().unwrap();
        let receipts = Arc::new(FileReceipts::at(dir.path()));
        let limit = allowed(Some(1), None).limit;
        let allowed = Allowed::new(limit, receipts, crate::index::owner());
        assert_eq!(allowed.until(At(1), 2).await.unwrap(), None);
    }
}
