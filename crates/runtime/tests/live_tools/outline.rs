// SPDX-License-Identifier: AGPL-3.0-only
//! The host shortens a finished result once, before it is recorded.
use super::*;
use psys_runtime::{Outline, Printed, Shown};
use std::sync::Mutex;

/// Reads twice, then finishes.
#[derive(Default)]
struct Twice(Mutex<Vec<Wire>>);

struct Stream(std::vec::IntoIter<Piece>);
impl Answering for Stream {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

impl Model for Twice {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        psys_outlets::wire::wire(request, Format::Messages, "stable")
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        let mut sent = self.0.lock().unwrap();
        sent.push(wire.clone());
        let pieces = if sent.len() < 3 {
            let call = Block::Call {
                item_id: None,
                id: format!("call_{}", sent.len()),
                tool: "read".into(),
                args: Json(ARGS.into()),
            };
            vec![
                Piece::Text("Looking.".into()),
                Piece::Block(call),
                Piece::End(Stop::Calls),
            ]
        } else {
            vec![Piece::Text("finished".into()), Piece::End(Stop::Done)]
        };
        Box::pin(async { Ok(Box::new(Stream(pieces.into_iter())) as Box<dyn Answering>) })
    }
}

fn text() -> String {
    (0..200).map(|n| format!("줄 {n}\n")).collect()
}

struct Wordy(Hands);
struct Ready(Waiting);
struct Done;

impl Tools for Wordy {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        let waiting = Waiting {
            journal: self.0.journal.clone(),
            counts: self.0.counts.clone(),
            begun,
        };
        Box::pin(async { Ok(Box::new(Ready(waiting)) as Box<dyn Pending>) })
    }
    fn reopen<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Reopened> {
        self.0.reopen(identity)
    }
    fn check<'a>(&'a self, gone: Gone<'a>) -> BoxFuture<'a, Effect> {
        self.0.check(gone)
    }
}
impl Pending for Ready {
    fn final_call(&self) -> Option<&Call> {
        self.0.final_call()
    }
    fn identity(&self) -> Identity {
        IDENTITY
    }
    fn release(self: Box<Self>, _: Release<'_>) -> Option<Box<dyn Running>> {
        Some(Box::new(Done))
    }
}
impl Running for Done {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        Box::pin(async { ActResult::Completed(text()) })
    }
    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        panic!("it has finished")
    }
}

#[derive(Default)]
struct Folds {
    asked: Mutex<Vec<Printed>>,
    /// Never answers, and tells that it was asked.
    silent: Option<Notify>,
}
impl Outline for Folds {
    fn outline(&self, printed: Printed, _: Cancel) -> BoxFuture<'_, Shown> {
        // Another answer each time, so that a second look would show.
        let mut asked = self.asked.lock().unwrap();
        let from = 6 + 6 * asked.len();
        asked.push(printed);
        Box::pin(async move {
            if let Some(told) = &self.silent {
                told.notify_one();
                std::future::pending::<()>().await;
            }
            Shown::Without(vec![from..60, 120..240, 600..900])
        })
    }
}

async fn start(
    dir: &Path,
    folds: Folds,
    look_back: bool,
) -> (psys_runtime::Live, Arc<Twice>, Arc<Folds>) {
    let (mut parts, model, counts) = fixture(&dir.join("chat"), Twice::default(), false);
    let folds = Arc::new(folds);
    parts.outline = Some(folds.clone());
    parts.hands = Some(Arc::new(Wordy(Hands {
        journal: dir.join("chat"),
        counts,
    })));
    let mut opening = opening("read");
    if look_back {
        let name = psys_types::output::LOOK_BACK;
        let tool = Tool {
            name: name.into(),
            ..opening.tools[0].clone()
        };
        opening.tools.push(tool);
        opening.grant.tools.push(name.into());
    }
    let live = Icarus::new(parts)
        .open(
            key(),
            opening,
            How::Create,
            Some(("go".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    (live, model, folds)
}

async fn end(live: &psys_runtime::Live) -> String {
    let mut events = live.events();
    timeout(Duration::from_secs(10), async {
        loop {
            if let EventKind::Ended { why, .. } = events.recv().await.unwrap().kind {
                return why;
            }
        }
    })
    .await
    .unwrap()
}

async fn results(live: &psys_runtime::Live, path: &Path) -> Vec<(u64, String, usize)> {
    live.close().await.unwrap();
    let store = FileStore::open(path.join("chat")).unwrap();
    let gate = Gate::new(Box::new(Policy { ask: false }));
    let session = psys_session_journal::Session::open(key(), RunId(9), &gate, store)
        .await
        .unwrap();
    let items = session.items().unwrap().iter();
    items
        .filter_map(|item| match &item.event {
            Entry::ToolResult { text, gaps, .. } => {
                Some((item.seq, text.clone(), gaps.iter().map(|g| g.len()).sum()))
            }
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_result_is_shortened_once_and_no_sent_byte_changes() {
    let dir = tempfile::tempdir().unwrap();
    let (live, model, folds) = start(dir.path(), Folds::default(), true).await;
    assert_eq!(end(&live).await, "Answer");
    let saved = results(&live, dir.path()).await;
    // The journal holds every byte of both.
    assert_eq!(saved.len(), 2);
    assert!(
        saved
            .iter()
            .all(|(_, kept, left)| *kept == text() && *left > 400)
    );

    let sent = model.0.lock().unwrap();
    assert!(sent[1].is_continued_by(&sent[2]));
    let result = |wire: &Wire, at: usize| {
        let body: serde_json::Value = serde_json::from_slice(&wire.bytes).unwrap();
        body["messages"][at]["content"][0]["content"].to_string()
    };
    let first = result(&sent[1], 2);
    let marks = format!(
        "Use look_back with seq {} and offset 6 to read them.",
        saved[0].0
    );
    assert!(
        first.contains(&marks) && first.contains("offset 120 "),
        "{first}"
    );
    assert_eq!(result(&sent[2], 2), first);

    let asked = folds.asked.lock().unwrap();
    assert_eq!(asked.len(), 2);
    assert_eq!((&*asked[0].text, asked[0].local), (&*text(), false));
    let focus = &asked[1].focus;
    assert_eq!((&*focus.task, &*focus.said), ("go", "Looking."));
    assert_eq!(
        focus.commands,
        [format!("read {ARGS}"), format!("read {ARGS}")]
    );
}

#[tokio::test]
async fn nothing_is_left_out_where_nobody_could_read_it_again() {
    let dir = tempfile::tempdir().unwrap();
    let (live, _, folds) = start(dir.path(), Folds::default(), false).await;
    assert_eq!(end(&live).await, "Answer");
    let saved = results(&live, dir.path()).await;
    assert!(
        saved
            .iter()
            .all(|(_, kept, left)| *kept == text() && *left == 0)
    );
    assert!(folds.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_stop_never_waits_for_advice_and_keeps_the_result() {
    let dir = tempfile::tempdir().unwrap();
    let silent = Folds {
        silent: Some(Notify::new()),
        ..Folds::default()
    };
    let (live, _, folds) = start(dir.path(), silent, true).await;
    folds.silent.as_ref().unwrap().notified().await;
    let started = std::time::Instant::now();
    live.stop().await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(3));
    let saved = results(&live, dir.path()).await;
    assert_eq!(saved.len(), 1);
    assert_eq!((&*saved[0].1, saved[0].2), (&*text(), 0));
}
