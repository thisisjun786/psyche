// SPDX-License-Identifier: AGPL-3.0-only
//! Plugs hear of a stop and of an act with an unknown outcome. They can change neither.
use super::interruptions::{scenarios::scenario, settings};
use super::*;
use psyche_outlets::outlets::{
    Cx, Ended, EndedIn, Look, Plug, PlugError, Plugs, Stopped as StoppedOutlet, StoppedIn,
    Uncertain, UncertainIn,
};
use psyche_runtime::{Live, Stopped as Report, host::dispatch::Dispatcher};
use std::sync::Mutex;

#[derive(Clone, Default)]
struct Heard {
    log: Arc<Mutex<Vec<String>>>,
    broken: bool,
}
impl Heard {
    fn say(&self, line: String) -> Result<(), PlugError> {
        self.log.lock().unwrap().push(line);
        if self.broken {
            return Err(PlugError("failed after it was told".into()));
        }
        Ok(())
    }
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.log.lock().unwrap())
    }
    fn plugs(&self) -> Dispatcher {
        Dispatcher::new(Plugs {
            stopped: vec![Box::new(self.clone())],
            uncertain: vec![Box::new(self.clone())],
            ended: vec![Box::new(self.clone())],
            ..Plugs::default()
        })
        .unwrap()
    }
}
impl Plug<StoppedOutlet> for Heard {
    fn name(&self) -> &str {
        "heard.stopped"
    }
    fn at<'a>(&'a self, input: &'a StoppedIn, _: &'a Cx) -> BoxFuture<'a, Result<(), PlugError>> {
        assert_eq!((&input.owner, &input.session), (&key().owner, &key().name));
        let told = self.say(format!("stopped {}", input.confirmed));
        Box::pin(async { told })
    }
}
impl Plug<Uncertain> for Heard {
    fn name(&self) -> &str {
        "heard.uncertain"
    }
    fn at<'a>(&'a self, input: &'a UncertainIn, _: &'a Cx) -> BoxFuture<'a, Result<(), PlugError>> {
        assert_eq!((&input.owner, &input.session), (&key().owner, &key().name));
        assert_eq!(input.args.0, ARGS);
        let told = self.say(format!("uncertain {} {}", input.tool, input.call_id));
        Box::pin(async { told })
    }
}
impl Plug<Ended> for Heard {
    fn name(&self) -> &str {
        "heard.ended"
    }
    fn at<'a>(&'a self, input: &'a EndedIn, _: &'a Cx) -> BoxFuture<'a, Result<Look, PlugError>> {
        self.log
            .lock()
            .unwrap()
            .push(format!("ended {}", input.label));
        Box::pin(async { Ok(Look::Nothing) })
    }
}

