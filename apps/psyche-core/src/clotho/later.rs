// SPDX-License-Identifier: AGPL-3.0-only
//! The second tier of background work: questions that a provider answers hours later for less.
//! It has a model setting of its own and the same allowance as all other background work.
use crate::{cli::Exit, cloud::Service, program::Failure};
use psys_model::{budget::Budget, coralbricks};
use psys_outlets::{
    BoxFuture, Cancel,
    budget::{Charge, Completion, Task},
    delayed::{Delayed, DelayedError, DelayedWork, Progress, Ticket},
};
use psys_world::space::research::Plan;
use sha2::{Digest, Sha256};
use std::{ffi::OsString, sync::Arc};

/// `off`, or a model of the provider. Unset takes the provider's ordinary one.
const SETTING: &str = "PSYCHE_RESEARCH_MODEL";
/// Hand-ins within 24 hours for one space.
const PER_DAY: usize = 8;
/// Output tokens of one answer, thinking included.
const OUTPUT: u32 = 32_768;

/// Who answers later, and with what.
pub(crate) type Later = (Arc<dyn Delayed>, Plan);

/// How longer looks are made, or `None` if they are off or nobody offers them.
pub(crate) fn plan(services: &[Service], budget: &Arc<Budget>) -> Result<Option<Later>, Failure> {
    chosen(std::env::var_os(SETTING), services, budget)
}

fn chosen(
    setting: Option<OsString>,
    services: &[Service],
    budget: &Arc<Budget>,
) -> Result<Option<Later>, Failure> {
    let config = |why: &str| Failure::new(Exit::Config, format!("{SETTING} {why}"));
    let text = setting.map(|text| text.into_string().map_err(|_| config("must be UTF-8")));
    let text = text.transpose()?;
    let text = text
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    if text == Some("off") {
        return Ok(None);
    }
    let coral = services.iter().find_map(|service| match service {
        Service::Coral(coral) => Some(coral),
        Service::Pass(_) => None,
    });
    let Some(coral) = coral else {
        return match text {
            Some(_) => Err(config("needs a CoralBricks key")),
            None => Ok(None),
        };
    };
    let flex = coral
        .flex()
        .map_err(|_| config("cannot reach the provider"))?;
    let plan = Plan {
        model: text.unwrap_or(coralbricks::STANDARD).into(),
        effort: "high".into(),
        max_output: OUTPUT,
        per_day: PER_DAY,
    };
    let metered = Metered {
        provider: flex,
        budget: budget.clone(),
    };
    Ok(Some((Arc::new(metered), plan)))
}

/// Charges each hand-in and each answer to the session's background allowance.
struct Metered<D> {
    provider: D,
    budget: Arc<Budget>,
}

/// The name of a hand-in in the ledger.
fn send(ticket: &Ticket) -> String {
    base16ct::lower::encode_string(&Sha256::digest(ticket.0.as_bytes()))
}

