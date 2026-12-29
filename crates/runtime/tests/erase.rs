// SPDX-License-Identifier: AGPL-3.0-only
use psyche_outlets::commit::{Claimed, Commit};
use psyche_runtime::drive::seat::FileSeat;
use psyche_types::{At, Committed, Json, Owner, Proposal, SourceRef, Step, StepKey};
use serde_json::{Value, json};
use std::{fs, path::Path};

const PRIVATE: &str = "purple-orchid-814";
const COPY: &str = "violet-summary-635";

fn source(id: &str) -> SourceRef {
    SourceRef {
        id: id.into(),
        revision: 1,
    }
}

async fn append(seat: &FileSeat, key: &str, basis: &[&str], from: &[&str], body: &str, seq: u64) {
    let step = Step {
        engine: "proof".into(),
        owner: Owner::new("product", "person", "agent").unwrap(),
        key: StepKey(key.into()),
        basis: basis.iter().map(|id| source(id)).collect(),
        seen: None,
    };
    let Claimed::Yours(claim) = seat.claim(step, At(0), 10, 1).await.unwrap() else {
        panic!("expected a fresh claim for {key}");
    };
    let proposal = Proposal {
        kind: "note".into(),
        at: At(7),
        body: Json(json!(body).to_string()),
        made_from: from.iter().map(|id| source(id)).collect(),
    };
    assert_eq!(
        seat.commit(claim, vec![proposal]).await.unwrap(),
        Committed::Written(vec![seq])
    );
}

async fn seed(path: &Path, kept: &str) -> Value {
    let seat = FileSeat::open(path).unwrap();
    seat.start("proof").await.unwrap();
    append(&seat, "parent", &[], &[], "parent text", 1).await;
    let parents = ["record:1", "outside"];
    append(&seat, "child", &parents, &parents, PRIVATE, 2).await;
    let basis = ["record:2"];
    append(&seat, "derived", &basis, &basis, COPY, 3).await;
    append(&seat, "independent", &basis, &["record:1"], kept, 4).await;
    let raw = fs::read_to_string(path).unwrap();
    assert!(raw.contains(PRIVATE) && raw.contains(COPY));
    serde_json::from_str(&raw).unwrap()
}

fn erased(mut original: Value, outside: bool) -> Value {
    if outside {
        original["sources"]["outside"] = Value::Null;
        original["withdrawals"] = json!([["outside", 1]]);
    }
    for (index, id) in [(1, "record:2"), (2, "record:3")] {
        original["sources"][id] = Value::Null;
        original["records"][index]["body"] = json!("");
        original["withdrawals"]
            .as_array_mut()
            .unwrap()
            .push(json!([id, 1]));
    }
    original
}

fn check_raw(path: &Path, expected: &Value) {
    let raw = fs::read_to_string(path).unwrap();
    assert!(!raw.contains(PRIVATE) && !raw.contains(COPY));
    assert_eq!(&serde_json::from_str::<Value>(&raw).unwrap(), expected);
}

#[tokio::test]
async fn erases_only_fallen_bodies_and_preserves_history() {
    for id in ["outside", "record:2"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("seat");
        let expected = erased(seed(&path, "standing text").await, id == "outside");
        FileSeat::open(&path).unwrap().withdraw(id).unwrap();
        check_raw(&path, &expected);
        let seat = FileSeat::open(&path).unwrap();
        seat.withdraw(id).unwrap();
        seat.withdraw("record:3").unwrap();
        check_raw(&path, &expected);
    }
}

#[test]
fn opening_legacy_tombstones_scrubs_before_any_update() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("seat");
    let mut legacy: Value = serde_json::from_str(include_str!("legacy-seat.json")).unwrap();
    legacy["records"][1]["body"] = json!(PRIVATE);
    fs::write(&path, legacy.to_string()).unwrap();
    FileSeat::open(&path).unwrap();
    let raw = fs::read_to_string(&path).unwrap();
    assert!(!raw.contains(PRIVATE));
    let saved: Value = serde_json::from_str(&raw).unwrap();
    legacy["records"][1]["body"] = json!("");
    assert_eq!(saved["records"], legacy["records"]);
    assert_eq!(saved["sources"], legacy["sources"]);
    assert_eq!(saved["pending"], legacy["pending"]);
}

