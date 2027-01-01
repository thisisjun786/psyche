// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::{
    model::{Answering, Format, Model, ModelError, Piece, Request, Reset, Stop, Wire},
    usage::{MeasuredModel, Measurement},
    wire::{front, wire},
};
use psys_runtime::{
    drive::receipts::{Attempt, FileReceipts, Mark, Outlet, Recorded, Source},
    host::private::PrivateHost,
};
use std::{fs, sync::Mutex};

enum Reply {
    Retry,
    Missing,
    Duplicate,
    Long,
    CountedRejection,
    Answer,
    Cancel(Cancel),
    Failed,
    Deferred,
}

type Emit = Arc<dyn Fn(Measurement) + Send + Sync>;

#[derive(Clone)]
struct Provider {
    script: Arc<Mutex<std::vec::IntoIter<Reply>>>,
    emit: Option<Emit>,
}

impl MeasuredModel for Provider {
    fn observed(&self, emit: Emit) -> Arc<dyn Model> {
        Arc::new(Self {
            emit: Some(emit),
            ..self.clone()
        })
    }
}

struct Stream {
    emit: Emit,
    pieces: std::vec::IntoIter<Piece>,
    cancel: Option<Cancel>,
    rejected: bool,
}

fn measurement(usage: Usage) -> Measurement {
    Measurement {
        rejected: false,
        model: "script".into(),
        format: Format::Messages,
        sent: At(10),
        first_piece: usage.output.map(|_| At(11)),
        ended: At(12),
        usage,
        cost_usd: None,
        retry_reason: None,
    }
}

fn counts() -> Usage {
    Usage {
        route: Some("script-route".into()),
        model: Some("actual".into()),
        account: Some("pool".into()),
        input: Some(17),
        output: Some(2),
        cache_read: Some(5),
        cache_write: Some(1),
        failure: None,
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        (self.emit)(Measurement {
            rejected: self.rejected,
            first_piece: (!self.rejected).then_some(At(11)),
            ..measurement(counts())
        });
    }
}

impl Answering for Stream {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async move {
            if let Some(cancel) = self.cancel.take() {
                cancel.cancel();
                return std::future::pending().await;
            }
            self.pieces
                .next()
                .map(Ok)
                .or_else(|| self.rejected.then_some(Err(ModelError::TooLong)))
        })
    }
}

impl Model for Provider {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        wire(request, Format::Messages, "test")
    }

    fn send<'a>(
        &'a self,
        _: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async move {
            let emit = self.emit.clone().unwrap_or_else(|| Arc::new(|_| {}));
            let reply = self.script.lock().unwrap().next().expect("unexpected send");
            let error = match reply {
                Reply::Missing => return Err(ModelError::Later { after_ms: Some(1) }),
                Reply::Duplicate => {
                    emit(measurement(Usage::default()));
                    ModelError::Later { after_ms: Some(1) }
                }
                Reply::Retry => ModelError::Later { after_ms: Some(1) },
                Reply::Long => ModelError::TooLong,
                Reply::Failed => ModelError::Fatal("offline".into()),
                Reply::Deferred => {
                    return Err(ModelError::BudgetDeferred(psys_types::BudgetStop::Busy));
                }
                Reply::CountedRejection | Reply::Answer | Reply::Cancel(_) => {
                    let rejected = matches!(reply, Reply::CountedRejection);
                    let cancel = if let Reply::Cancel(c) = reply {
                        Some(c)
                    } else {
                        None
                    };
                    let mut pieces = vec![Piece::Usage(counts())];
                    if !rejected {
                        pieces.extend([Piece::Text("75231".into()), Piece::End(Stop::Done)]);
                    }
                    return Ok(Box::new(Stream {
                        emit,
                        pieces: pieces.into_iter(),
                        cancel,
                        rejected,
                    }) as Box<dyn Answering>);
                }
            };
            emit(measurement(Usage::default()));
            Err(error)
        })
    }
}

async fn run(path: &Path, now: u64, replies: Vec<Reply>, cancel: &Cancel) -> Work {
    run_with(path, now, replies, cancel, Arc::new(FileReceipts::at(path))).await
}

