// SPDX-License-Identifier: AGPL-3.0-only
#[path = "live_scenes/crashes.rs"]
mod crashes;
#[path = "live_scenes/disk.rs"]
mod disk;
#[path = "live_scenes/model.rs"]
mod model;
#[path = "live_scenes/overflow.rs"]
mod overflow;
#[path = "live_scenes/shell.rs"]
mod shell;

use psyche_outlets::{
    BoxFuture, Store,
    model::{Answering, Model},
    store::{Opened, StoreError, Writer},
};
use psyche_permission::{Gate, Rules};
use psyche_record::{FileStore, Session};
use psyche_runtime::{Decision, EventKind, How as Open, Icarus, Parts, Reason, Stopped};
use psyche_types::*;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::Notify, time::timeout};

const URGENT: &str = "redirect the survey";
const CHILD: &str = "inspect the eastern bridge";
const RESULT: &str = "eastern bridge is clear";
const STALE: &str = "discard this partial summary";
const FRESH: &str = "replacement handoff";
const ACCEPTED: &str = "accepted route handoff";
const ACK: &str = "redirect accepted";
const DONE: &str = "survey complete";
const FORMATS: [Format; 2] = [Format::Messages, Format::Responses];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scene {
    Automatic,
    Overflow,
    Stop,
    StopOverflow,
    Child,
    Shell,
}
impl Scene {
    fn child(self) -> bool {
        matches!(self, Self::Child | Self::Shell)
    }
    fn stop(self) -> bool {
        matches!(self, Self::Stop | Self::StopOverflow)
    }
    fn overflow(self) -> bool {
        matches!(self, Self::Overflow | Self::StopOverflow)
    }
}

struct Allow;
impl Rules for Allow {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(true)
    }
}

fn parent() -> SessionKey {
    SessionKey {
        owner: Owner::new("atlas", "reader", "guide").unwrap(),
        name: "parent".into(),
    }
}

