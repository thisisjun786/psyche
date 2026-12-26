use super::*;
use std::io::Read;
use std::process::{Command, Stdio};

#[test]
fn empty_argv_zero_does_not_hide_the_first_environment_entry() {
    // The last NUL before the assignment could also be alignment padding.
    let bytes = [
        1i32.to_ne_bytes().as_slice(),
        b"bin\0\0\0\0\0PSYCHE_LAUNCH=x\0PATH=bin\0",
    ]
    .concat();
    assert!(parse_marker(&bytes, b"PSYCHE_LAUNCH=x").is_err());
}

#[test]
fn assignment_argument_is_never_proof_of_ownership() {
    let bytes = [
        2i32.to_ne_bytes().as_slice(),
        b"bin\0bin\0PSYCHE_LAUNCH=x\0PATH=bin\0",
    ]
    .concat();
    assert!(!parse_marker(&bytes, b"PSYCHE_LAUNCH=x").unwrap());
}

#[test]
fn marker_alone_does_not_authorize_a_detached_process() {
    let launch = Launch {
        pid: i32::MAX as u32,
        start: 1,
        marker: "PSYCHE_LAUNCH=x".into(),
        deadline: Instant::now() + Duration::from_secs(1),
        writer: None,
        stop: true,
    };
    let mut child = Command::new("/bin/cat")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    let result = launch.collect(&HashMap::new(), std::iter::once((pid, info(pid))), |_| {
        Ok(true)
    });
    assert!(child.wait().unwrap().success());
    assert!(
        result.is_err(),
        "a matching marker alone must leave ownership unresolved"
    );
}

#[test]
fn stop_does_not_remove_a_supervisor_with_an_open_pipe() {
    let mut child = Command::new("python3")
        .args([
            "-c",
            "import os; os.setsid(); r,w=os.pipe(); os.write(1,b'x'); os.read(0,1)",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdout.take().unwrap().read_exact(&mut [0]).unwrap();
    let task = Task::live(&info(child.id()).unwrap()).unwrap();
    let launch = Launch {
        pid: child.id(),
        start: task.start,
        marker: "PSYCHE_LAUNCH=test".into(),
        deadline: Instant::now() + Duration::from_secs(1),
        writer: None,
        stop: true,
    };
    let mut ended = false;
    launch.stop(&[task], &mut ended).unwrap();
    assert!(child.wait().unwrap().success());
    assert!(!ended);
}
