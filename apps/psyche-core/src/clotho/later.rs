// SPDX-License-Identifier: AGPL-3.0-only
//! The second tier of background work: questions that a provider answers hours later for less.
//! It has a model setting of its own. Its use is counted with all other background work.
use crate::{
    cli::Exit,
    cloud::Service,
    live::{Wall, books::keep},
    program::Failure,
};
use psys_model::{Clock, coralbricks, meter::Meter};
use psys_outlets::{
    BoxFuture, Cancel, Owner,
    budget::{Charge, Completion, Task},
    delayed::{Delayed, DelayedError, DelayedWork, Progress, Ticket},
    model::Format,
    usage::Measurement,
};
use psys_runtime::{
    drive::receipts::{Attempt, FileReceipts},
    host::line::{Errand, Line, Rank},
};
use psys_types::Usage;
use psys_world::space::research::Plan;
use sha2::{Digest, Sha256};
use std::{ffi::OsString, sync::Arc, time::Duration};

/// `off`, or a model of the provider. Unset takes the provider's ordinary one.
const SETTING: &str = "PSYCHE_RESEARCH_MODEL";
/// Whose calls these are in the receipts.
const ENGINE: &str = "space/research";
/// Output tokens of one answer, thinking included.
const OUTPUT: u32 = 32_768;
/// How long a hand-in waits for its turn before the other looks go on.
const TURN: Duration = Duration::from_secs(30);

/// Who answers later, and with what.
pub(crate) type Later = (Arc<dyn Delayed>, Plan);

/// Where the use of one session is written down: counted in this process, and for good.
pub(crate) type Books = (Arc<Meter>, Arc<FileReceipts>, Owner);

/// How longer looks are made, or `None` if they are off or nobody offers them.
pub(crate) fn plan(
    services: &[Service],
    books: Books,
    line: Line,
) -> Result<Option<Later>, Failure> {
    chosen(std::env::var_os(SETTING), services, books, line)
}

fn chosen(
    setting: Option<OsString>,
    services: &[Service],
    books: Books,
    line: Line,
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
    };
    let metered = Metered {
        provider: flex,
        model: plan.model.clone(),
        books,
        line,
    };
    Ok(Some((Arc::new(metered), plan)))
}

/// Counts each hand-in, and writes a receipt once its use is known.
struct Metered<D> {
    provider: D,
    model: String,
    books: Books,
    line: Line,
}

/// The name of a hand-in in the receipts.
fn send(ticket: &Ticket) -> String {
    let digest = Sha256::digest(ticket.0.as_bytes());
    format!("research/{}", base16ct::lower::encode_string(&digest))
}

impl<D> Metered<D> {
    /// What this waits for in the line. Delayed work has a queue of its own at the provider, so
    /// its rest says nothing about direct calls of the same model.
    fn queue(&self) -> String {
        format!("{ENGINE}/{}", self.model)
    }

    /// Whether the use of this hand-in is written down, also by an earlier process.
    fn is_settled(&self, send: &str) -> bool {
        let (meter, receipts, owner) = &self.books;
        let known = |attempt: &Attempt| attempt.engine == ENGINE && attempt.step == send;
        meter.is_settled(send)
            || (receipts.read(owner)).is_ok_and(|report| report.attempts.iter().any(known))
    }

    fn settle(&self, ticket: &Ticket, usage: &Usage) {
        let send = send(ticket);
        if self.is_settled(&send) {
            return;
        }
        let (meter, receipts, owner) = &self.books;
        let now = Wall.now();
        let measured = Measurement {
            rejected: false,
            model: self.model.clone(),
            format: Format::Responses,
            sent: now,
            first_piece: None,
            ended: now,
            usage: usage.clone(),
            cost_usd: None,
            retry_reason: None,
        };
        // Another session may watch the same project and have seen the answer just now.
        if keep(receipts, owner, (ENGINE, send.clone()), measured) {
            let charge = Charge::measured(usage, None, None);
            meter.settle_late(Task::World, send, charge);
        }
    }
}