fn settings(dir: &Path, scene: Scene, format: Format) -> Opening {
    let mut tools = vec![psyche_runtime::delegate_tool()];
    if scene == Scene::Shell {
        tools.push(Tool {
            name: "shell".into(),
            about: "Run a command".into(),
            schema: Json(r#"{"type":"object"}"#.into()),
        });
    }
    Opening {
        affinity: parent(),
        format,
        model: "local".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 128,
        lane: Lane("routes".into()),
        fixed: "Survey routes.".into(),
        tail: String::new(),
        shape: None,
        parent: None,
        grant: ChildGrant {
            folder: dir.canonicalize().unwrap().to_str().unwrap().into(),
            tools: tools.iter().map(|t| t.name.clone()).collect(),
            limits: Limits {
                turns: 10,
                retries: 1,
                deaths: 5,
                all_deaths: 8,
                ms: 60000,
            },
        },
        tools,
    }
}

async fn journal(dir: &Path, key: SessionKey) -> Vec<Item> {
    let file = FileStore::open(dir.join(&key.name)).unwrap();
    Session::open(key, RunId(1), &Gate::new(Box::new(Allow)), file)
        .await
        .unwrap()
        .items()
        .unwrap()
        .to_vec()
}

async fn run(dir: &Path, scene: Scene, format: Format, kill: Option<usize>) {
    let resume = dir.join("parent").exists();
    let history = if resume {
        journal(dir, parent()).await
    } else {
        vec![]
    };
    let stopped = history
        .iter()
        .any(|i| matches!(i.event, Entry::Loop(psyche_loop::Event::Stop)));
    let redirected = history
        .iter()
        .any(|i| matches!(&i.event,Entry::Words(m) if m.text == URGENT));
    if scene == Scene::Overflow
        && redirected
        && !history
            .iter()
            .any(|i| matches!(i.event, Entry::Shortened(_)))
    {
        overflow::record(dir, "reopen");
    }
    let ended = history
        .iter()
        .any(|i| matches!(i.event, Entry::Ended { .. }));
    let script = Arc::new(model::Script::new(dir, scene, format, redirected));
    let disk = disk::Factory::new(dir, kill, script.clone());
    let mut parts = Parts::new(script.clone(), Gate::new(Box::new(Allow)), move |key| {
        disk.store(key)
    });
    // On recovery a fresh approval can race the redirect. This scene
    // interrupts a running command, so wait for release unless a previous
    // process already launched it and recovery must only reconcile it.
    let wait_for_shell = scene == Scene::Shell && !dir.join("shell-started").exists();
    let shell = Arc::new(shell::Shell::new(dir));
    if scene == Scene::Shell {
        parts.hands = Some(shell.clone());
    }
    if !scene.child() && !scene.overflow() {
        parts.context_window = Some(2048);
    }
    let first = if scene.child() {
        "choose route".into()
    } else {
        "choose route ".repeat(340)
    };
    let live = Icarus::new(parts)
        .open(
            parent(),
            settings(dir, scene, format),
            Open::Either,
            (!resume).then_some((first, Delivery::Immediate)),
        )
        .await
        .expect("open scene");
    let mut events = live.events_after(0);
    let mut issued = stopped || redirected || ended;
    let mut ready = std::pin::pin!(async {
        script.entered.notified().await;
        if wait_for_shell {
            shell.started().await;
        }
    });
    loop {
        tokio::select! {
            _ = &mut ready, if !issued => {
                issued = true;
                if scene.stop() {
                    assert_eq!(live.stop().await.unwrap(), Stopped::Stopped);
                } else {
                    live.say(URGENT, Delivery::Immediate).await.unwrap();
                    // The command following say runs only after its effects have drained.
                    live.take_back(MessageId(u64::MAX)).await.unwrap();
                }
                if scene.child() {
                    assert!(!script.held.lock().unwrap().as_ref().unwrap().is_cancelled());
                    if wait_for_shell {
                        assert!(dir.join("shell-stopped").exists());
                    }
                } else {
                    let cancelled = script.held.lock().unwrap().as_ref().unwrap().is_cancelled();
                    if scene == Scene::Overflow {
                        assert!(!cancelled, "immediate words cut an active recovery");
                        assert!(fs::read_to_string(dir.join("overflow")).unwrap().ends_with("words\n"));
                    }
                    script.release.notify_one();
                    if scene != Scene::Overflow && !cancelled {
                        fs::write(dir.join("not-cancelled"), []).unwrap();
                    }
                }
            }
            event = events.recv() => match event.expect("driver closed before end").kind {
                EventKind::Question{id,reason,..} => {
                    assert!(resume && scene==Scene::Shell);
                    let decision = if reason==Reason::Permission { Decision::Yes } else { Decision::No };
                    live.answer(id,decision).await.unwrap();
                }
                EventKind::Failure(error) => panic!("{scene:?} {format:?}: {error}"),
                EventKind::Ended{why,answer} => {
                    assert!(issued, "ended before interruption: {why}");
                    if scene.stop() { assert_eq!(why,"Stopped"); assert!(answer.is_none()); }
                    else { assert_eq!(answer.as_deref(),Some(DONE),"{scene:?} {format:?}: {why}"); }
                    break;
                }
                _=>{}
            }
        }
    }
    live.close().await.unwrap();
    let items = journal(dir, parent()).await;
    assert_eq!(
        items
            .iter()
            .filter(|i| matches!(i.event, Entry::Ended { .. }))
            .count(),
        1
    );
    let check_cancellation = || {
        let saved = items
            .iter()
            .any(|i| matches!(&i.event, Entry::Shortened(s) if s.summary.contains(STALE)));
        let cancelled = !dir.join("not-cancelled").exists();
        let sent = dir.join("stale-used").exists();
        assert!(
            cancelled && !saved && !sent,
            "{scene:?} {format:?}: summary cancelled={cancelled}, stale text committed={saved}, stale text sent={sent}"
        );
    };
    let redirects: Vec<_> = items
        .iter()
        .filter_map(|i| match &i.event {
            Entry::Words(m) if m.text == URGENT => Some(m.id),
            _ => None,
        })
        .collect();
    if scene.stop() {
        check_cancellation();
        assert!(redirects.is_empty());
        assert!(!items.iter().any(|i| matches!(i.event, Entry::Shortened(_))));
        assert!(!dir.join("replacement").exists());
        return;
    }
    assert_eq!(redirects.len(), 1);
    assert_eq!(
        items
            .iter()
            .filter(|i| i.event == Entry::Placed(redirects[0]))
            .count(),
        1
    );
    assert!(dir.join("replacement").exists());
    if scene == Scene::Overflow {
        overflow::verify(dir, &items);
        return;
    }
    check_cancellation();
    if scene.child() {
        let starts: Vec<_> = items
            .iter()
            .filter_map(|i| match &i.event {
                Entry::ChildStarted(s) => Some(s),
                _ => None,
            })
            .collect();
        assert_eq!(starts.len(), 1);
        assert_eq!(starts[0].call_id, "survey_one");
        assert_eq!(
            items
                .iter()
                .filter(|i| matches!(&i.event,Entry::Pending{id} if id=="survey_one"))
                .count(),
            1
        );
        let child = journal(dir, starts[0].child.clone()).await;
        assert_eq!(
            child
                .iter()
                .filter(|i| matches!(&i.event, Entry::Words(m) if m.text==CHILD))
                .count(),
            1
        );
        assert_eq!(
            child
                .iter()
                .filter(|i| matches!(&i.event,Entry::Ended{answer:Some(s),..} if s==RESULT))
                .count(),
            1
        );
        let results: Vec<_> = items
            .iter()
            .filter_map(|i| match &i.event {
                Entry::ChildSettled(c) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].call_id, starts[0].call_id);
        assert_eq!(results[0].result, RESULT);
        assert_eq!(results[0].how, ChildHow::Done);
        assert!(dir.join("delivered").exists());
        if scene == Scene::Shell {
            let outcomes: Vec<_> = items
                .iter()
                .filter_map(|item| match &item.event {
                    Entry::ToolResult { id, how, .. } | Entry::LateTool { id, how, .. }
                        if id == "shell_one" =>
                    {
                        Some(*how)
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(outcomes.len(), 1);
            if !resume {
                assert_eq!(outcomes, [How::Unknown]);
                assert!(dir.join("shell-stopped").exists());
            }
        }
    } else {
        assert_eq!(
            items
                .iter()
                .filter(|i| matches!(&i.event,Entry::Shortened(s) if s.summary.contains(FRESH)))
                .count(),
            1
        );
    }
}

async fn exercise(scene: Scene, format: Format) {
    let dir = tempfile::tempdir().unwrap();
    timeout(Duration::from_secs(8), run(dir.path(), scene, format, None))
        .await
        .unwrap_or_else(|_| {
            panic!(
                "{scene:?} {format:?} stalled: {}",
                fs::read_to_string(dir.path().join("trace")).unwrap()
            )
        });
}

macro_rules! cases {
    ($scene:ident,$messages:ident,$responses:ident) => {
        #[tokio::test]
        async fn $messages() {
            exercise(Scene::$scene, FORMATS[0]).await
        }
        #[tokio::test]
        async fn $responses() {
            exercise(Scene::$scene, FORMATS[1]).await
        }
    };
}
cases!(
    Automatic,
    immediate_summary_messages,
    immediate_summary_responses
);
cases!(
    Overflow,
    immediate_overflow_messages,
    immediate_overflow_responses
);
cases!(Stop, stop_summary_messages, stop_summary_responses);
cases!(
    StopOverflow,
    stop_overflow_messages,
    stop_overflow_responses
);
cases!(Child, child_messages, child_responses);
cases!(Shell, child_shell_messages, child_shell_responses);
