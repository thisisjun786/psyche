// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::{Clock, live::Recorder};
use psys_types::Format;

/// A client that starts well and then reports only bookkeeping.
struct Busy;

struct Reporting(Arc<Slot>);

impl Harness for Busy {
    fn program(&self, _: Option<&std::path::Path>) -> Result<PathBuf, ModelError> {
        Ok(PathBuf::new())
    }
    fn login(&self, program: &std::path::Path, _: Option<&std::path::Path>) -> Command {
        Command::new(program)
    }
    fn logout(&self, program: &std::path::Path, _: Option<&std::path::Path>) -> Option<Command> {
        Some(Command::new(program))
    }
    fn measure<'a>(&'a self, _: &'a std::path::Path, _: &'a Arc<Slot>) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
    fn open<'a>(
        &'a self,
        _: &'a std::path::Path,
        slot: &'a Arc<Slot>,
        _: &'a Turn,
    ) -> BoxFuture<'a, Result<Box<dyn Resident>, Halt>> {
        Box::pin(async { Ok(Box::new(Reporting(slot.clone())) as Box<dyn Resident>) })
    }
}

impl Resident for Reporting {
    fn slot(&self) -> &Arc<Slot> {
        &self.0
    }
    fn continues(&self, _: &Turn) -> bool {
        false
    }
    fn resume<'a>(&'a mut self, _: &'a Turn) -> BoxFuture<'a, Result<(), Halt>> {
        Box::pin(async { Ok(()) })
    }
    fn next(&mut self) -> BoxFuture<'_, Result<Vec<Piece>, Halt>> {
        Box::pin(async {
            tokio::time::sleep(SILENCE / 2).await;
            Ok(vec![])
        })
    }
    fn ready(&self) -> bool {
        false
    }
}

struct Still;
impl Clock for Still {
    fn now(&self) -> At {
        At(1)
    }
}

#[tokio::test(start_paused = true)]
async fn a_busy_client_that_never_answers_ends_at_the_deadline() {
    let settings = Subscription {
        provider: Provider::Claude,
        sign_ins: vec![SignIn {
            account: "a".into(),
            directory: None,
            managed: false,
        }],
        pin: None,
        order: vec![],
        program: None,
        state: None,
        oauth: None,
        cutoff: Default::default(),
    };
    let lane = Lane {
        provider: Provider::Claude,
        harness: &Busy,
        program: PathBuf::new(),
        slots: Slots::open(&settings).unwrap(),
        residents: Mutex::default(),
        keeps: RESIDENTS,
    };
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let recorder = Recorder {
        witness: None,
        clock: Arc::new(Still),
        emit: Arc::new(move |measured| sink.lock().unwrap().push(measured)),
    };
    let cancel = Cancel::default();
    let body = br#"{"model":"m","max_tokens":1,"messages":[{"role":"user","content":[]}]}"#;
    let wire = Wire {
        bytes: body.to_vec(),
        plain: body.to_vec(),
        ends: vec![],
        marks: vec![],
        once: false,
    };
    let began = tokio::time::Instant::now();
    let attempt = recorder.start("m".into(), Format::Messages, &cancel);
    let stopped = start(&lane, &wire, attempt, &cancel).await;
    assert_eq!(stopped.err(), Some(later()));
    assert_eq!(began.elapsed(), MAX_ATTEMPT);
    // The provider may have worked the whole time.
    assert_eq!(seen.lock().unwrap()[0].usage.input, None);
}
