use super::*;
use std::io::Read;
use std::process::{Command, Stdio};

#[test]
fn program_name_cannot_inject_worker_notes() {
    let bytes = "app\r\n\t\u{1b}\u{85}\u{2028}\u{2029}name\0ignored"
        .bytes()
        .map(|b| b as libc::c_char)
        .collect::<Vec<_>>();
    assert_eq!(program_name(&bytes), "app???????name");
}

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
    let ambiguous = launch.collect(&HashMap::new(), std::iter::once((pid, info(pid))), |_| {
        Err(io::Error::other(AmbiguousMarker))
    });
    let remembered = launch.collect(
        &HashMap::from([(pid, started(pid).unwrap())]),
        std::iter::once((pid, info(pid))),
        |_| panic!("known identities do not depend on the environment"),
    );
    assert!(child.wait().unwrap().success());
    assert!(ambiguous.is_err());
    let known = remembered.unwrap();
    assert_eq!(known.members.len(), 1);
    assert!(known.programs.is_empty());
    let snapshot = result.unwrap();
    assert!(snapshot.members.is_empty());
    assert_eq!(snapshot.programs.len(), 1);
    assert_eq!(snapshot.programs[0].pid, pid);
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
