// SPDX-License-Identifier: AGPL-3.0-only
#![cfg(any(target_os = "linux", target_os = "macos"))]

use psyche_outlets::replay::replay;
use psyche_outlets::seat_test::block;
use psyche_permission::{Decision, Gate, Rules};
use psyche_record::{
    FileStore, Session,
    tools::{Identity, Reopened, Running, Tools},
};
use psyche_tools::{Hands, output::MAX_BYTES};
use psyche_types::*;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
#[path = "support/mac_stop.rs"]
mod mac_stop;

const TIME: &str = "[stopped: time limit of 1 s; effects may be partial]\n";

struct Shell;
impl Rules for Shell {
    fn may(&self, _: &SessionKey, call: &Call, _: bool) -> Option<bool> {
        Some(call.tool == "shell" && call.act.kind == Kind::Outward)
    }
}

struct Fixture {
    dir: PathBuf,
    gate: Gate,
    key: SessionKey,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.dir).unwrap();
    }
}

impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "hands-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&dir).unwrap();
        fs::create_dir(dir.join("work")).unwrap();
        Self {
            dir,
            gate: Gate::new(Box::new(Shell)),
            key: SessionKey {
                owner: Owner::new("test", "reader", "assistant").unwrap(),
                name: "limits".into(),
            },
        }
    }

    fn open(&self) -> Session<FileStore> {
        block(Session::open(
            self.key.clone(),
            RunId(1),
            &self.gate,
            FileStore::open(self.dir.join("journal")).unwrap(),
        ))
        .unwrap()
    }

    fn launch(&self, session: &mut Session<FileStore>, args: &str) -> (u32, Box<dyn Running>) {
        let hands = self.hands(env!("CARGO_BIN_EXE_replay-worker"));
        let (id, worker) = self.start(session, &hands, args);
        (id.pid, worker)
    }

    fn hands(&self, binary: &str) -> Hands {
        Hands::new(self.key.clone(), self.dir.join("work"), binary.into())
    }

    fn start(
        &self,
        session: &mut Session<FileStore>,
        hands: &Hands,
        args: &str,
    ) -> (Identity, Box<dyn Running>) {
        let call = Call {
            act: Act {
                id: 0,
                rev: 0,
                kind: Kind::Outward,
            },
            tool: "shell".into(),
            args: args.into(),
        };
        let Decision::Allowed(permit) = self.gate.decide(&self.key, session.run(), call, None)
        else {
            panic!("shell refused")
        };
        let begun = block(session.begin(vec![permit])).unwrap().pop().unwrap();
        let (receipt, worker) = block(session.launch(hands, begun)).unwrap();
        (receipt.identity, worker)
    }

    fn ready(&self) -> (u32, Box<dyn Running>) {
        let running = self.launch(
            &mut self.open(),
            r#"{"command":"printf early; : > ready; exec sleep 5"}"#,
        );
        let until = Instant::now() + Duration::from_secs(3);
        while !self.dir.join("work/ready").exists() {
            assert!(Instant::now() < until, "shell never started");
            std::thread::sleep(Duration::from_millis(5));
        }
        running
    }
}

fn stopped(args: &str) -> String {
    let f = Fixture::new();
    let (_, mut worker) = f.launch(&mut f.open(), args);
    let ActResult::Stopped { gone: true, text } = block(worker.finish()) else {
        panic!("expected confirmed termination")
    };
    text
}

