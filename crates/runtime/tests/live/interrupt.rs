// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::{sync::mpsc, time::Instant};

pub(super) type DropTime = mpsc::Sender<(Instant, tokio::time::Instant)>;

impl Drop for Pieces {
    fn drop(&mut self) {
        if let Some(tx) = &self.dropped {
            let _ = tx.send((Instant::now(), tokio::time::Instant::now()));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn pending_model_stop_to_drop() {
    let mut samples = [Duration::ZERO; 9];
    for sample in &mut samples {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        let model = Arc::new(Script {
            dropped: Some(tx),
            ..Script::default()
        });
        let app = paused_runtime(&dir, model.clone());
        let (live, mut events, first) = pending_stream(&app, &model).await;
        let clock = tokio::time::Instant::now();
        let start = Instant::now();
        let stopped = timeout(Duration::from_secs(2), live.stop()).await.unwrap();
        // Measure reaction separately from persisting the outcome and cleanup.
        let (end, at) = rx.try_recv().expect("stop left the model stream alive");
        *sample = end.checked_duration_since(start).expect("premature drop");
        assert_eq!(at - clock, Duration::ZERO, "stop waited for a timer");
        assert_eq!(stopped, Ok(Stopped::Stopped));
        let last = through_end(&mut events).await.pop().unwrap();
        assert_eq!(last.run, first.run);
        assert!(matches!(
            last.kind, EventKind::Ended { why, answer: None } if why == "Stopped"
        ));
        live.close().await.unwrap();
    }
    // An OS preemption can delay any one observation on a shared CI host.
    samples.sort_unstable();
    let median = samples[samples.len() / 2];
    eprintln!("stop to stream drop: median {median:?}, samples {samples:?}");
    let limit = Duration::from_millis(1);
    assert!(median <= limit, "{samples:?}");
    // The dedicated benchmark runs serially, outside the parallel CI suite.
    if std::env::var_os("ICARUS_STRICT_LATENCY").is_some() {
        assert!(samples.iter().all(|sample| *sample <= limit), "{samples:?}");
    }
}
