// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::process::Command;

const EXIT_AFTER: &str = "ICARUS_SCENE_WRITE";

// Each launch uses a fresh directory and one current-thread runtime. The
// counter advances only after FileStore confirms an entire physical batch.
// A complete control run supplies every durable boundary to replay.
async fn sweep(scene: Scene, format: Format, name: &str) {
    if let Ok(point) = std::env::var(EXIT_AFTER) {
        let dir = std::env::current_dir().unwrap();
        timeout(
            Duration::from_secs(8),
            run(&dir, scene, format, Some(point.parse().unwrap())),
        )
        .await
        .expect("original run stalled");
        return;
    }
    let mut failures = vec![];
    let control = tempfile::tempdir().unwrap();
    timeout(
        Duration::from_secs(8),
        run(control.path(), scene, format, None),
    )
    .await
    .expect("control run stalled");
    let trace = fs::read_to_string(control.path().join("trace")).unwrap();
    let path: Vec<_> = trace.lines().collect();
    assert!(!path.is_empty());
    if scene == Scene::Overflow {
        assert_eq!(path.len(), 14, "overflow durability boundaries changed");
    }
    for (index, label) in path.iter().enumerate() {
        let point = index + 1;
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("order"), &trace).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .current_dir(dir.path())
            .env(EXIT_AFTER, point.to_string())
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(disk::AFTER_APPEND),
            "{name} at batch {point}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let actual = fs::read_to_string(dir.path().join("trace")).unwrap();
        assert_eq!(actual.lines().collect::<Vec<_>>(), path[..point]);
        let folder = dir.path().to_owned();
        let reopened = tokio::spawn(async move {
            timeout(Duration::from_secs(5), run(&folder, scene, format, None))
                .await
                .expect("reopened run stalled");
        })
        .await;
        match reopened {
            Ok(()) => eprintln!("{name} {point} {label} ok"),
            Err(e) => {
                let log = fs::read_to_string(dir.path().join("trace")).unwrap();
                let tail = log.lines().skip(point).collect::<Vec<_>>().join(" ");
                let failure = format!("{name} {point} {label}: {e}; reopen: {tail}");
                eprintln!("{failure}");
                failures.push(failure);
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

macro_rules! crash {
    ($scene:ident,$format:ident,$name:ident) => {
        #[tokio::test]
        async fn $name() {
            sweep(
                Scene::$scene,
                Format::$format,
                concat!("crashes::", stringify!($name)),
            )
            .await
        }
    };
}
crash!(Automatic, Messages, automatic_messages);
crash!(Automatic, Responses, automatic_responses);
crash!(Stop, Messages, stop_messages);
crash!(Stop, Responses, stop_responses);
crash!(Overflow, Messages, overflow_messages);
crash!(Overflow, Responses, overflow_responses);
crash!(StopOverflow, Messages, stop_overflow_messages);
crash!(StopOverflow, Responses, stop_overflow_responses);
crash!(Child, Messages, child_messages);
crash!(Child, Responses, child_responses);
crash!(Shell, Messages, shell_messages);
crash!(Shell, Responses, shell_responses);