async fn open(parts: Parts, tools: &[&str], how: How) -> (Live, Events) {
    let first = (how == How::Create).then(|| ("go".into(), Delivery::Immediate));
    let live = Icarus::new(parts)
        .open(key(), settings(tools), how, first)
        .await
        .unwrap();
    let events = live.events();
    (live, events)
}
async fn finish(events: &mut Events) {
    timeout(Duration::from_secs(5), async {
        while !matches!(next_action(events).await, EventKind::Ended { .. }) {}
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn an_unknown_outcome_is_told_once_and_permits_no_repeat() {
    const TOOLS: &[&str] = &["read", "notify"];
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    for broken in [false, true] {
        let _ = fs::remove_file(&path);
        let heard = Heard {
            broken,
            ..Heard::default()
        };
        // The model asks again. Policy allows it, but only the person can accept the risk.
        let (mut parts, counts) = scenario(&path, &[TOOLS, &["notify"]], false);
        parts.plugs = heard.plugs();
        let (live, mut events) = open(parts, TOOLS, How::Create).await;
        let question = timeout(Duration::from_secs(5), async {
            loop {
                if let EventKind::Question { id, reason, .. } = next_action(&mut events).await {
                    assert_eq!(reason, Reason::Unknown);
                    return id;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(heard.take(), ["uncertain notify b_0"]);
        assert_eq!(
            live.answer(question, Decision::No).await.unwrap(),
            Status::Taken
        );
        finish(&mut events).await;
        live.close().await.unwrap();
        assert_eq!(*counts.ledger.lock().unwrap(), ["read", "notify"]);
        assert_eq!(heard.take(), ["uncertain notify a_1", "ended Answer"]);
        let journal = fs::read_to_string(&path).unwrap();
        assert_eq!(
            journal.matches("act.uncertain").count(),
            if broken { 2 } else { 0 }
        );

        // Reopening reads the same record and tells nothing twice.
        let (mut parts, _) = scenario(&path, &[], false);
        parts.plugs = heard.plugs();
        let (live, _) = open(parts, TOOLS, How::Resume).await;
        live.close().await.unwrap();
        assert_eq!(heard.take(), Vec::<String>::new());
    }
}

#[tokio::test]
async fn an_outcome_lost_in_a_crash_is_told_after_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chat");
    let (parts, _) = scenario(&path, &[&["send"]], false);
    let (live, mut events) = open(parts, &["send"], How::Create).await;
    finish(&mut events).await;
    live.close().await.unwrap();
    let crashed = path.with_extension("crash");
    let (mut parts, _) = scenario(&crashed, &[], false);
    let heard = Heard::default();
    parts.plugs = heard.plugs();
    let (live, mut events) = open(parts, &["send"], How::Resume).await;
    finish(&mut events).await;
    live.close().await.unwrap();
    assert_eq!(heard.take(), ["uncertain send a_0", "ended Answer"]);
}

#[tokio::test]
async fn a_confirmed_stop_is_told_before_the_end() {
    for broken in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (mut parts, counts) = scenario(&dir.path().join("chat"), &[&["stream"]], false);
        let heard = Heard {
            broken,
            ..Heard::default()
        };
        parts.plugs = heard.plugs();
        let (live, mut events) = open(parts, &["stream"], How::Create).await;
        assert!(matches!(
            next_action(&mut events).await,
            EventKind::ToolStarted { .. }
        ));
        assert_eq!(live.stop().await.unwrap(), Report::Stopped);
        assert_eq!(heard.take(), ["stopped true", "ended Stopped"]);
        // Nothing runs any more, so a second stop has nothing to tell.
        assert_eq!(live.stop().await.unwrap(), Report::Stopped);
        assert_eq!(heard.take(), Vec::<String>::new());
        live.close().await.unwrap();
        assert_eq!(counts.launches.load(SeqCst), 1);
    }
}

/// A command that nobody can confirm as gone until the flag is set.
#[derive(Clone)]
struct Lost(Arc<Counts>, Arc<std::sync::atomic::AtomicBool>);
impl Tools for Lost {
    fn launch(&self, _: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        Box::pin(async move { Ok(Box::new(self.clone()) as Box<dyn Pending>) })
    }
    fn reopen<'a>(&'a self, _: &'a Identity) -> BoxFuture<'a, Reopened> {
        let gone = self.1.load(SeqCst);
        Box::pin(async move {
            if gone {
                Reopened::Gone
            } else {
                Reopened::CannotTell
            }
        })
    }
    fn check<'a>(&'a self, _: Gone<'a>) -> BoxFuture<'a, Effect> {
        panic!("the outcome is already on record")
    }
}
impl Pending for Lost {
    fn identity(&self) -> Identity {
        IDENTITY
    }
    fn release(self: Box<Self>, _: Release<'_>) -> Option<Box<dyn Running>> {
        Some(self)
    }
}
impl Running for Lost {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        self.0.first_started.notify_one();
        Box::pin(std::future::pending())
    }
    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        Box::pin(async {
            Stopped {
                gone: false,
                text: String::new(),
            }
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Then {
    Stop,
    Say,
    Reopen,
}

#[tokio::test]
async fn an_unconfirmed_stop_says_so_and_later_that_it_is_over() {
    for then in [Then::Stop, Then::Say, Then::Reopen] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat");
        let gone = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let heard = Heard::default();
        let fixture = |script: &'static [&'static [&'static str]]| {
            let (mut parts, counts) = scenario(&path, script, false);
            parts.plugs = heard.plugs();
            parts.hands = Some(Arc::new(Lost(counts.clone(), gone.clone())));
            (parts, counts)
        };
        let (parts, counts) = fixture(&[&["send"]]);
        let (mut live, _) = open(parts, &["send"], How::Create).await;
        counts.first_started.notified().await;
        let stopped = timeout(Duration::from_secs(5), live.stop())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(stopped, Report::StillRunning(_)), "{stopped:?}");
        assert_eq!(
            heard.take(),
            ["uncertain send a_0", "stopped false", "ended StillRunning"]
        );
        // Asking again changes nothing, so there is nothing to tell.
        let again = live.stop().await.unwrap();
        assert!(matches!(again, Report::StillRunning(_)), "{again:?}");
        assert_eq!(heard.take(), Vec::<String>::new());

        gone.store(true, SeqCst);
        if then == Then::Reopen {
            drop(live);
            tokio::time::sleep(Duration::from_millis(50)).await;
            live = open(fixture(&[]).0, &["send"], How::Resume).await.0;
        }
        if then == Then::Say {
            let mut events = live.events_after(u64::MAX);
            live.say("go on", Delivery::Immediate).await.unwrap();
            finish(&mut events).await;
            // Ended is published before outlet delivery. A round trip to
            // the writer waits for those notices without changing history.
            live.take_back(MessageId(u64::MAX)).await.unwrap();
            assert_eq!(heard.take(), ["stopped true", "ended Answer"]);
        } else {
            assert_eq!(live.stop().await.unwrap(), Report::Stopped);
            assert_eq!(heard.take(), ["stopped true"]);
        }
        assert_eq!(live.stop().await.unwrap(), Report::Stopped);
        assert_eq!(heard.take(), Vec::<String>::new());
        live.close().await.unwrap();
    }
}
