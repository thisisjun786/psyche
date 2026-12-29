// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Script only the live handle and directory operations missing from the skeleton.
use psyche_core::cli::{Exit, Options};
use psyche_core::guides::Snapshot;
use psyche_core::input;
use psyche_core::listing::{CacheReceipt, Row};
use psyche_core::program::{Backend, Connection, Failure, Folder, Start};
use psyche_core::protocol::{self, Event, Outcome, QuestionReason, Request};
use psyche_core::session::Input;
use psyche_outlets::{replay::replay, store::StoreError, usage, wire};
use psyche_permission::{Gate, Rules};
use psyche_record::{FileStore, Session};
use psyche_types::{
    Act, Answer, Block, Call, ChildGrant, Delivery, Entry, Format, How, Item, Json, Kind, Lane,
    Limits, Message, MessageId, Opening, Owner, QuestionId, RunId, SessionKey, Stop, Usage, Wire,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc::SyncSender};
use std::{fs, io};
use tokio::runtime::{Builder, Runtime};

struct Deny;

impl Rules for Deny {
    fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
        Some(false)
    }
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct Trace {
    title: Option<String>,
    pub instructions: Option<String>,
    pub guides: Snapshot,
    pub resume_only: Vec<bool>,
    pub closes: usize,
    // Observe the actual sends. Replay never reads these.
    pub sent: Vec<Wire>,
}

pub(super) struct Script {
    pub dir: PathBuf,
    pub traces: Mutex<HashMap<String, Arc<Mutex<Trace>>>>,
    format: Format,
    next_run: AtomicU64,
}

impl Default for Script {
    fn default() -> Self {
        Self::new(Format::Responses)
    }
}

impl Drop for Script {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.dir).unwrap();
    }
}

impl Script {
    pub fn new(format: Format) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "psyche-core-program-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self {
            dir,
            traces: Mutex::default(),
            format,
            next_run: AtomicU64::new(1),
        }
    }

    fn journal(&self, name: &str, run: RunId) -> Result<Journal, Failure> {
        let key = SessionKey {
            owner: Owner::new("psyche", "reader", "script").unwrap(),
            name: name.into(),
        };
        let runtime = Builder::new_current_thread().build()?;
        let store = FileStore::open(self.dir.join(name))?;
        let session = runtime
            .block_on(Session::open(key, run, &Gate::new(Box::new(Deny)), store))
            .map_err(|error| match error {
                StoreError::Taken => Failure::new(Exit::Session, "busy"),
                other => panic!("opening {name}: {other:?}"),
            })?;
        Ok(Journal { runtime, session })
    }

    pub fn items(&self, name: &str) -> Vec<Item> {
        assert!(self.dir.join(name).is_file());
        self.journal(name, RunId(1)).unwrap().items()
    }

    pub fn interrupted(&self) -> Journal {
        self.interrupted_with_note(None)
    }

    fn interrupted_with_note(&self, note: Option<psyche_types::Note>) -> Journal {
        let run = RunId(self.next_run.fetch_add(1, Ordering::Relaxed));
        let mut journal = self.journal("NAME", run).unwrap();
        let options = Options {
            model: Some("M".into()),
            effort: Some("E".into()),
            ..Options::default()
        };
        journal.opening(
            &options,
            self.format,
            &Folder::at(&self.dir, vec![], &options).unwrap(),
        );
        if let Some(note) = note {
            journal.append(Entry::Note("memory".into(), note));
        }
        journal.words("Publish".into(), Delivery::Immediate);
        journal.append(Entry::Placed(MessageId(1)));
        let trace = Arc::new(Mutex::new(Trace::default()));
        journal.attempt(
            &trace,
            Block::Call {
                item_id: None,
                id: "call-1".into(),
                tool: "shell".into(),
                args: Json(r#"{"command":"make publish"}"#.into()),
            },
        );
        self.traces.lock().unwrap().insert("NAME".into(), trace);
        journal
    }
}

pub(super) struct Journal {
    runtime: Runtime,
    session: Session<FileStore>,
}

impl Journal {
    fn items(&self) -> Vec<Item> {
        self.session.items().unwrap().to_vec()
    }