impl<D: Delayed> Delayed for Metered<D> {
    fn submit<'a>(
        &'a self,
        work: &'a DelayedWork,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Ticket, DelayedError>> {
        Box::pin(async move {
            // Nothing was sent, so it is safe to hand in again once there is room.
            let Ok(permit) = self.budget.begin(Task::World) else {
                return Err(DelayedError::Later { after_ms: None });
            };
            let handed = self.provider.submit(work, cancel).await;
            let end = match &handed {
                Ok(_) | Err(DelayedError::Later { .. }) => Completion::Completed,
                Err(DelayedError::Cancelled | DelayedError::Unknown) => Completion::Interrupted,
                // A full or unwilling provider says nothing about the calls of others.
                Err(_) => Completion::Completed,
            };
            let charge = match &handed {
                // Its price comes with the answer, or nobody knows whether it arrived.
                Ok(_) | Err(DelayedError::Unknown) => Charge::default(),
                Err(_) => Charge {
                    cost_micros: Some(0),
                    ..Charge::default()
                },
            };
            permit.finish(charge, end);
            handed
        })
    }

    fn look<'a>(
        &'a self,
        ticket: &'a Ticket,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Progress, DelayedError>> {
        Box::pin(async move {
            let seen = self.provider.look(ticket, cancel).await;
            if let Ok(Progress::Done { usage, .. } | Progress::Failed { usage, .. }) = &seen {
                // What it cost is known only now. It was admitted when it was handed in.
                let charge = Charge::measured(usage, None, None);
                self.budget.settle_late(Task::World, send(ticket), charge);
            }
            seen
        })
    }

    fn cancel<'a>(
        &'a self,
        ticket: &'a Ticket,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Progress, DelayedError>> {
        self.provider.cancel(ticket, cancel)
    }

    fn forget<'a>(
        &'a self,
        ticket: &'a Ticket,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<(), DelayedError>> {
        Box::pin(async move {
            // The price goes with the work. Nobody asked for it yet if the original was withdrawn
            // first, and the answer stays unread here.
            if !self.budget.is_settled(&send(ticket)) {
                // A price that cannot be had never keeps a withdrawn document there.
                let seen = self.look(ticket, cancel).await;
                if let Err(stop @ (DelayedError::Later { .. } | DelayedError::Cancelled)) = seen {
                    return Err(stop);
                }
            }
            self.provider.forget(ticket, cancel).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::tests::{bricks, pass};
    use psys_model::budget::Limits;
    use psys_outlets::seat_test::block;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Provider(AtomicUsize);

    impl Delayed for Provider {
        fn submit<'a>(
            &'a self,
            _: &'a DelayedWork,
            _: &'a Cancel,
        ) -> BoxFuture<'a, Result<Ticket, DelayedError>> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { Ok(Ticket("t".into())) })
        }
        fn look<'a>(
            &'a self,
            _: &'a Ticket,
            _: &'a Cancel,
        ) -> BoxFuture<'a, Result<Progress, DelayedError>> {
            let usage = psys_types::Usage {
                input: Some(70),
                output: Some(50),
                ..Default::default()
            };
            let text = "Found.".into();
            Box::pin(async { Ok(Progress::Done { text, usage }) })
        }
        fn cancel<'a>(
            &'a self,
            _: &'a Ticket,
            _: &'a Cancel,
        ) -> BoxFuture<'a, Result<Progress, DelayedError>> {
            Box::pin(async { Ok(Progress::Cancelled) })
        }
        fn forget<'a>(
            &'a self,
            _: &'a Ticket,
            _: &'a Cancel,
        ) -> BoxFuture<'a, Result<(), DelayedError>> {
            Box::pin(async { Ok(()) })
        }
    }

    fn budget(dir: &std::path::Path, tokens: u64) -> Arc<Budget> {
        let limits = Limits {
            window_seconds: None,
            tokens,
            cost_micros: None,
            calls: 100,
            retries: 2,
        };
        Arc::new(Budget::open(&dir.join("ledger"), limits).unwrap())
    }

    #[test]
    fn a_longer_look_spends_the_same_allowance_and_waits_once_it_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let metered = Metered {
            provider: Provider::default(),
            budget: budget(dir.path(), 100),
        };
        let cancel = Cancel::default();
        let work = DelayedWork::default();
        let ticket = block(metered.submit(&work, &cancel)).unwrap();
        // Another call holds the only slot when the answer comes.
        let busy = metered.budget.begin(Task::World).unwrap();
        block(metered.look(&ticket, &cancel)).unwrap();
        let spent = metered.budget.totals(Task::World);
        assert_eq!((spent.tokens, spent.calls), (120, 1), "one send");
        busy.finish(Charge::default(), Completion::Completed);
        let limits = Limits {
            window_seconds: None,
            tokens: 100,
            cost_micros: None,
            calls: 100,
            retries: 2,
        };
        let path = dir.path().join("ledger");
        let metered = Metered {
            provider: metered.provider,
            budget: {
                drop(metered.budget);
                Arc::new(Budget::open(&path, limits).unwrap())
            },
        };
        // The answer was not written down before a crash, so the same one is fetched again.
        block(metered.look(&ticket, &cancel)).unwrap();
        block(metered.look(&ticket, &cancel)).unwrap();
        assert_eq!(metered.budget.totals(Task::World).tokens, 120, "once");
        let later = Err(DelayedError::Later { after_ms: None });
        assert_eq!(block(metered.submit(&work, &cancel)), later);
        assert_eq!(
            metered.provider.0.load(Ordering::Relaxed),
            1,
            "nothing was sent"
        );
    }

    #[test]
    fn work_that_is_forgotten_before_anyone_read_it_is_charged_once() {
        let dir = tempfile::tempdir().unwrap();
        let metered = Metered {
            provider: Provider::default(),
            budget: budget(dir.path(), 1_000),
        };
        let cancel = Cancel::default();
        let ticket = block(metered.submit(&DelayedWork::default(), &cancel)).unwrap();
        block(metered.forget(&ticket, &cancel)).unwrap();
        block(metered.forget(&ticket, &cancel)).unwrap();
        let spent = metered.budget.totals(Task::World);
        assert_eq!((spent.tokens, spent.calls), (120, 1));
    }

    #[test]
    fn a_hand_in_that_was_not_taken_costs_nothing_and_blocks_nobody() {
        struct Full;
        impl Delayed for Full {
            fn submit<'a>(
                &'a self,
                _: &'a DelayedWork,
                _: &'a Cancel,
            ) -> BoxFuture<'a, Result<Ticket, DelayedError>> {
                Box::pin(async { Err(DelayedError::Later { after_ms: Some(1) }) })
            }
            fn look<'a>(
                &'a self,
                _: &'a Ticket,
                _: &'a Cancel,
            ) -> BoxFuture<'a, Result<Progress, DelayedError>> {
                unreachable!()
            }
            fn cancel<'a>(
                &'a self,
                _: &'a Ticket,
                _: &'a Cancel,
            ) -> BoxFuture<'a, Result<Progress, DelayedError>> {
                unreachable!()
            }
            fn forget<'a>(
                &'a self,
                _: &'a Ticket,
                _: &'a Cancel,
            ) -> BoxFuture<'a, Result<(), DelayedError>> {
                unreachable!()
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            window_seconds: None,
            tokens: 100,
            cost_micros: Some(1_000),
            calls: 100,
            retries: 2,
        };
        let budget = Arc::new(Budget::open(&dir.path().join("ledger"), limits).unwrap());
        let metered = Metered {
            provider: Full,
            budget: budget.clone(),
        };
        let full = block(metered.submit(&DelayedWork::default(), &Cancel::default()));
        assert_eq!(full, Err(DelayedError::Later { after_ms: Some(1) }));
        assert!(!budget.totals(Task::World).unknown_cost);
        assert!(budget.begin(Task::Memory).is_ok(), "others go on");
    }

    #[test]
    fn its_model_is_chosen_apart_from_the_one_that_reads_every_change() {
        let dir = tempfile::tempdir().unwrap();
        let budget = budget(dir.path(), 100);
        let model = |setting: Option<&str>, services: &[Service]| {
            let found = chosen(setting.map(Into::into), services, &budget);
            found.map(|found| found.map(|(_, plan)| plan.model)).ok()
        };
        let all = [pass(), bricks()];
        assert_eq!(model(None, &all), Some(Some(coralbricks::STANDARD.into())));
        assert_eq!(model(Some("other"), &all), Some(Some("other".into())));
        assert_eq!(model(Some("off"), &all), Some(None));
        assert_eq!(model(None, &[pass()]), Some(None));
        // A choice that cannot hold is said at the start.
        assert_eq!(model(Some("other"), &[]), None);
    }
}