async fn run_with(
    path: &Path,
    now: u64,
    replies: Vec<Reply>,
    cancel: &Cancel,
    outlet: Arc<dyn Outlet>,
) -> Work {
    let model = Arc::new(Provider {
        script: Arc::new(Mutex::new(replies.into_iter())),
        emit: None,
    });
    let host = PrivateHost::recording(model, 64, outlet);
    drive(path, now, cancel, &host).await
}

async fn drive(path: &Path, now: u64, cancel: &Cancel, host: &PrivateHost) -> Work {
    let worker = Script {
        seat: Arc::new(FileSeat::open(path.join("state")).unwrap()),
        answer: "unused",
    };
    Driver {
        seat: worker.seat.clone(),
        host: Runner::Private(host),
        owner: &owner(),
        hold_ms: 10,
        max_tries: 2,
    }
    .work(&worker, At(now), cancel)
    .await
}

#[tokio::test(start_paused = true)]
async fn a_routed_kind_uses_only_its_own_connection_and_shares_the_receipts() {
    use psys_outlets::run::CallKind;
    let provider = |replies: Vec<Reply>| {
        Arc::new(Provider {
            script: Arc::new(Mutex::new(replies.into_iter())),
            emit: None,
        })
    };
    let dir = fresh();
    // An unexpected send on the default connection would fail the step.
    let default = provider(vec![Reply::Failed]);
    let routed = provider(vec![Reply::Retry, Reply::Answer]);
    let outlet = Arc::new(FileReceipts::at(dir.path()));
    let host = PrivateHost::recording(default.clone(), 64, outlet)
        .with_route(CallKind::Extract, routed.clone());
    let work = drive(dir.path(), 0, &Cancel::default(), &host).await;
    assert_eq!(work.outcome, written());
    assert_eq!(work.lost_receipts, 0);
    assert_eq!(default.script.lock().unwrap().len(), 1);
    assert_eq!(routed.script.lock().unwrap().len(), 0);
    let rows = FileReceipts::at(dir.path())
        .read(&owner())
        .unwrap()
        .attempts;
    assert_eq!(rows.iter().map(|r| r.attempt).collect::<Vec<_>>(), [1, 2]);
}

struct Full;

