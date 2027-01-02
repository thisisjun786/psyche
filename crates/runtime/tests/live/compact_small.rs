// SPDX-License-Identifier: AGPL-3.0-only
//! Models that count what they get and refuse what does not fit.
use super::*;
use psys_runtime::SummaryModel;

/// Takes at most `window` tokens of four bytes and answers with its own count.
struct Narrow {
    window: usize,
    taken: Mutex<Vec<String>>,
    refused: Mutex<usize>,
}

impl Narrow {
    fn new(window: usize) -> Arc<Self> {
        Arc::new(Self {
            window,
            taken: Mutex::default(),
            refused: Mutex::default(),
        })
    }

    fn taken(&self) -> Vec<String> {
        self.taken.lock().unwrap().clone()
    }
}

impl Model for Narrow {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        common::render(request)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            if wire.bytes.len() / 4 > self.window {
                *self.refused.lock().unwrap() += 1;
                return Err(ModelError::TooLong);
            }
            let mut taken = self.taken.lock().unwrap();
            taken.push(String::from_utf8(wire.bytes.clone()).unwrap());
            Ok(Box::new(Pieces {
                reader: None,
                wait_for_end: false,
                dropped: None,
                pieces: reply(taken.len()).into_iter(),
            }) as Box<dyn Answering>)
        })
    }
}

fn narrow_parts(dir: &tempfile::TempDir, model: Arc<Narrow>) -> Parts {
    let folder = dir.path().to_owned();
    let store = move |key: &SessionKey| {
        FileStore::open(folder.join(&key.name)).map_err(|e| StoreError::Unsure(e.to_string()))
    };
    let mut parts = Parts::new(model, Gate::new(Box::new(Deny)), store);
    parts.early_summary = false;
    parts
}

/// Say it and return the answer, if one came.
async fn ask(live: &Live, events: &mut Events, words: impl Into<String>) -> Option<String> {
    live.say(words, Delivery::Immediate).await.unwrap();
    match through_end(events).await.pop().unwrap().kind {
        EventKind::Ended { answer, .. } => answer,
        other => panic!("{other:?}"),
    }
}

fn huge() -> String {
    let words: Vec<_> = (0..4000).map(|n| format!("w{n:04}")).collect();
    words.join(" ")
}

#[tokio::test]
async fn a_message_larger_than_the_window_does_not_block_the_ones_after_it() {
    for earlier in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let model = Narrow::new(4000);
        let mut parts = narrow_parts(&dir, model.clone());
        parts.context_window = Some(4000);
        let app = Icarus::new(parts);
        let live = app.open(key(), opening(), How::Create, None).await.unwrap();
        let mut events = live.events();
        if earlier {
            assert!(ask(&live, &mut events, "hello").await.is_some());
        }
        assert_eq!(ask(&live, &mut events, huge()).await, None);
        let before = model.taken().len();
        assert!(ask(&live, &mut events, "still there?").await.is_some());
        // It was read in parts from its first word to its last.
        let read = model.taken()[before..].concat();
        assert!(read.contains("w0000") && read.contains("w3999"));
        assert!(!read.contains("Summary exceeded the context limit"));
        assert!(ask(&live, &mut events, "and now?").await.is_some());
        live.close().await.unwrap();
    }
}

#[tokio::test]
async fn a_person_can_always_ask_for_a_summary() {
    let dir = tempfile::tempdir().unwrap();
    let model = Narrow::new(4000);
    // Nobody knows the window here, so nothing is shortened ahead of time.
    let app = Icarus::new(narrow_parts(&dir, model.clone()));
    let live = app.open(key(), opening(), How::Create, None).await.unwrap();
    let mut events = live.events();
    assert!(ask(&live, &mut events, "hello").await.is_some());
    assert_eq!(ask(&live, &mut events, huge()).await, None);
    assert_eq!(ask(&live, &mut events, "still there?").await, None);
    live.compact_next("the harbour".into()).await.unwrap();
    let before = model.taken().len();
    assert!(ask(&live, &mut events, "and now?").await.is_some());
    let taken = model.taken();
    let parts = &taken[before..taken.len() - 1];
    assert!(parts.len() > 1);
    assert!(parts.iter().all(|part| part.contains("the harbour")));
    assert!(parts.concat().contains("w3999"));
    live.close().await.unwrap();
}

#[tokio::test]
async fn a_smaller_summary_model_reads_the_whole_front_in_parts() {
    let exchange = |n: usize| format!("<<{n}>> {}", "a\u{f6}b ".repeat(700));
    // Its window is known, or only its refusal tells.
    for window in [Some(3000), None] {
        let dir = tempfile::tempdir().unwrap();
        let model = Narrow::new(20_000);
        let cheap = Narrow::new(3000);
        let mut parts = narrow_parts(&dir, model.clone());
        parts.known_window = Some(Arc::new(|_| Some(20_000)));
        let mut route = SummaryModel::new("cheap".into(), cheap.clone());
        route.window = window;
        parts.summary_model = Some(route);
        let app = Icarus::new(parts);
        let live = app.open(key(), opening(), How::Create, None).await.unwrap();
        let mut events = live.events();
        let mut said = 0;
        while cheap.taken().is_empty() {
            assert!(ask(&live, &mut events, exchange(said)).await.is_some());
            said += 1;
            assert!(said < 40, "no cut came");
        }
        live.close().await.unwrap();
        assert_eq!(*model.refused.lock().unwrap(), 0);
        assert_eq!(*cheap.refused.lock().unwrap() > 0, window.is_none());

        let read = cheap.taken();
        assert!(read.len() > 1);
        for (n, part) in read.iter().enumerate().skip(1) {
            assert!(part.contains(&format!("reply {n}")), "part {n}");
        }
        let last = model.taken().pop().unwrap();
        assert!(last.contains(&format!("reply {}", read.len())));
        assert!(!last.contains("Summary exceeded the context limit"));
        // Each exchange was read or still stands there.
        for n in 0..said {
            let mark = format!("<<{n}>>");
            assert!(read.concat().contains(&mark) || last.contains(&mark), "{n}");
        }
    }
}
