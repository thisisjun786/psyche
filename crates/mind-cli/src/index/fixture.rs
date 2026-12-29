// SPDX-License-Identifier: AGPL-3.0-only
//! Offline provider for executable tests only.
use psyche_outlets::{BoxFuture, Cancel, Embed, PortError, Use};
use std::time::Duration;

pub struct Fixture;

impl Embed for Fixture {
    fn name(&self) -> &str {
        "fixture"
    }

    fn dims(&self) -> usize {
        2
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        purpose: Use,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>> {
        Box::pin(async move {
            eprintln!("fixture {purpose:?} {}", texts.len());
            match std::env::var("FIXTURE_REPLY").as_deref() {
                Ok("fail") => return Err(PortError("unavailable".into())),
                Ok("late") => {
                    tokio::time::pause();
                    tokio::time::advance(Duration::from_secs(1)).await;
                    tokio::time::resume();
                }
                _ => {}
            }
            Ok(vec![vec![1., 0.]; texts.len()])
        })
    }
}