#[tokio::test(start_paused = true)]
async fn a_reader_goes_on_after_the_last_line_and_waits_for_a_whole_one() {
    use std::io::Write;
    let dir = fresh();
    let replies = vec![Reply::Retry, Reply::Answer];
    run(dir.path(), 0, replies, &Cancel::default()).await;
    let files = FileReceipts::at(dir.path());
    let rows = files.read(&owner()).unwrap().attempts;
    let numbered = |from| files.after(&owner(), &mut Mark::behind(from), 9).unwrap();
    assert_eq!(numbered(0), [(1, rows[0].clone()), (2, rows[1].clone())]);
    let mut mark = Mark::default();
    let mut next = |limit| files.after(&owner(), &mut mark, limit).unwrap();
    assert_eq!(next(1), numbered(0)[..1]);
    assert_eq!(next(9), numbered(0)[1..]);
    assert!(next(9).is_empty());
    assert_eq!(rows[1].receipt.route.as_deref(), Some("script-route"));
    // A damaged line keeps its number, and half a line has none yet.
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(files.path(&owner()))
        .unwrap();
    let line = serde_json::to_string(&rows[1]).unwrap();
    write!(file, "damaged\n{line}\n{line}").unwrap();
    assert_eq!(numbered(2), [(4, rows[1].clone())]);
    assert_eq!(next(9), numbered(2));
    assert!(numbered(4).is_empty());
    writeln!(file).unwrap();
    assert_eq!(numbered(4), [(5, rows[1].clone())]);
    assert_eq!(next(9), numbered(4));
    let nobody = FileReceipts::at(fresh().path().join("none"));
    assert!(
        nobody
            .after(&owner(), &mut Mark::default(), 9)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test(start_paused = true)]
async fn rejected_counts_survive_shortening_only_in_the_audit_log() {
    let dir = fresh();
    let work = run(
        dir.path(),
        0,
        vec![Reply::CountedRejection, Reply::Answer],
        &Cancel::default(),
    )
    .await;
    assert_eq!(work.outcome, written());
    assert_eq!(work.lost_receipts, 0);
    let files = FileReceipts::at(dir.path());
    let rows = files.read(&owner()).unwrap().attempts;
    assert_eq!(rows.len(), 2);
    assert!(rows[0].receipt.rejected);
    assert_eq!(rows[0].receipt.plain, Some(17));
    assert_eq!(rows[0].receipt.miss_reason, None);
    assert!(!rows[1].receipt.rejected);
    assert_eq!(rows[1].receipt.reset, Some(Reset::Shortened));
    let input: u64 = rows
        .iter()
        .filter_map(|row| psys_outlets::usage::total(&row.receipt))
        .sum();
    assert_eq!(input, 23);
    let mut legacy = serde_json::to_value(&rows[1]).unwrap();
    let fields = legacy["receipt"].as_object_mut().unwrap();
    assert_eq!(fields.remove("rejected"), Some(false.into()));
    fs::write(files.path(&owner()), legacy.to_string()).unwrap();
    assert_eq!(files.read(&owner()).unwrap().attempts, rows[1..]);
    assert_eq!(work.usage, [counts()]);
}

#[tokio::test(start_paused = true)]
async fn rejection_is_excluded_even_without_an_outlet_or_when_writes_fail() {
    let dir = fresh();
    let replies = || vec![Reply::CountedRejection, Reply::Answer];
    let host = PrivateHost::new(
        Arc::new(Provider {
            script: Arc::new(Mutex::new(replies().into_iter())),
            emit: None,
        }),
        64,
    );
    let cancel = Cancel::default();
    let work = drive(dir.path(), 0, &cancel, &host).await;
    assert_eq!(work.outcome, written());
    assert_eq!(work.usage, [counts()]);
    assert_eq!(work.lost_receipts, 0);
    let other = fresh();
    let work = run_with(other.path(), 0, replies(), &cancel, Arc::new(Full)).await;
    assert_eq!(work.outcome, written());
    assert_eq!(work.usage, [counts()]);
    assert_eq!(work.lost_receipts, 2);
}

impl Outlet for Full {
    fn append(&self, _: &Owner, _: &Attempt) -> Result<(), psys_types::Unsure> {
        Err(psys_types::Unsure("disk full".into()))
    }
}

#[tokio::test(start_paused = true)]
async fn lost_receipts_do_not_stop_retries_or_change_the_commit() {
    let dir = fresh();
    let cancel = Cancel::default();
    let failed = run_with(dir.path(), 0, vec![Reply::Failed], &cancel, Arc::new(Full)).await;
    assert_eq!(failed.outcome, Outcome::ModelFailed("offline".into()));
    assert_eq!(failed.lost_receipts, 1);
    let stop = Cancel::default();
    let cancelled = run_with(
        dir.path(),
        0,
        vec![Reply::Cancel(stop.clone())],
        &stop,
        Arc::new(Full),
    )
    .await;
    assert_eq!(cancelled.outcome, Outcome::Cancelled);
    assert_eq!(cancelled.lost_receipts, 1);
    let result = run_with(
        dir.path(),
        0,
        vec![Reply::Retry, Reply::Long, Reply::Answer],
        &cancel,
        Arc::new(Full),
    )
    .await;
    assert_eq!(result.outcome, written());
    assert_eq!(result.usage.len(), 3);
    assert_eq!(result.lost_receipts, 3);
    assert_finished(dir.path(), proposal("answer", Json("75231".into())));
    let next = run_with(dir.path(), 1, vec![], &cancel, Arc::new(Full)).await;
    assert_eq!(next.outcome, Outcome::Quiet);
    assert_eq!(next.lost_receipts, 0);
}

#[tokio::test(start_paused = true)]
async fn missing_or_extra_measurements_leave_the_next_attempt_intact() {
    for (reply, expected) in [(Reply::Missing, 1), (Reply::Duplicate, 2)] {
        let dir = fresh();
        let result = run(
            dir.path(),
            0,
            vec![reply, Reply::Answer],
            &Cancel::default(),
        )
        .await;
        assert_eq!(result.outcome, written());
        assert_eq!(result.usage.len(), 2);
        assert_eq!(result.lost_receipts, 1);
        let rows = FileReceipts::at(dir.path())
            .read(&owner())
            .unwrap()
            .attempts;
        assert_eq!(rows.len(), expected);
        let last = rows.last().unwrap();
        assert_eq!((last.attempt, last.receipt.attempt), (2, 2));
        assert_eq!(last.receipt.output, Some(2));
    }
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn receipt_paths_are_private_on_creation_and_reopen() {
    use std::os::unix::fs::PermissionsExt;
    let dir = fresh();
    let files = FileReceipts::at(dir.path());
    let path = files.path(&owner());
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o750)).unwrap();
    let cancel = Cancel::default();
    let work = run(dir.path(), 0, vec![Reply::Failed], &cancel).await;
    assert_eq!(work.outcome, Outcome::ModelFailed("offline".into()));
    assert_eq!(mode(&path), 0o600);
    for folder in path.ancestors().skip(1).take_while(|p| *p != dir.path()) {
        assert_eq!(mode(folder), 0o700);
        fs::set_permissions(folder, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        run(dir.path(), 1, vec![Reply::Answer], &cancel)
            .await
            .outcome,
        written()
    );
    assert_eq!(mode(&path), 0o600);
    for folder in path.ancestors().skip(1).take_while(|p| *p != dir.path()) {
        assert_eq!(mode(folder), 0o700);
    }
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
    assert_eq!(files.read(&owner()).unwrap().attempts.len(), 2);
    assert_eq!(mode(&path), 0o400);
    assert_eq!(mode(dir.path()), 0o750);
}

#[tokio::test(start_paused = true)]
async fn engine_work_does_not_change_the_session_or_its_request() {
    use psys_permission::{Gate, Rules};
    use psys_runtime::{EventKind, How, Icarus, Parts};
    use psys_session_journal::{Session, Sessions};
    use psys_types::{Call, ChildGrant, Delivery, Opening, RunId, SessionKey};

    struct Deny;
    impl Rules for Deny {
        fn may(&self, _: &SessionKey, _: &Call, _: bool) -> Option<bool> {
            Some(false)
        }
    }

    let dir = fresh();
    let db = Sessions::at(dir.path());
    let key = SessionKey {
        owner: owner(),
        name: "chat".into(),
    };
    let opening = Opening {
        affinity: key.clone(),
        format: Format::Messages,
        model: "chat".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 64,
        lane: Lane("chat".into()),
        fixed: "Stay on topic.".into(),
        tail: String::new(),
        tools: vec![],
        shape: None,
        parent: None,
        grant: ChildGrant {
            tools: vec![],
            folder: "/work".into(),
            limits: Limits {
                turns: 1,
                retries: 1,
                deaths: 1,
                all_deaths: 1,
                ms: 100,
            },
        },
    };
    let root = dir.path().to_owned();
    let model = Arc::new(Provider {
        script: Arc::new(Mutex::new(vec![Reply::Answer].into_iter())),
        emit: None,
    });
    let parts = Parts::new(model, Gate::new(Box::new(Deny)), move |key| {
        Sessions::at(&root)
            .create(key)
            .map_err(|e| psys_outlets::store::StoreError::Unsure(e.to_string()))
    });
    let live = Icarus::new(parts)
        .open(
            key.clone(),
            opening,
            How::Create,
            Some(("When is high tide?".into(), Delivery::Immediate)),
        )
        .await
        .unwrap();
    let mut events = live.events();
    while !matches!(events.recv().await.unwrap().kind, EventKind::Ended { .. }) {}
    live.close().await.unwrap();
    let chat = db.receipts(&key).unwrap();
    assert_eq!(chat.len(), 1);
    assert_eq!((chat[0].plain, chat[0].output), (Some(17), Some(2)));
    let journal = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.is_dir())
        .unwrap();
    let journal = fs::read_dir(journal)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|ext| ext == "jsonl"))
        .unwrap();
    let snapshot = async || {
        let session = Session::open(
            key.clone(),
            RunId(1),
            &Gate::new(Box::new(Deny)),
            db.resume(&key).unwrap(),
        )
        .await
        .unwrap();
        let items = session.items().unwrap();
        let (format, request, _) = psys_outlets::replay::replay(&key, items).unwrap();
        (
            fs::read(&journal).unwrap(),
            wire(&request, format, "test").unwrap().bytes,
        )
    };
    let before = snapshot().await;
    assert_eq!(
        run(
            dir.path(),
            0,
            vec![Reply::Retry, Reply::Answer],
            &Cancel::default()
        )
        .await
        .outcome,
        written()
    );
    let engine = FileReceipts::at(dir.path())
        .read(&key.owner)
        .unwrap()
        .attempts;
    assert_eq!(engine.len(), 2);
    assert_eq!(engine[1].engine, ENGINE);
    assert_eq!(
        (engine[1].receipt.plain, engine[1].receipt.output),
        (Some(17), Some(2))
    );
    assert_eq!(db.receipts(&key).unwrap(), chat);
    assert_eq!(db.list(&key.owner).unwrap().len(), 1);
    assert_eq!(snapshot().await, before);
}