impl<D: Delayed> Delayed for Metered<D> {
    /// It waits in the line with the everyday work of the spaces. A hand-in that is on its way
    /// when the person begins to speak still ends, or nobody would know whether it arrived.
    fn room<'a>(&'a self, cancel: &'a Cancel) -> BoxFuture<'a, Option<Box<dyn Send + Sync + 'a>>> {
        Box::pin(async move {
            let errand = Errand {
                rank: Rank::Everyday,
                who: ENGINE.into(),
                model: self.queue(),
            };
            tokio::select! {
                biased;
                () = cancel.cancelled() => None,
                place = self.line.enter(errand) => Some(Box::new(place) as _),
                () = tokio::time::sleep(TURN) => None,
            }
        })
    }

    fn submit<'a>(
        &'a self,
        work: &'a DelayedWork,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Ticket, DelayedError>> {
        Box::pin(async move {
            // The person can begin to speak between the place and this.
            if self.line.is_held() {
                return Err(DelayedError::Held);
            }
            // Nothing was sent, so it is safe to hand in again later.
            let Ok(permit) = self.books.0.begin(Task::World) else {
                return Err(DelayedError::Held);
            };
            let handed = self.provider.submit(work, cancel).await;
            if let Err(DelayedError::Later {
                after_ms: Some(wait),
            }) = &handed
            {
                self.line.rest(&self.queue(), Duration::from_millis(*wait));
            }
            let end = match &handed {
                Ok(_) | Err(DelayedError::Later { .. }) => Completion::Completed,
                Err(DelayedError::Cancelled | DelayedError::Held | DelayedError::Unknown) => {
                    Completion::Interrupted
                }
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
                // What it used is known only now.
                self.settle(ticket, usage);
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
            if !self.is_settled(&send(ticket)) {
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

    fn books(dir: &std::path::Path) -> Books {
        let owner = Owner::new("desk", "reader", "agent").unwrap();
        (Arc::default(), Arc::new(FileReceipts::at(dir)), owner)
    }

    fn metered<D>(dir: &std::path::Path, provider: D) -> Metered<D> {
        Metered {
            provider,
            model: "deep".into(),
            books: books(dir),
            line: Line::default(),
        }
    }

    fn written(dir: &std::path::Path) -> Vec<Attempt> {
        let (_, receipts, owner) = books(dir);
        receipts.read(&owner).unwrap().attempts
    }

    #[test]
    fn a_longer_look_is_handed_in_however_much_was_used_and_leaves_one_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let first = metered(dir.path(), Provider::default());
        let cancel = Cancel::default();
        let work = DelayedWork::default();
        let ticket = block(first.submit(&work, &cancel)).unwrap();
        // Another call has the only place when the answer comes.
        let busy = first.books.0.begin(Task::World).unwrap();
        block(first.look(&ticket, &cancel)).unwrap();
        block(first.look(&ticket, &cancel)).unwrap();
        let spent = first.books.0.totals(Task::World);
        assert_eq!((spent.tokens, spent.calls), (120, 1), "one send");
        // That is for now, so the hand-in is only put off.
        let held = Err(DelayedError::Held);
        assert_eq!(block(first.submit(&work, &cancel)), held);
        drop(busy);
        for _ in 0..600 {
            block(first.submit(&work, &cancel)).unwrap();
        }
        assert_eq!(first.provider.0.load(Ordering::Relaxed), 601);

        // The answer was not written down before a crash, so the same one is fetched again.
        let next = metered(dir.path(), Provider::default());
        block(next.look(&ticket, &cancel)).unwrap();
        let [receipt] = written(dir.path()).try_into().unwrap();
        assert_eq!(
            (receipt.engine.as_str(), &receipt.step),
            (ENGINE, &send(&ticket))
        );
        let receipt = receipt.receipt;
        assert_eq!(
            (receipt.plain, receipt.output, receipt.model.as_str()),
            (Some(70), Some(50), "deep")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_hand_in_waits_for_its_turn_behind_the_person_and_other_spaces() {
        let dir = tempfile::tempdir().unwrap();
        let metered = metered(dir.path(), Provider::default());
        let cancel = Cancel::default();
        let person = metered.line.person();
        assert!(metered.room(&cancel).await.is_none());
        // Nor does one leave that had its place when the person began.
        let handed = metered.submit(&DelayedWork::default(), &cancel).await;
        assert_eq!(handed, Err(DelayedError::Held));
        assert_eq!(metered.provider.0.load(Ordering::Relaxed), 0);
        // It gets the place as soon as there is one, without another look.
        let (room, ()) = tokio::join!(metered.room(&cancel), async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            drop(person);
        });
        let fiction = || Errand {
            rank: Rank::Fiction,
            who: "village".into(),
            model: "small".into(),
        };
        assert!(room.is_some() && metered.line.try_enter(fiction()).is_none());
        drop(room);
        assert!(metered.line.try_enter(fiction()).is_some());
        let busy = metered.line.try_enter(fiction());
        cancel.cancel();
        assert!(busy.is_some() && metered.room(&cancel).await.is_none());
    }

    #[test]
    fn sessions_that_see_an_answer_at_once_leave_one_receipt() {
        let dir = tempfile::tempdir().unwrap();
        for round in 1..=20 {
            let ticket = Ticket(format!("t{round}"));
            let start = std::sync::Barrier::new(8);
            std::thread::scope(|scope| {
                for _ in 0..8 {
                    scope.spawn(|| {
                        let session = metered(dir.path(), Provider::default());
                        start.wait();
                        block(session.look(&ticket, &Cancel::default())).unwrap();
                    });
                }
            });
            assert_eq!(written(dir.path()).len(), round);
        }
    }

    #[test]
    fn work_that_is_forgotten_before_anyone_read_it_is_counted_once() {
        let dir = tempfile::tempdir().unwrap();
        let metered = metered(dir.path(), Provider::default());
        let cancel = Cancel::default();
        let ticket = block(metered.submit(&DelayedWork::default(), &cancel)).unwrap();
        block(metered.forget(&ticket, &cancel)).unwrap();
        block(metered.forget(&ticket, &cancel)).unwrap();
        let spent = metered.books.0.totals(Task::World);
        assert_eq!((spent.tokens, spent.calls), (120, 1));
        assert_eq!(written(dir.path()).len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_hand_in_that_was_not_taken_costs_nothing_and_blocks_nobody() {
        struct Full;
        impl Delayed for Full {
            fn submit<'a>(
                &'a self,
                _: &'a DelayedWork,
                _: &'a Cancel,
            ) -> BoxFuture<'a, Result<Ticket, DelayedError>> {
                Box::pin(async {
                    Err(DelayedError::Later {
                        after_ms: Some(5_000),
                    })
                })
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
        let metered = metered(dir.path(), Full);
        let (work, cancel) = (DelayedWork::default(), Cancel::default());
        let full = metered.submit(&work, &cancel).await;
        assert_eq!(
            full,
            Err(DelayedError::Later {
                after_ms: Some(5_000)
            })
        );
        // The next question waits as long, and a direct call of that model does not.
        assert!(!metered.line.resting("deep"));
        let begun = tokio::time::Instant::now();
        assert!(metered.room(&cancel).await.is_some());
        assert!(begun.elapsed() >= Duration::from_secs(5));
        let meter = &metered.books.0;
        assert!(!meter.totals(Task::World).unknown_cost);
        assert!(meter.begin(Task::Memory).is_ok(), "others go on");
    }

    #[test]
    fn its_model_is_chosen_apart_from_the_one_that_reads_every_change() {
        let dir = tempfile::tempdir().unwrap();
        let model = |setting: Option<&str>, services: &[Service]| {
            let found = chosen(
                setting.map(Into::into),
                services,
                books(dir.path()),
                Line::default(),
            );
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
