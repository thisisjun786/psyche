// SPDX-License-Identifier: AGPL-3.0-only
//! Boats of the harbour that measure the water on their own computers. The hub
//! and the workers come from the shared crate. Only the measuring is this
//! product's own.
use psys_fleet::{
    BoxFuture,
    records::Exit,
    spool::Left,
    worker::{Ended, Runner, Task},
};
use serde_json::json;
use std::{collections::BTreeMap, sync::Arc, time::Duration};

/// The depths, in centimetres, that one boat can reach.
#[derive(Clone)]
pub struct Boat(pub Arc<BTreeMap<String, u32>>);

impl Runner for Boat {
    /// The payload is the name of a berth.
    fn run(&self, task: Task) -> BoxFuture<'static, Ended> {
        let depths = self.0.clone();
        Box::pin(async move {
            let depth = task.payload.as_str().and_then(|berth| depths.get(berth));
            let Some(depth) = depth else {
                // Wait for the tide until somebody calls the boat back.
                while tokio::time::timeout(Duration::from_secs(1), task.stopping())
                    .await
                    .is_err()
                {}
                return Ended::Terminated(Exit::note("called back"));
            };
            let result = json!({ "centimetres": depth });
            Ended::Finished { ok: true, result }
        })
    }

    /// A measurement lives inside this process, so nothing outlasts it.
    fn recover(&self, _: Left) -> BoxFuture<'static, Ended> {
        Box::pin(async { Ended::Terminated(Exit::note("the boat was away")) })
    }
}