pub(super) async fn child(path: &Path) {
    run(path, 0, vec![Reply::Long], &Cancel::default()).await;
}

#[tokio::test(start_paused = true)]
async fn kill_between_attempts_then_reclaim_in_another_process() {
    let dir = fresh();
    let files = FileReceipts::at(dir.path());
    let mut process = paused(dir.path(), "receipt");
    process.kill().unwrap();
    assert!(!process.wait().unwrap().success());
    let first = files.read(&owner()).unwrap().attempts;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].receipt.plain, None);
    assert_eq!(
        run(dir.path(), EXPIRES, vec![Reply::Answer], &Cancel::default())
            .await
            .outcome,
        written()
    );
    let rows = files.read(&owner()).unwrap().attempts;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], first[0]);
    assert_ne!(rows[0].fence, rows[1].fence);
    assert_eq!(rows[1].attempt, 1);
    assert_finished(dir.path(), proposal("answer", Json("75231".into())));
}

#[tokio::test(start_paused = true)]
async fn missing_counts_and_each_shortening_keep_the_transport_measurement() {
    let dir = fresh();
    let path = dir.path();
    let result = run(
        path,
        0,
        vec![Reply::Retry, Reply::Long, Reply::Long, Reply::Answer],
        &Cancel::default(),
    )
    .await;
    assert_eq!(result.outcome, written());
    let files = FileReceipts::at(path);
    let report = files.read(&owner()).unwrap();
    assert_eq!(result.lost_receipts, 0);
    assert_eq!(report.damaged, 0);
    let rows = report.attempts;
    assert_eq!(rows.len(), 4);
    let worker = Script {
        seat: Arc::new(FileSeat::open(path.join("other")).unwrap()),
        answer: "unused",
    };
    let Some(Todo::Ask(_, runs)) = worker.next(&owner(), At(0)).await.unwrap() else {
        panic!()
    };
    let mut run = *runs.first;
    let mut prior = None;
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row.attempt, i as u64 + 1);
        assert_eq!(row.engine, ENGINE);
        assert_eq!(row.step, "one");
        if i >= 2 {
            run.input.pop();
        }
        let wire = wire(
            &psys_outlets::replay::private_request(&run, 64),
            Format::Messages,
            "test",
        )
        .unwrap();
        let numbers = [(1, 1), (1, 2), (2, 1), (3, 1)][i];
        let usage = if i == 3 { counts() } else { Usage::default() };
        let expected = measurement(usage).receipt(
            numbers,
            &wire,
            (i >= 2).then_some(Reset::Shortened),
            prior.as_ref().map(|(wire, receipt)| (wire, receipt)),
        );
        assert_eq!(row.receipt, expected);
        assert_eq!(row.receipt.front, front(&wire).1);
        prior = Some((wire, expected));
    }
    let raw = fs::read_to_string(files.path(&owner())).unwrap();
    assert_eq!(raw.lines().count(), 4);
    assert!(!raw.contains("75231") && !raw.contains("\"messages\""));
    assert!(raw.contains("\"plain\":null"));
    assert!(
        files
            .read(&Owner::new("app", "other", "agent").unwrap())
            .unwrap()
            .attempts
            .is_empty()
    );
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(files.path(&owner()))
        .unwrap();
    file.write_all(b"\xff\n{\"torn\"").unwrap();
    files.append(&owner(), &rows[0]).unwrap();
    let recovered = files.read(&owner()).unwrap();
    assert_eq!(recovered.damaged, 2);
    assert_eq!(recovered.attempts.len(), 5);
    assert_eq!(recovered.attempts.last(), Some(&rows[0]));
}

