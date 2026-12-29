// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use tokio::time::Instant;

#[path = "../common/paused.rs"]
mod paused;

const WINDOWS: [Option<u64>; 2] = [WINDOW, None];

async fn start_paused(
    path: &Path,
    format: Format,
    window: Option<u64>,
    steps: Vec<Step>,
) -> (Live, Arc<Scenario>, Arc<Counts>) {
    start_with_store(path, format, window, steps, paused::PausedStore).await
}

fn script(window: Option<u64>, replies: impl IntoIterator<Item = Step>) -> Vec<Step> {
    let mut steps = vec![Batch("one")];
    if window.is_none() {
        steps.push(Long);
    }
    steps.extend(replies);
    steps
}

async fn retry(live: &Live, delay: u64) {
    let mut events = live.events();
    loop {
        match events.recv().await.expect("closed before retry").kind {
            EventKind::Retrying { after_ms, .. } => {
                assert_eq!(after_ms, delay);
                return;
            }
            EventKind::Ended { why, .. } => panic!("ended instead of waiting: {why}"),
            _ => {}
        }
    }
}

#[tokio::test(start_paused = true)]
async fn provider_delay_and_default_wait_preserve_the_summary_and_retry_front() {
    for format in FORMATS {
        for window in WINDOWS {
            let dir = tempfile::tempdir().unwrap();
            let (live, _, _) = start_paused(
                &dir.path().join("clean"),
                format,
                window,
                script(window, [Text("handoff"), Text("finished")]),
            )
            .await;
            let clean = finish(live, 1).await;
            for (hint, delay) in [(Some(711), 711), (None, 2000)] {
                let (live, model, counts) = start_paused(
                    &dir.path().join(format!("retry-{delay}")),
                    format,
                    window,
                    script(window, [Later(hint), Text("handoff"), Text("finished")]),
                )
                .await;
                retry(&live, delay).await;
                let before = Instant::now();
                let receipts = finish(live, 1).await;
                assert_eq!(before.elapsed(), Duration::from_millis(delay));
                assert_eq!(counts.launches.load(SeqCst), 2);
                assert_eq!(receipts.len(), clean.len() + 1);
                let index = clean.len() - 2;
                assert_eq!(receipts[index].front, clean[index].front);
                assert_eq!(receipts[index + 1].front, clean[index].front);
                assert_eq!(receipts[index + 1].attempt, receipts[index].attempt + 1);
                assert_eq!(receipts[index + 2].front, clean[index + 1].front);
                let sent = model.sent.lock().unwrap();
                assert_eq!(sent.len(), receipts.len());
                assert_eq!(sent[index].bytes, sent[index + 1].bytes);
                assert!(body(&sent[index + 2]).contains("handoff"));
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn malformed_optional_summary_exhausts_its_retry_then_uses_the_original_history() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let steps = script(WINDOW, [Malformed, Malformed, Text("finished")]);
        let (live, model, _) = start_paused(&dir.path().join("chat"), format, WINDOW, steps).await;
        let receipts = finish(live, 0).await;
        assert_eq!(receipts.len(), 4);
        let sent = model.sent.lock().unwrap();
        assert_eq!(sent[1].bytes, sent[2].bytes);
        assert!(sent[0].is_continued_by(&sent[3]));
        assert!(!body(&sent[3]).contains("concise handoff"));
    }
}

#[tokio::test(start_paused = true)]
async fn summary_exhausts_the_same_single_retry_and_keeps_both_receipts() {
    for format in FORMATS {
        for window in WINDOWS {
            let dir = tempfile::tempdir().unwrap();
            let mut steps = script(window, [Later(Some(51)), Later(None)]);
            if window.is_some() {
                steps.push(Text("finished"));
            }
            let expected = steps.len();
            let (live, model, _) =
                start_paused(&dir.path().join("chat"), format, window, steps).await;
            let mut events = live.events();
            let mut waits = vec![];
            let mut receipts = 0;
            loop {
                match events.recv().await.unwrap().kind {
                    EventKind::Used(_) => receipts += 1,
                    EventKind::Retrying { after_ms, .. } => waits.push(after_ms),
                    EventKind::Shortened { .. } => panic!("failed summary was applied"),
                    EventKind::Ended { why, answer } => {
                        assert!(window.is_some());
                        assert_eq!(why, "Answer");
                        assert_eq!(answer.as_deref(), Some("finished"));
                        break;
                    }
                    EventKind::Failure(cause)
                        if cause == psyche_runtime::Module::Gateway.cause() =>
                    {
                        assert!(window.is_none());
                        break;
                    }
                    _ => {}
                }
            }
            if window.is_some() {
                live.close().await.unwrap();
            } else {
                assert_eq!(
                    live.close().await,
                    Err(psyche_runtime::Error::Unavailable(
                        psyche_runtime::Module::Gateway
                    ))
                );
            }
            assert_eq!(waits, [51]);
            assert_eq!(receipts, expected);
            let sent = model.sent.lock().unwrap();
            assert_eq!(sent.len(), expected);
            if window.is_some() {
                assert!(sent[0].is_continued_by(&sent[3]));
                assert!(!body(&sent[3]).contains("concise handoff"));
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn stop_during_backoff_does_not_send_another_request() {
    for format in FORMATS {
        for window in WINDOWS {
            let dir = tempfile::tempdir().unwrap();
            let steps = script(window, [Later(Some(60000))]);
            let expected = steps.len();
            let (live, model, _) =
                start_paused(&dir.path().join("chat"), format, window, steps).await;
            retry(&live, 60000).await;
            assert_eq!(live.stop().await.unwrap(), psyche_runtime::Stopped::Stopped);
            tokio::time::advance(Duration::from_secs(61)).await;
            live.close().await.unwrap();
            assert_eq!(model.sent.lock().unwrap().len(), expected);
            let mut history = live.events_after(0);
            let mut stopped = false;
            while let Some(e) = history.recv().await {
                match e.kind {
                    EventKind::Ended { why, .. } => stopped = why == "Stopped",
                    EventKind::Shortened { .. } => panic!("cancelled summary was applied"),
                    _ => {}
                }
            }
            assert!(stopped);
        }
    }
}

#[tokio::test]
async fn automatic_empty_or_tool_reply_bypasses_the_summary_once() {
    for format in FORMATS {
        for bad in [Text("   "), Batch("forbidden")] {
            let dir = tempfile::tempdir().unwrap();
            let (live, model, counts) = start(
                &dir.path().join("chat"),
                format,
                WINDOW,
                script(WINDOW, [bad, Text("finished")]),
            )
            .await;
            let receipts = finish(live, 0).await;
            assert_eq!(receipts.len(), 3);
            assert_eq!(counts.launches.load(SeqCst), 2);
            let sent = model.sent.lock().unwrap();
            assert!(sent[0].is_continued_by(&sent[2]));
            assert!(sent[2].is_continued_by(&sent[1]));
            assert!(body(&sent[1]).contains("concise handoff"));
            assert!(!body(&sent[2]).contains("concise handoff"));
            assert!(body(&sent[2]).contains(GOAL));
        }
    }
}

#[tokio::test]
async fn ordinary_request_after_empty_summary_can_still_recover_from_length() {
    for format in FORMATS {
        let dir = tempfile::tempdir().unwrap();
        let (live, model, _) = start(
            &dir.path().join("chat"),
            format,
            WINDOW,
            script(
                WINDOW,
                [Text(""), Long, Text("overflow handoff"), Text("finished")],
            ),
        )
        .await;
        let receipts = finish(live, 1).await;
        assert_eq!(receipts.len(), 5);
        let sent = model.sent.lock().unwrap();
        assert!(sent[0].is_continued_by(&sent[3]));
        assert!(body(&sent[3]).contains("Summarize the accepted history"));
        assert!(body(&sent[4]).contains("overflow handoff"));
    }
}

#[tokio::test(start_paused = true)]
async fn kill_in_summary_backoff_resumes_only_the_remaining_delay() {
    const CHILD: &str = "PSYCHE_SUMMARY_WAIT_CRASH";
    const DELAY: u64 = 3000;
    for format in FORMATS {
        for window in WINDOWS {
            let case = format!("{format:?}-{}", window.is_some());
            if let Some(path) = std::env::var_os(CHILD) {
                let path = Path::new(&path);
                if !path.ends_with(&case) {
                    continue;
                }
                let (live, _, _) =
                    start_paused(path, format, window, script(window, [Later(Some(DELAY))])).await;
                retry(&live, DELAY).await;
                std::process::exit(87);
            }
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(case);
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "compaction::summary_retry::kill_in_summary_backoff_resumes_only_the_remaining_delay"])
                .env(CHILD, &path)
                .status().unwrap();
            assert_eq!(status.code(), Some(87));
            let gate = Gate::new(Box::new(Policy { ask: false }));
            let saved = psyche_record::Session::open(
                key(),
                RunId(1),
                &gate,
                FileStore::open(&path).unwrap(),
            )
            .await
            .unwrap();
            let items = saved.items().unwrap().to_vec();
            let marker = items.last().unwrap();
            assert!(matches!(
                marker.event,
                Entry::Retrying {
                    after_ms: DELAY,
                    ..
                }
            ));
            drop(saved);
            let remaining = || {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_millis() as u64;
                Duration::from_millis(DELAY.saturating_sub(now.saturating_sub(marker.at.0)))
            };
            let upper = remaining();
            let before = Instant::now();
            let (live, model, counts) = start_paused(
                &path,
                format,
                window,
                vec![Text("handoff"), Text("finished")],
            )
            .await;
            let lower = remaining();
            let receipts = finish(live, 1).await;
            assert!((lower..=upper).contains(&before.elapsed()));
            assert_eq!(counts.launches.load(SeqCst), 0);
            let n = receipts.len();
            assert_eq!(receipts[n - 3].front, receipts[n - 2].front);
            assert_eq!(model.sent.lock().unwrap().len(), 2);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn summary_deadline_is_visible_before_the_gateway_settles_the_attempt() {
    for window in WINDOWS {
        let dir = tempfile::tempdir().unwrap();
        let expired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (live, _, _) = start_paused(
            &dir.path().join("chat"),
            Format::Responses,
            window,
            script(
                window,
                [Stall(expired.clone()), Text("handoff"), Text("finished")],
            ),
        )
        .await;
        retry(&live, 2000).await;
        assert!(expired.load(SeqCst));
        finish(live, 1).await;
    }
}
