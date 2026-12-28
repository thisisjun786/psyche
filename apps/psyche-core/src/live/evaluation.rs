// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Replay plug inputs in UTC without changing transport receipts or lease expiry.
use super::{App, At, BoxFuture};
use psyche_runtime::host::dispatch::Clock;
use std::time::{Duration, Instant};

impl App {
    /// Start the evaluation's plug clock at the supplied Unix millisecond.
    pub fn with_evaluation_time(mut self, at: At) -> Self {
        self.evaluation_time = Some(at);
        self
    }
}

pub(super) struct Timeline {
    epoch: At,
    start: Instant,
}

impl Timeline {
    pub(super) fn new(epoch: At) -> Self {
        Self {
            epoch,
            start: Instant::now(),
        }
    }
}

impl Clock for Timeline {
    fn now(&self) -> At {
        At(self
            .epoch
            .0
            .saturating_add(self.start.elapsed().as_millis() as u64))
    }

    fn utc_offset_min(&self, _: At) -> Option<i32> {
        Some(0)
    }

    fn until(&self, deadline: At) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(
                deadline.0.saturating_sub(self.now().0),
            ))
            .await;
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psyche_outlets::outlets::{Cx, Heard, HeardIn, Note, Outlet, Plug, PlugError, Plugs};
    use psyche_types::{Cancel, Owner};

    const JUNE_29: At = At(1_751_155_200_000);

    struct CheckDate;

    impl Plug<Heard> for CheckDate {
        fn name(&self) -> &str {
            "check.date"
        }

        fn at<'a>(
            &'a self,
            _: &'a HeardIn,
            cx: &'a Cx,
        ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
            Box::pin(async move {
                assert_eq!(cx.now.0 / 86_400_000, JUNE_29.0 / 86_400_000);
                assert_eq!(cx.utc_offset_min, Some(0));
                assert_eq!(cx.deadline.0 - cx.now.0, Heard::LIMIT_MS);
                Ok(vec![])
            })
        }
    }

    #[tokio::test]
    async fn questions_reach_recall_on_the_fixture_day_with_the_normal_budget() {
        let mut plugs = Plugs::default();
        plugs.heard.push(Box::new(CheckDate));
        let dispatcher = App::command()
            .with_evaluation_time(JUNE_29)
            .dispatcher(plugs)
            .unwrap();
        let input = HeardIn {
            owner: Owner::new("psyche", "local", "core").unwrap(),
            session: "ask".into(),
            words: "Who is hosting book club this month?".into(),
        };
        let report = dispatcher.heard(input, &Cancel::default()).await;
        assert!(report.failures.is_empty(), "{:?}", report.failures);
    }
}