#[tokio::test(start_paused = true)]
async fn failed_cancelled_written_and_quiet_are_distinct() {
    let dir = fresh();
    let path = dir.path();
    let cancel = Cancel::default();
    assert_eq!(
        run(path, 0, vec![Reply::Failed], &cancel).await.outcome,
        Outcome::ModelFailed("offline".into())
    );
    assert_eq!(
        run(path, 0, vec![Reply::Cancel(cancel.clone())], &cancel)
            .await
            .outcome,
        Outcome::Cancelled
    );
    let fresh = Cancel::default();
    assert_eq!(
        run(path, 0, vec![Reply::Answer], &fresh).await.outcome,
        written()
    );
    assert_eq!(run(path, 0, vec![], &fresh).await.outcome, Outcome::Quiet);
    let rows = FileReceipts::at(path).read(&owner()).unwrap().attempts;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].receipt.plain, None);
    assert_eq!(rows[1].receipt.output, Some(2));
    assert_eq!(rows[2].receipt.account.as_deref(), Some("pool"));
}

/// A question without a claim records each send, and tells a retry of the same
/// bytes from a new request. A closed budget made no send.
#[tokio::test]
async fn a_question_without_a_driver_records_its_own_sends() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let ask = |outlet: Arc<dyn Outlet>, replies: Vec<Reply>, missing: Arc<AtomicUsize>| {
        let provider = Provider {
            script: Arc::new(Mutex::new(replies.into_iter())),
            emit: None,
        };
        let source = Source {
            owner: owner(),
            engine: "advice".into(),
            step: "question/1".into(),
        };
        let missing = move |lost| missing.store(lost, Ordering::Relaxed);
        Recorded::new(&provider, source, outlet, Arc::new(missing))
    };
    let wire = |byte| Wire {
        bytes: vec![byte],
        plain: vec![byte],
        ends: vec![1],
        marks: vec![],
        once: false,
    };
    let dir = fresh();
    let files = || Arc::new(FileReceipts::at(dir.path()));
    let missing = Arc::new(AtomicUsize::new(0));
    let model = ask(
        files(),
        vec![Reply::Deferred, Reply::Retry, Reply::Answer, Reply::Answer],
        missing.clone(),
    );
    let (first, second, cancel) = (wire(1), wire(2), Cancel::default());
    for (wire, answers) in [
        (&first, false),
        (&first, false),
        (&first, true),
        (&second, true),
    ] {
        assert_eq!(model.send(wire, &cancel).await.is_ok(), answers);
    }
    drop(model);
    assert_eq!(missing.load(Ordering::Relaxed), 0);
    let rows = files().read(&owner()).unwrap().attempts;
    let numbers: Vec<_> = rows
        .iter()
        .map(|row| (row.receipt.request, row.receipt.attempt))
        .collect();
    assert_eq!(numbers, [(1, 2), (1, 3), (2, 1)]);
    for row in &rows {
        assert_eq!(
            (row.engine.as_str(), row.step.as_str(), row.fence),
            ("advice", "question/1", 0)
        );
    }

    // A receipt that cannot be written is reported, and the answer still comes.
    let model = ask(Arc::new(Full), vec![Reply::Answer], missing.clone());
    assert!(model.send(&first, &cancel).await.is_ok());
    drop(model);
    assert_eq!(missing.load(Ordering::Relaxed), 1);
}
