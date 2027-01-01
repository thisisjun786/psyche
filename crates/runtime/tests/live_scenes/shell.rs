// SPDX-License-Identifier: AGPL-3.0-only
use psys_outlets::BoxFuture;
use psys_session_journal::{
    Begun,
    tools::{Effect, Gone, Identity, Pending, Release, Reopened, Running, Stopped, Tools},
};
use psys_types::{ActResult, Kind};
use std::{
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
};
use tokio::sync::Notify;

const LAUNCH: [u8; 16] = [7; 16];

pub(super) struct Shell {
    dir: PathBuf,
    started: Arc<Notify>,
}

impl Shell {
    pub(super) fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_owned(),
            started: Arc::new(Notify::new()),
        }
    }

    pub(super) async fn started(&self) {
        self.started.notified().await;
    }
}

impl Tools for Shell {
    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        Box::pin(async move {
            assert_eq!(begun.call().tool, "shell");
            assert_eq!(begun.call().act.kind, Kind::Outward);
            File::create_new(self.dir.join("shell-started")).expect("shell must launch only once");
            // Two pipe gates. The first keeps the shell from doing work
            // until the journal authorizes release. The second waits for
            // interruption. A host exit closes stdin at either gate.
            let child = Command::new("sh")
                .args(["-c", "read permit || exit 1; printf R; read line"])
                .current_dir(&self.dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            Ok(Box::new(Waiting {
                process: Process(child, self.dir.join("shell-stopped")),
                begun,
                started: self.started.clone(),
            }) as Box<dyn Pending>)
        })
    }

    fn reopen<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Reopened> {
        assert_eq!(identity.launch_id, LAUNCH);
        // The crash harness drains the host's inherited stderr pipe to
        // EOF before reopening. The shell has then exited too.
        Box::pin(async { Reopened::Gone })
    }

    fn check<'a>(&'a self, gone: Gone<'a>) -> BoxFuture<'a, Effect> {
        assert_eq!(gone.receipt().identity.launch_id, LAUNCH);
        // A launch marker cannot tell us whether an outward effect already occurred.
        Box::pin(async { Effect::Unknown })
    }
}

struct Waiting {
    begun: Begun,
    started: Arc<Notify>,
    process: Process,
}

impl Pending for Waiting {
    fn identity(&self) -> Identity {
        Identity {
            pid: self.process.0.id(),
            start_time: 42,
            launch_id: LAUNCH,
        }
    }

    fn release(mut self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
        let receipt = permit.receipt();
        assert_eq!(receipt.identity, self.identity());
        assert_eq!(receipt.run, self.begun.run());
        assert_eq!(receipt.act, self.begun.call().act.id);
        assert_eq!(receipt.revision, self.begun.call().act.rev);
        let child = &mut self.process.0;
        child.stdin.as_mut().unwrap().write_all(b"go\n").unwrap();
        let mut ready = [0];
        child
            .stdout
            .as_mut()
            .unwrap()
            .read_exact(&mut ready)
            .unwrap();
        assert_eq!(ready, *b"R");
        assert_eq!(child.try_wait().unwrap(), None);
        self.started.notify_one();
        Some(Box::new(self.process))
    }
}

struct Process(Child, PathBuf);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.wait();
    }
}

impl Running for Process {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        Box::pin(std::future::pending())
    }

    fn stop(mut self: Box<Self>) -> BoxFuture<'static, Stopped> {
        Box::pin(async move {
            assert_eq!(self.0.try_wait().unwrap(), None);
            self.0.kill().unwrap();
            assert!(!self.0.wait().unwrap().success());
            File::create_new(&self.1).expect("shell must stop only once");
            Stopped {
                gone: true,
                text: String::new(),
            }
        })
    }
}
