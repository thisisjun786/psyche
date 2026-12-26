// SPDX-License-Identifier: MIT
use super::*;
use std::io::Read;
use std::process::{Command, Stdio};

#[test]
fn independent_marker_holder_survives_cleanup() {
    let f = Fixture::new();
    let hands = f.hands(env!("CARGO_BIN_EXE_replay-worker"));
    let (id, mut worker) = f.start(
        &mut f.open(),
        &hands,
        r#"{"command":"while [ ! -f ready ]; do sleep 0.01; done","timeout":5}"#,
    );
    let mut outsider = Command::new("python3")
        .args([
            "-c",
            "import os; os.setsid(); os.write(1,b'x'); os.read(0,1)",
        ])
        .env(
            "PSYCHE_LAUNCH",
            format!("{:032x}", u128::from_be_bytes(id.launch_id)),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    outsider
        .stdout
        .take()
        .unwrap()
        .read_exact(&mut [0])
        .unwrap();
    fs::write(f.dir.join("work/ready"), "").unwrap();
    let start = Instant::now();
    let result = block(worker.finish());
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(
        result,
        ActResult::Stopped {
            gone: false,
            text: "[stopped: cleanup unconfirmed; effects may be partial]\n".into()
        }
    );
    assert!(matches!(block(hands.reopen(&id)), Reopened::Alive(_)));
    let folder = fs::File::open(f.dir.join("work")).unwrap();
    assert!(matches!(
        folder.try_lock(),
        Err(fs::TryLockError::WouldBlock)
    ));
    assert!(outsider.wait().unwrap().success());
    let until = Instant::now() + Duration::from_secs(3);
    while !matches!(block(hands.reopen(&id)), Reopened::Gone) {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(10));
    }
    folder.try_lock().unwrap();
}

fn signal_worker(id: &Identity, signal: i32) {
    // SAFETY: the kernel writes an integer-only record of exactly this size.
    let mut row: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = size_of_val(&row) as i32;
    // SAFETY: row is writable for size bytes and PID comes from our receipt.
    let n = unsafe {
        libc::proc_pidinfo(
            id.pid as i32,
            libc::PROC_PIDTBSDINFO,
            0,
            (&raw mut row).cast(),
            size,
        )
    };
    assert_eq!(n, size);
    assert!(id.pid > 1 && row.pbi_pid == id.pid);
    assert_eq!(
        row.pbi_start_tvsec * 1_000_000 + row.pbi_start_tvusec,
        id.start_time
    );
    // SAFETY: this single test worker's PID and start time were just checked.
    assert_eq!(unsafe { libc::kill(id.pid as i32, signal) }, 0);
}

#[test]
fn suspended_worker_cannot_confirm_exit_with_a_detached_writer() {
    let f = Fixture::new();
    let hands = f.hands(env!("CARGO_BIN_EXE_replay-worker"));
    let (id, worker) = f.start(
        &mut f.open(), &hands,
        r#"{"command":"python3 -c 'import subprocess as s; p=s.Popen([\"/bin/sleep\",\"6\"], env={}, start_new_session=True, close_fds=False, stdin=s.DEVNULL, stdout=s.DEVNULL, stderr=s.DEVNULL); print(p.pid)' > pid; : > ready; exec sleep 10"}"#,
    );
    let until = Instant::now() + Duration::from_secs(3);
    while !f.dir.join("work/ready").exists() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }
    let pid = fs::read_to_string(f.dir.join("work/pid"))
        .unwrap()
        .trim()
        .parse::<i32>()
        .unwrap();
    signal_worker(&id, libc::SIGSTOP);
    let stopped = block(worker.stop());
    // SAFETY: getsid only queries our helper's reported PID.
    let alive = unsafe { libc::getsid(pid) } >= 0;
    if !stopped.gone {
        signal_worker(&id, libc::SIGCONT);
    }
    assert!(!stopped.gone || !alive);
    let until = Instant::now() + Duration::from_secs(3);
    while !matches!(block(hands.reopen(&id)), Reopened::Gone) {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(10));
    }
    // SAFETY: same query, now after supervisor cleanup.
    assert_eq!(unsafe { libc::getsid(pid) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
}