    fn append(&mut self, entry: Entry) -> Item {
        self.runtime.block_on(self.session.record(entry)).unwrap()
    }

    fn opening(&mut self, options: &Options, format: Format, folder: &Folder) {
        use psyche_outlets::outlets::{Cx, OpeningIn, Plugs};
        use psyche_types::{At, Cancel};
        let plugs = psyche_kit::assembly::assemble(
            Plugs::default(),
            folder.instructions.clone(),
            input::opening_notes(&folder.guides),
        );
        let opening = OpeningIn {
            owner: self.session.key().owner.clone(),
            session: self.session.key().name.clone(),
        };
        let cx = Cx {
            utc_offset_min: None,
            now: At(0),
            deadline: At(3000),
            cancel: Cancel::default(),
        };
        let [caller] = plugs.instructing.as_slice() else {
            panic!("expected caller")
        };
        let instructions = self.runtime.block_on(caller.at(&opening, &cx)).unwrap();
        let mut batch = vec![Entry::Opened(Box::new(Opening {
            affinity: self.session.key().clone(),
            format,
            model: options.model.clone().unwrap_or_else(|| "default".into()),
            effort: options.effort.clone().unwrap_or_default(),
            thinking: None,
            max_output: 1024,
            lane: Lane("program".into()),
            fixed: instructions.fixed,
            tail: instructions.session,
            tools: vec![],
            shape: None,
            grant: ChildGrant {
                tools: vec![],
                folder: folder.path.clone(),
                limits: Limits {
                    turns: 10,
                    retries: 0,
                    deaths: 0,
                    all_deaths: 0,
                    ms: 1000,
                },
            },
            parent: None,
        }))];
        for plug in plugs.opening {
            for note in self.runtime.block_on(plug.at(&opening, &cx)).unwrap() {
                batch.push(Entry::Note(plug.name().into(), note));
            }
        }
        self.runtime
            .block_on(self.session.record_batch(batch))
            .unwrap();
    }

    fn words(&mut self, text: String, delivery: Delivery) -> MessageId {
        let id = MessageId(prompts(&self.items()).len() as u64 + 1);
        self.append(Entry::Words(Message { id, delivery, text }));
        id
    }

    fn attempt(&mut self, trace: &Mutex<Trace>, block: Block) -> Item {
        let items = self.items();
        let key = self.session.key();
        let (format, request, reset) = replay(key, &items).unwrap();
        let current = wire::wire(&request, format, &wire::affinity(&request, b"test")).unwrap();
        let previous = items.iter().enumerate().rev().find_map(|(i, item)| {
            let Entry::Used(receipt) = &item.event else {
                return None;
            };
            let (format, prior, _) = replay(key, &items[..i]).unwrap();
            let wire = wire::wire(&prior, format, &wire::affinity(&prior, b"test")).unwrap();
            assert_eq!(wire::front(&wire), (receipt.front_len, receipt.front));
            Some((wire, receipt.as_ref()))
        });
        let n = previous.as_ref().map_or(1, |(_, r)| r.request + 1);
        let sent = 1_700_000_000_000 + n * 1000;
        let receipt = usage::receipt(
            usage::Attempt {
                rejected: false,
                request: n,
                attempt: 1,
                model: &request.model,
                format,
                sent_ms: sent,
                first_piece_ms: Some(sent + 150),
                ended_ms: sent + 400,
                reset,
            },
            &current,
            Usage {
                model: Some("served".into()),
                account: Some("test".into()),
                input: Some(64),
                cache_read: Some((n - 1) * 1024),
                cache_write: Some(1024),
                output: Some(8),
                failure: None,
            },
            previous.as_ref().map(|(wire, receipt)| (wire, *receipt)),
        );
        trace.lock().unwrap().sent.push(current);
        let used = self.append(Entry::Used(Box::new(receipt)));
        let end = if matches!(block, Block::Call { .. }) {
            Stop::Calls
        } else {
            Stop::Done
        };
        self.append(Entry::Answer {
            request: n,
            attempt: 1,
            answer: Answer {
                blocks: vec![block],
                end: Some(end),
                native_stop: None,
            },
        });
        used
    }
}

