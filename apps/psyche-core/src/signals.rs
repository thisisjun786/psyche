// SPDX-License-Identifier: AGPL-3.0-only
//! Keep the signal reader independent of the runtime's worker shutdown.
use crate::{cli::Exit, session::Input};
use psys_runtime::{Error, Stopped};
use psys_types::Cancel;
use std::io::{self, Write};
use std::sync::mpsc::SyncSender;
use std::time::Duration;
use tokio::{
    runtime::Runtime,
    signal::unix::{Signal, SignalKind, signal},
};

/// Hear about a closed terminal, unless the person chose `nohup`.
pub(crate) fn hangup() -> io::Result<Option<Signal>> {
    (!psys_tools::ignores_hangup())
        .then(|| signal(SignalKind::hangup()))
        .transpose()
}

/// Wait forever if hangups are ignored.
pub(crate) async fn heard(hangup: &mut Option<Signal>) -> Option<()> {
    match hangup {
        Some(hangup) => hangup.recv().await,
        None => std::future::pending().await,
    }
}

/// The ways to ask a program without a conversation to end.
pub(crate) struct Stops([Signal; 2], Option<Signal>);

impl Stops {
    pub fn new() -> io::Result<Self> {
        let stops = [
            signal(SignalKind::interrupt())?,
            signal(SignalKind::terminate())?,
        ];
        Ok(Self(stops, hangup()?))
    }

    pub async fn next(&mut self) -> Exit {
        let Self([interrupt, terminate], hangup) = self;
        tokio::select! {
            _ = interrupt.recv() => Exit::Stopped,
            _ = terminate.recv() => Exit::Terminated,
            Some(()) = heard(hangup) => Exit::Terminated,
        }
    }

    /// Asked once more. One closed terminal can be reported twice and does not count.
    pub async fn again(&mut self) {
        let Self([interrupt, terminate], _) = self;
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
    }
}

fn warn() {
    let _ = writeln!(io::stderr(), "psyche: a tool may still be running");
}

pub(crate) fn listen(rt: &Runtime, events: SyncSender<Input>) -> io::Result<Cancel> {
    let _entered = rt.enter();
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut hangup = hangup()?;
    let stop = Cancel::default();
    let pending = stop.clone();
    rt.spawn(async move {
        loop {
            let exit = tokio::select! {
                Some(()) = interrupt.recv() => Exit::Stopped,
                Some(()) = terminate.recv() => Exit::Terminated,
                // The system and the shell can both report one closed terminal,
                // so a repeat must not cut the stop short.
                Some(()) = heard(&mut hangup) => {
                    if pending.is_cancelled() {
                        continue;
                    }
                    Exit::Terminated
                }
                else => return,
            };
            if pending.is_cancelled() {
                warn();
                std::process::exit(1);
            }
            pending.cancel();
            // A full synchronous queue must not prevent a second signal.
            let tx = events.clone();
            tokio::task::spawn_blocking(move || tx.send(Input::Signal(exit)));
        }
    });
    Ok(stop)
}

pub(crate) async fn confirm<F: Future<Output = Result<Stopped, Error>>>(
    mut stop: impl FnMut() -> F,
) -> io::Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    for attempt in 1..=4 {
        match tokio::time::timeout_at(deadline, stop()).await {
            Ok(Ok(Stopped::Stopped)) => return Ok(()),
            Ok(Ok(Stopped::StillRunning(_))) if attempt < 4 => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            _ => break,
        }
    }
    warn();
    Err(io::Error::other("worker shutdown unconfirmed"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_signal_does_not_wait_for_a_pending_stop() {
        use std::process::Command;
        const CHILD: &str = "PSYCHE_SIGNAL_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let runtime = Runtime::new().unwrap();
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let _flag = listen(&runtime, tx).unwrap();
            let send = |name: &str| {
                assert!(
                    Command::new("kill")
                        .arg(name)
                        .arg(std::process::id().to_string())
                        .status()
                        .unwrap()
                        .success()
                );
            };
            send("-INT");
            assert!(matches!(
                rx.recv_timeout(Duration::from_secs(3)),
                Ok(Input::Signal(Exit::Stopped))
            ));
            runtime
                .block_on(confirm(|| {
                    send("-TERM");
                    std::future::pending()
                }))
                .expect("second signal must exit before timeout");
            panic!("unexpected confirmation");
        }
        let result = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "signals::tests::second_signal_does_not_wait_for_a_pending_stop",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&result.stderr).contains("a tool may still be running"));
    }

    #[tokio::test]
    async fn only_a_confirmed_stop_succeeds() {
        let mut n = 0;
        confirm(|| {
            n += 1;
            std::future::ready(Ok(if n == 2 {
                Stopped::Stopped
            } else {
                Stopped::StillRunning(vec![])
            }))
        })
        .await
        .unwrap();
        assert_eq!(n, 2);
        let mut attempts = 0;
        assert!(
            confirm(|| {
                attempts += 1;
                std::future::ready(Ok(Stopped::StillRunning(vec![])))
            })
            .await
            .is_err()
        );
        assert_eq!(attempts, 4);
        assert!(
            confirm(|| std::future::ready(Err(Error::Closed)))
                .await
                .is_err()
        );
    }
}