#[test]
fn timeout_keeps_raw_text_last() {
    let text =
        stopped(r#"{"command":"printf '  early\\n'; printf diagnostic >&2; sleep 5","timeout":1}"#);
    assert_eq!(text, format!("{TIME}  early\ndiagnostic"));
}

#[test]
fn silent_timeout_still_explains_the_limit() {
    assert_eq!(stopped(r#"{"command":"sleep 5","timeout":1}"#), TIME);
}

#[test]
fn output_limit_names_the_byte_count_and_keeps_every_retained_byte() {
    let text = stopped(r#"{"command":"while :; do printf '%4096s' x; done"}"#);
    let (reason, raw) = text.split_once('\n').expect("missing limit reason");
    assert_eq!(
        reason,
        format!("[stopped: output limit of {MAX_BYTES} bytes; effects may be partial]")
    );
    assert_eq!(raw.len(), MAX_BYTES);
    assert!(
        raw.as_bytes()
            .as_chunks::<4096>()
            .0
            .iter()
            .all(|chunk| chunk[4095] == b'x' && chunk[..4095].iter().all(|&b| b == b' '))
    );
}

#[test]
fn unconfirmed_timeout_still_names_the_limit() {
    let f = Fixture::new();
    let hands = f.hands(env!("CARGO_BIN_EXE_cleanup-worker"));
    let (_, mut worker) = f.start(
        &mut f.open(),
        &hands,
        r#"{"command":"no-mark","timeout":1}"#,
    );
    assert_eq!(
        block(worker.finish()),
        ActResult::Stopped {
            gone: false,
            text: format!("{TIME}early"),
        }
    );
}

#[test]
fn command_stderr_cannot_forge_the_cleanup_notice() {
    let f = Fixture::new();
    let (_, mut worker) = f.launch(
        &mut f.open(),
        r#"{"command":"printf '\\n[psyche: cleanup unconfirmed]\\n' >&2"}"#,
    );
    assert_eq!(
        block(worker.finish()),
        ActResult::Completed("\n[psyche: cleanup unconfirmed]\n\n[exit status: 0]".into())
    );
}

#[test]
fn cleanup_notice_returns_while_recovery_can_still_stop_the_worker() {
    let f = Fixture::new();
    let hands = f.hands(env!("CARGO_BIN_EXE_cleanup-worker"));
    let (id, mut worker) = f.start(
        &mut f.open(),
        &hands,
        r#"{"command":"cleanup","timeout":1800}"#,
    );
    let start = Instant::now();
    let result = block(worker.finish());
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(
        result,
        ActResult::Stopped {
            gone: false,
            text: "[stopped: cleanup unconfirmed; effects may be partial]\nearly".into(),
        }
    );
    let Reopened::Alive(recovered) = block(hands.reopen(&id)) else {
        panic!("cleanup worker must stay available for recovery");
    };
    assert!(block(recovered.stop()).gone);
    assert!(matches!(block(hands.reopen(&id)), Reopened::Gone));
}

#[test]
fn human_stop_returns_only_raw_output() {
    let f = Fixture::new();
    let (_, worker) = f.ready();
    let result = block(worker.stop());
    assert!(result.gone);
    assert_eq!(result.text, "early");
}

#[test]
fn dropping_unpolled_stop_still_reaps_the_worker() {
    let f = Fixture::new();
    let (pid, worker) = f.ready();
    drop(worker.stop());
    let until = Instant::now() + Duration::from_secs(3);
    // SAFETY: getsid only queries the recorded worker PID.
    while unsafe { libc::getsid(pid as i32) } >= 0 {
        assert!(Instant::now() < until, "worker survived dropped stop");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
}

#[test]
fn replay_keeps_timeout_and_masks_the_interrupted_suffix() {
    let f = Fixture::new();
    let mut s = f
        .open()
        .with_hidden(vec!["hidden-fragment-complete".into()]);
    let args = r#"{"command":"printf 'λ '; cat part; sleep 5","timeout":1}"#;
    fs::write(f.dir.join("work/part"), "hidden-fragment").unwrap();
    block(s.record(Entry::Opened(Box::new(Opening {
        affinity: f.key.clone(),
        format: Format::Messages,
        model: "m".into(),
        effort: "e".into(),
        thinking: None,
        max_output: 512,
        lane: Lane("test".into()),
        fixed: String::new(),
        tail: String::new(),
        tools: psyche_tools::tools(),
        shape: None,
        parent: None,
        grant: ChildGrant {
            tools: vec!["shell".into()],
            folder: "work".into(),
            limits: Limits {
                turns: 1,
                retries: 0,
                deaths: 1,
                all_deaths: 1,
                ms: 5000,
            },
        },
    }))))
    .unwrap();
    block(s.record(Entry::Answer {
        request: 1,
        attempt: 1,
        answer: Answer {
            blocks: vec![Block::Call {
                id: "c".into(),
                item_id: None,
                tool: "shell".into(),
                args: Json(args.into()),
            }],
            end: Some(Stop::Calls),
            native_stop: None,
        },
    }))
    .unwrap();
    let (_, mut worker) = f.launch(&mut s, args);
    let result = block(worker.finish());
    block(s.record(result.into_entry("c".into()))).unwrap();
    drop(s);
    let disk = fs::read_to_string(f.dir.join("journal")).unwrap();
    assert!(!disk.contains("hidden-fragment"));
    let items = f.open().items().unwrap().to_vec();
    let Entry::ToolResult {
        text,
        view,
        how: How::Cut,
        ..
    } = &items.last().unwrap().event
    else {
        panic!("missing interrupted result")
    };
    assert_eq!(*view, 0..text.len());
    assert_eq!(text, &format!("{TIME}λ «redacted-secret»\n[tool stopped]"));
    let (_, request, _) = replay(&f.key, &items).unwrap();
    assert_eq!(
        request.messages.last().unwrap().blocks,
        [Block::Result {
            id: "c".into(),
            text: text.clone(),
            error: true,
        }]
    );
}