#[test]
fn offline_cache_reports_exact_positions_while_the_writer_is_open() {
    use psyche_core::{cli::Command, live::App, program::execute};

    let script = Script::default();
    let key = SessionKey {
        owner: Owner::new("psyche", "local", "core").unwrap(),
        name: "offline".into(),
    };
    let store = psyche_record::Sessions::at(&script.dir)
        .create(&key)
        .unwrap();
    let runtime = Builder::new_current_thread().build().unwrap();
    let gate = Gate::new(Box::new(Deny));
    let session = runtime
        .block_on(Session::open(key, RunId(27), &gate, store))
        .unwrap();
    let mut journal = Journal { runtime, session };
    let options = Options::default();
    let folder = Folder::at(&script.dir, vec![], &options).unwrap();
    journal.opening(&options, script.format, &folder);
    let id = journal.words("hello".into(), Delivery::Immediate);
    journal.append(Entry::Placed(id));
    let used = journal.attempt(&Mutex::default(), Block::Text("answer".into()));
    assert_eq!((used.seq, used.run), (4, RunId(27)));
    let Entry::Used(mut receipt) = used.event.clone() else {
        panic!("expected usage");
    };
    receipt.request = 2;
    receipt.rejected = true;
    receipt.first_piece_ms = None;
    receipt.output = None;
    receipt.miss_reason = None;
    let rejected = journal.append(Entry::Used(receipt.clone()));
    assert_eq!((rejected.seq, rejected.run), (6, RunId(27)));

    use psyche_runtime::drive::receipts::{Attempt, FileReceipts, Outlet};
    let files = FileReceipts::at(&script.dir);
    for (agent, engine) in [("core", "moirai"), ("world", "world")] {
        let owner = Owner::new("psyche", "local", agent).unwrap();
        let mut attempt = Attempt {
            engine: engine.into(),
            step: "test-step".into(),
            fence: 123,
            attempt: 5,
            receipt: *receipt.clone(),
        };
        attempt.receipt.rejected = agent == "world";
        attempt.receipt.plain = Some(if agent == "world" { 999999 } else { 17 });
        files.append(&owner, &attempt).unwrap();
        if agent == "world" {
            use std::io::Write;
            fs::OpenOptions::new()
                .append(true)
                .open(files.path(&owner))
                .unwrap()
                .write_all(b"torn")
                .unwrap();
        }
    }
    let mut out = Vec::new();
    let command = Command::Cache {
        sessions: Some(script.dir.clone()),
        session: "offline".into(),
        jsonl: true,
    };
    let exit = execute(
        &App::default(),
        command,
        &script.dir,
        io::empty(),
        &mut out,
        &mut io::sink(),
    )
    .unwrap();
    assert_eq!(exit, Exit::Success);
    let rows: Vec<serde_json::Value> = out
        .split_inclusive(|b| *b == b'\n')
        .map(|line| serde_json::from_slice(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2);
    for (row, item) in rows.iter().zip([used, rejected]) {
        let mut expected = serde_json::to_value(protocol::usage(&item).unwrap()).unwrap();
        expected["engine"] = serde_json::Value::Null;
        expected["cost_usd"] = serde_json::Value::Null;
        expected["session"] = "offline".into();
        assert_eq!(row, &expected);
    }
    assert_eq!(rows[0]["seq"], 4);
    assert_eq!(rows[1]["seq"], 6);
    assert!(rows.iter().all(|row| row["run"] == "27"));
    assert_eq!(rows[0]["rejected"], false);
    assert_eq!(rows[1]["rejected"], true);
    for jsonl in [true, false] {
        let mut all = Vec::new();
        let mut warnings = Vec::new();
        let command = Command::Cache {
            sessions: Some(script.dir.clone()),
            session: String::new(),
            jsonl,
        };
        assert_eq!(
            execute(
                &App::default(),
                command,
                &script.dir,
                io::empty(),
                &mut all,
                &mut warnings
            )
            .unwrap(),
            Exit::Success
        );
        assert!(
            String::from_utf8(warnings)
                .unwrap()
                .contains("1 damaged engine")
        );
        let output = String::from_utf8(all).unwrap();
        if jsonl {
            let all: Vec<serde_json::Value> = output
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();
            assert_eq!(all.len(), 4);
            assert_eq!(all[..2], rows);
            for (row, name) in all[2..].iter().zip(["moirai", "cradle"]) {
                assert_eq!(row["engine"], name);
                assert_eq!(row.get("session"), Some(&serde_json::Value::Null));
                assert_eq!(row["step"], "test-step");
                assert_eq!(row["claim_attempt"], 5);
                assert_eq!(row["fence"], 123);
                assert_eq!(row["rejected"], name == "cradle");
            }
        } else {
            assert!(output.contains("conversation\taccepted=1\tplain=64"));
            assert!(output.contains("engines\taccepted=1\tplain=17"));
            assert!(output.ends_with("misses=0\trejected=1\n"));
        }
    }
}

#[test]
fn a_saved_question_cannot_export_a_private_note() {
    let script = Script::default();
    let mut journal = script.interrupted_with_note(Some(psyche_types::Note {
        text: "private memory".into(),
        from: vec![],
        seen: psyche_types::Seen::ModelOnly,
    }));
    let question = journal.append(Entry::Question {
        why: psyche_types::QuestionWhy::Unknown,
        id: QuestionId(9),
        call_id: "call-1".into(),
        call: Call {
            act: Act {
                id: 0,
                rev: 2,
                kind: Kind::Outward,
            },
            tool: "shell".into(),
            args: r#"{"command":"echo private memory"}"#.into(),
        },
    });
    let err = protocol::permission(&journal.session, &question).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert!(!err.to_string().contains("private memory"));
}

#[test]
fn reopened_permission_uses_first_proposal_and_exact_revised_arguments() {
    let script = Script::default();
    drop(script.interrupted());
    let mut journal = script.journal("NAME", RunId(1)).unwrap();
    let question = journal.append(Entry::Question {
        why: psyche_types::QuestionWhy::Permission,
        id: QuestionId(9),
        call_id: "call-1".into(),
        call: Call {
            act: Act {
                id: 0,
                rev: 2,
                kind: Kind::Outward,
            },
            tool: "shell".into(),
            args: r#"{ "command": "echo revised" }"#.into(),
        },
    });
    drop(journal);
    let reopened = script.journal("NAME", RunId(1)).unwrap();
    let items = reopened.items();
    let saved = items.last().unwrap();
    assert_eq!(saved, &question);
    assert_eq!(
        protocol::permission(&reopened.session, saved).unwrap(),
        Event::Permission {
            seq: 6,
            proposed: 5,
            reason: QuestionReason::Permission,
            run: "1".into(),
            act: 0,
            revision: 2,
            permission: "9".into(),
            call: "call-1".into(),
            tool: "shell".into(),
            arguments: r#"{ "command": "echo revised" }"#.into(),
            reversible: false,
        }
    );
    let other_run = Item {
        run: RunId(2),
        ..question
    };
    assert_eq!(
        protocol::permission(&reopened.session, &other_run)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
}

pub(super) fn prompts(items: &[Item]) -> Vec<&str> {
    items
        .iter()
        .filter_map(|item| match &item.event {
            Entry::Words(message) => Some(message.text.as_str()),
            _ => None,
        })
        .collect()
}

pub(super) struct Live {
    opened_at: u64,
    journal: Journal,
    trace: Arc<Mutex<Trace>>,
    events: SyncSender<Input>,
}

impl Backend for Script {
    type Live = Live;

    fn list(&self, dir: &Path) -> Result<Vec<Row>, Failure> {
        assert_eq!(dir, Path::new("DIR"));
        Ok(self
            .traces
            .lock()
            .unwrap()
            .iter()
            .map(|(id, trace)| Row {
                id: id.clone(),
                title: trace.lock().unwrap().title.clone(),
                started: 1,
                last: 2,
                end: "done".into(),
                damaged: false,
            })
            .collect())
    }

    fn receipts(&self, dir: &Path, session: &str) -> Result<Vec<CacheReceipt>, Failure> {
        assert_eq!(dir, Path::new("DIR"));
        Ok(self
            .items(session)
            .into_iter()
            .filter_map(|item| match item.event {
                Entry::Used(receipt) => Some((Some((item.seq, item.run)), *receipt)),
                _ => None,
            })
            .collect())
    }

    fn fork(&self, dir: &Path, from: &str, to: &str) -> Result<(), Failure> {
        assert_eq!(dir, Path::new("DIR"));
        assert!(!self.dir.join(to).exists());
        let items = self.items(from);
        let mut copy = self.journal(to, items[0].run)?;
        for item in items {
            assert_eq!(item.run, copy.session.run(), "single-run fork fixture");
            let saved = copy
                .runtime
                .block_on(copy.session.record_at(item.at, item.event.clone()))
                .unwrap();
            assert_eq!(saved, item);
        }
        self.traces.lock().unwrap().entry(to.into()).or_default();
        Ok(())
    }

    fn open(
        &self,
        dir: &Path,
        options: Options,
        start: Start,
        folder: Folder,
        events: SyncSender<Input>,
    ) -> Result<Live, Failure> {
        assert_eq!(dir, Path::new("DIR"));
        let name = options.session.as_deref().unwrap();
        let resume_only = matches!(start, Start::Resume);
        if resume_only && !self.dir.join(name).exists() {
            return Err(Failure::new(Exit::Session, "missing session"));
        }
        let run = RunId(self.next_run.fetch_add(1, Ordering::Relaxed));
        let mut journal = self.journal(name, run)?;
        let items = journal.items();
        let opened_at = items.last().map_or(0, |item| item.seq);
        let resumed = !items.is_empty();
        // This fixture interrupts exactly after the answer proposing the shell.
        let pending = items.last().filter(|item| {
            matches!(&item.event, Entry::Answer { answer, .. } if answer.end == Some(Stop::Calls))
        });
        if let Some(first) = items.first() {
            let Entry::Opened(open) = &first.event else {
                panic!("missing opening");
            };
            let code = if pending.is_some() {
                Exit::Usage
            } else {
                Exit::Session
            };
            if options.model.as_ref().is_some_and(|m| m != &open.model) {
                return Err(Failure::new(code, "model"));
            }
            if options.effort.as_ref().is_some_and(|e| e != &open.effort) {
                return Err(Failure::new(code, "effort"));
            }
            if let Some(proposal) = pending {
                // Session binds the run at open. Continue with the original ID.
                drop(journal);
                journal = self.journal(name, proposal.run)?;
                assert_eq!(journal.items(), items);
            }
        } else {
            journal.opening(&options, self.format, &folder);
        }
        let guides = folder.guides;
        let trace = self
            .traces
            .lock()
            .unwrap()
            .entry(name.into())
            .or_default()
            .clone();
        {
            let mut state = trace.lock().unwrap();
            if !resumed {
                state.title = options.name;
                state.instructions = options.instructions;
                state.guides = guides;
            } else if pending.is_none()
                && let Some(note) = psyche_core::guides::change_note(&state.guides, &guides)
            {
                journal.append(Entry::Note("folder".into(), input::guide_note(note)));
                state.guides = guides;
            }
            state.resume_only.push(resume_only);
        }
        let first = match start {
            Start::Run(text) => Some(journal.words(
                text,
                if pending.is_some() {
                    Delivery::Boundary
                } else {
                    Delivery::Immediate
                },
            )),
            _ => None,
        };
        let mut live = Live {
            opened_at,
            journal,
            trace,
            events,
        };
        live.emit(Event::Ready {
            version: 1,
            session: name.into(),
            resumed,
        });
        if let Some(id) = first {
            live.accept(id, pending);
        }
        Ok(live)
    }
}

impl Live {
    fn emit(&self, event: Event) {
        self.events.send(Input::live(event)).unwrap();
    }

    fn accept(&mut self, id: MessageId, pending: Option<&Item>) {
        let run = self.journal.session.run().0.to_string();
        self.emit(Event::Accepted {
            id: 1,
            run: run.clone(),
            message: format!("m{}", id.0),
        });
        let Some(proposal) = pending else {
            self.finish(id);
            return;
        };
        let Entry::Answer { answer, .. } = &proposal.event else {
            unreachable!()
        };
        let [Block::Call { id, tool, args, .. }] = answer.blocks.as_slice() else {
            panic!("expected the interrupted shell call")
        };
        let question = self.journal.append(Entry::Question {
            why: psyche_types::QuestionWhy::Unknown,
            id: QuestionId(1),
            call_id: id.clone(),
            call: Call {
                act: Act {
                    id: 0,
                    rev: 0,
                    kind: Kind::Outward,
                },
                tool: tool.clone(),
                args: args.0.clone(),
            },
        });
        let event = protocol::permission(&self.journal.session, &question).unwrap();
        assert!(matches!(&event, Event::Permission { proposed, .. } if *proposed == proposal.seq));
        self.emit(event);
    }

    fn finish(&mut self, id: MessageId) {
        self.journal.append(Entry::Placed(id));
        let session = &self.journal.session;
        let items = self.journal.items();
        let (_, request, _) = replay(session.key(), &items).unwrap();
        let Some(Block::Text(text)) = request.messages.last().unwrap().blocks.last() else {
            panic!("expected placed words")
        };
        let run = session.run().0;
        let turn = items
            .iter()
            .filter(|item| matches!(item.event, Entry::Ended { .. }))
            .count()
            + 1;
        let answer = format!("{}-{turn} answered {text}", session.key().name);
        let used = self
            .journal
            .attempt(&self.trace, Block::Text(answer.clone()));
        self.emit(protocol::usage(&used).unwrap());
        let end = self.journal.append(Entry::Ended {
            why: "done".into(),
            answer: Some(answer.clone()),
        });
        self.emit(Event::Done {
            seq: end.seq,
            run: run.to_string(),
            answer,
        });
    }
}

impl Connection for Live {
    fn opened_at(&self) -> u64 {
        self.opened_at
    }

    fn send(&mut self, request: Request) -> io::Result<Vec<Event>> {
        if let Request::Decision {
            id,
            run,
            act,
            revision,
            permission,
            allow,
            refusal_reason: None,
        } = request
        {
            assert_eq!(run, self.journal.session.run().0.to_string());
            assert_eq!((act, revision, permission.as_str()), (0, 0, "1"));
            assert!(!allow, "run must never repeat an uncertain act");
            let items = self.journal.items();
            let [.., words, question] = items.as_slice() else {
                panic!("expected boundary words and a question")
            };
            let Entry::Words(message) = &words.event else {
                panic!("new words must be recorded before revival")
            };
            assert_eq!(message.delivery, Delivery::Boundary);
            let Entry::Question {
                why: psyche_types::QuestionWhy::Unknown,
                id: q,
                call_id,
                call,
            } = &question.event
            else {
                panic!("expected an open question")
            };
            let closed = self
                .journal
                .append(Entry::QuestionClosed { id: *q, yes: allow });
            self.emit(Event::PermissionClosed {
                seq: closed.seq,
                run: run.clone(),
                act,
                revision,
                permission,
            });
            let result = self.journal.append(Entry::ToolResult {
                id: call_id.clone(),
                text: "unknown".into(),
                how: How::Unknown,
                view: 0..7,
            });
            self.emit(Event::ToolEnded {
                seq: result.seq,
                run,
                call: call_id.clone(),
                tool: call.tool.clone(),
                outcome: Outcome::Unknown,
            });
            self.finish(message.id);
            return Ok(vec![Event::Decision {
                id,
                taken: true,
                refusal_reason: None,
            }]);
        }
        let Request::Prompt { id: 1, text } = request else {
            panic!("expected the first prompt, got {request:?}");
        };
        assert_eq!(self.opened_at, 0, "expected first text at open");
        let id = self.journal.words(text, Delivery::Immediate);
        self.accept(id, None);
        Ok(vec![])
    }

    fn add_note(&mut self, note: String, guides: &Snapshot) -> io::Result<()> {
        self.journal
            .append(Entry::Note("folder".into(), input::guide_note(note)));
        self.trace.lock().unwrap().guides = guides.clone();
        Ok(())
    }

    fn close(self) -> io::Result<()> {
        self.trace.lock().unwrap().closes += 1;
        Ok(())
    }
}