#[tokio::test]
async fn open_discards_abandoned_stage_even_when_snapshot_is_clean() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("seat");
    let pending = path.with_added_extension("pending");
    let original = seed(&path, "standing text").await;
    let expected = erased(original.clone(), true);
    fs::write(&path, expected.to_string()).unwrap();
    for stage in [original.to_string(), format!("{{\"partial\":\"{PRIVATE}")] {
        fs::write(&pending, stage).unwrap();
        FileSeat::open(&path).unwrap();
        assert!(!pending.try_exists().unwrap());
        check_raw(&path, &expected);
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn killed_withdrawal_publishes_tombstones_and_erasure_together() {
    use std::{
        env,
        io::Read,
        os::unix::process::ExitStatusExt,
        path::PathBuf,
        process::Command,
        thread,
        time::{Duration, Instant},
    };

    const CHILD: &str = "PSYCHE_ERASE_SEAT";
    const LIMIT: Duration = Duration::from_secs(15);
    if let Some(path) = env::var_os(CHILD).map(PathBuf::from) {
        let seat = FileSeat::open(&path).unwrap();
        let ready = path.with_added_extension("ready");
        if env::var_os("PSYCHE_ERASE_DURING").is_some() {
            // A FIFO holds the writer inside write_all. The surviving body is
            // larger than the pipe, and the reader consumes only the prefix.
            let stage = path.with_added_extension("pending");
            assert!(
                Command::new("mkfifo")
                    .arg(&stage)
                    .status()
                    .unwrap()
                    .success()
            );
            thread::spawn(move || {
                let mut pipe = fs::File::open(stage).unwrap();
                let mut prefix = [0; 4096];
                pipe.read_exact(&mut prefix).unwrap();
                let capture = ready.with_added_extension("prefix");
                fs::write(&capture, prefix).unwrap();
                fs::rename(capture, ready).unwrap();
                thread::sleep(LIMIT * 2);
            });
            seat.withdraw("outside").unwrap();
            panic!("withdrawal passed a blocked stage");
        }
        seat.withdraw("outside").unwrap();
        fs::write(ready, []).unwrap();
        thread::sleep(LIMIT * 2);
        panic!("parent missed the withdrawal receipt");
    }

    for during in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("seat");
        let original = seed(&path, &"x".repeat(2 * 1024 * 1024)).await;
        let ready = path.with_added_extension("ready");
        let mut command = Command::new(env::current_exe().unwrap());
        command
            .args(["--exact", thread::current().name().unwrap()])
            .env(CHILD, &path);
        if during {
            command.env("PSYCHE_ERASE_DURING", "1");
        }
        let mut child = command.spawn().unwrap();
        let start = Instant::now();
        while !ready.exists() && start.elapsed() < LIMIT {
            assert!(child.try_wait().unwrap().is_none(), "early client exit");
            thread::sleep(Duration::from_millis(1));
        }
        child.kill().unwrap();
        assert_eq!(child.wait().unwrap().signal(), Some(9));
        assert!(ready.exists(), "client missed the requested cut");
        if during {
            let raw = fs::read(&path).unwrap();
            assert!(serde_json::from_slice::<Value>(&raw).unwrap() == original);
            fs::remove_file(path.with_added_extension("pending")).unwrap();
            let prefix = fs::read_to_string(ready).unwrap();
            assert!(prefix.contains("independent"));
            assert!(!prefix.contains(PRIVATE) && !prefix.contains(COPY));
        }
        let expected = erased(original, true);
        if !during {
            check_raw(&path, &expected);
        }
        FileSeat::open(&path).unwrap().withdraw("outside").unwrap();
        check_raw(&path, &expected);
    }
}
