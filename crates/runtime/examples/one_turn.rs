// SPDX-License-Identifier: MIT
// Copyright (c) 2026 LINA
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all
// copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.
//! Run offline with `cargo run -p psyche-runtime --example one_turn`.

use psyche_outlets::wire::{affinity, wire};
use psyche_outlets::{
    BoxFuture,
    model::{Answering, Model},
    store::StoreError,
};
use psyche_permission::{Gate, Rules};
use psyche_record::FileStore;
use psyche_runtime::{EventKind, How, Icarus, Parts};
use psyche_types::*;
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let journal = dir.path().join("chat");
    let parts = Parts::new(Arc::new(Script), Gate::new(Box::new(NoTools)), move |_| {
        FileStore::open(&journal).map_err(|e| StoreError::Unsure(e.to_string()))
    });
    let runtime = Icarus::new(parts);
    let key = SessionKey {
        owner: Owner::new("example", "reader", "guide").unwrap(),
        name: "chat".into(),
    };
    let opening = Opening {
        affinity: key.clone(),
        format: Format::Messages,
        model: "script".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 64,
        lane: Lane("chat".into()),
        fixed: "Answer briefly.".into(),
        tail: String::new(),
        tools: vec![],
        shape: None,
        grant: ChildGrant {
            folder: dir.path().display().to_string(),
            tools: vec![],
            limits: Limits {
                turns: 1,
                retries: 0,
                deaths: 0,
                all_deaths: 0,
                ms: 5000,
            },
        },
        parent: None,
    };
    let first = Some(("What is two plus two?".into(), Delivery::Boundary));
    let live = runtime.open(key, opening, How::Create, first).await?;
    let mut events = live.events();
    while let Some(event) = events.recv().await {
        if let EventKind::Ended { answer, .. } = event.kind {
            println!("{}", answer.ok_or("turn ended without an answer")?);
            break;
        }
    }
    live.close().await?;
    Ok(())
}

struct NoTools;

impl Rules for NoTools {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(false)
    }
}

struct Script;

impl Model for Script {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        wire(request, Format::Messages, &affinity(request, b"example"))
    }

    fn send<'a>(
        &'a self,
        _: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async {
            let pieces = [Piece::Text("Four.".into()), Piece::End(Stop::Done)];
            Ok(Box::new(Reply(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

struct Reply(std::array::IntoIter<Piece, 2>);

impl Answering for Reply {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}
