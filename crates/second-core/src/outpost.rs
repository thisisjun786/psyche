// SPDX-License-Identifier: AGPL-3.0-only
//! Boats that measure the water on their own computers. The hub and the
//! workers come from the shared crate. Only the measuring is this product's.
use psys_fleet::{BoxFuture, records::Exit, spool::Left, worker::*};
use std::{collections::BTreeMap, sync::Arc};

/// The depths, in centimetres, that one boat can reach.
pub struct Boat(pub Arc<BTreeMap<String, u32>>);

impl Runner for Boat {
    /// The payload names a berth. At any other the boat waits to be called back.
    fn run(&self, task: Task) -> BoxFuture<'static, Ended> {
        let depth = task.payload.as_str().and_then(|berth| self.0.get(berth));
        let result = depth.map(|depth| serde_json::json!({ "centimetres": depth }));
        Box::pin(async move {
            if let Some(result) = result {
                return Ended::Finished { ok: true, result };
            }
            task.stopping().await;
            Ended::Terminated(Exit::note("called back"))
        })
    }

    /// A measurement lives inside this process, so nothing outlasts it.
    fn recover(&self, _: Left) -> BoxFuture<'static, Ended> {
        Box::pin(async { Ended::Terminated(Exit::note("the boat was away")) })
    }
}
