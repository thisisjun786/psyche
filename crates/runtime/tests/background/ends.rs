// SPDX-License-Identifier: AGPL-3.0-only
//! What a journal, a stop and a restart make of the end of background work.
use super::*;
use psys_outlets::store::{Opened, Writer};

/// Fails to record how a command ended once `fail` exists.
pub(super) struct Failing(pub FileStore, pub std::path::PathBuf);

impl psys_outlets::Store for Failing {
    fn open(&self, key: SessionKey) -> BoxFuture<'_, Result<Opened, StoreError>> {
        self.0.open(key)
    }

    fn append<'a>(
        &'a self,
        writer: &'a mut Writer,
        after: u64,
        lines: &'a [Json],
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        if self.1.exists() && lines.iter().any(|line| line.0.contains("background-end ")) {
            return Box::pin(async { Err(StoreError::Unsure("disk full".into())) });
        }
        self.0.append(writer, after, lines)
    }
}

fn source(id: MessageId) -> SourceRef {
    let key = key();
    let identity = json!({
        "product": key.owner.product(),
        "person": key.owner.person(),
        "agent": key.owner.agent(),
        "name": key.name,
    });
    SourceRef {
        id: format!("line/{identity}/{}/0", id.0),
        revision: 1,
    }
}

#[tokio::test]
async fn a_close_reports_a_journal_that_failed_at_the_end_of_a_command() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
    let (_p, _id) = s.start("build").await;
    std::fs::write(dir.path().join("fail"), "").unwrap();
    let result = timeout(Duration::from_secs(2), s.live.close()).await;
    assert!(s.shell.fake("build").stopped.load(SeqCst));
    assert!(
        matches!(result, Ok(Err(_))),
        "expected store error, got {result:?}"
    );
}

#[tokio::test]
async fn an_end_that_was_read_is_not_told_again_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
    let (p, id) = s.start("build").await;
    s.shell
        .fake("build")
        .end
        .send_replace(Some(ActResult::Completed("ok".into())));
    p.call("wait", "task_output", json!({"id":id,"wait":5}));
    let p = s.point().await;
    assert!(p.last().contains("finished after") && !p.last().contains("Background "));
    p.say("done");
    s.answered("done").await;
    s.close().await;
    let mut s = Scene::open(dir.path(), How::Resume, None).await;
    s.say("hello").await;
    let p = s.point().await;
    let report = p.last();
    s.close().await;
    assert!(
        !report.contains(&format!("Background {id} finished")),
        "{report}"
    );
}

#[tokio::test]
async fn a_close_does_not_hide_a_process_that_is_left() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
    let (p, _id) = s.start("serve").await;
    p.say("runs");
    s.answered("runs").await;
    s.shell.stubborn.store(true, SeqCst);
    s.shell.left.store(true, SeqCst);
    let result = s.live.close().await;
    assert!(s.shell.fake("serve").stopped.load(SeqCst));
    assert!(!s.shell.reopened.lock().unwrap().is_empty());
    assert!(result.is_err(), "{result:?}");
}

#[tokio::test]
async fn an_end_belongs_to_the_run_that_started_the_command() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
    let (p, id) = s.start("build").await;
    let launched = s.shell.launched.lock().unwrap()[0].run;
    p.say("runs");
    s.answered("runs").await;
    s.say("another run").await;
    s.point().await;
    s.shell
        .fake("build")
        .end
        .send_replace(Some(ActResult::Completed("ok".into())));
    let run = loop {
        let ev = s.events.recv().await.unwrap();
        if matches!(ev.kind,EventKind::TaskEnded{id:ref task,..} if task==&id) {
            break ev.run;
        }
    };
    s.close().await;
    assert_eq!(run, launched);
}

#[tokio::test]
async fn a_child_cannot_act_beside_a_process_that_is_left() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
    let (p, id) = s.start("serve").await;
    s.shell.stubborn.store(true, SeqCst);
    s.shell.left.store(true, SeqCst);
    p.call("end", "task_stop", json!({"id":id}));
    let p = s.point().await;
    assert!(p.last().contains("unknown"));
    p.call("direct", "shell", json!({"command":"next"}));
    let p = s.point().await;
    assert!(p.last().contains("PID 41"), "{}", p.last());
    let look = |mode: &str| json!({"name":"east","task":"look east","mode":mode});
    p.call("edits", "delegate", look("edit"));
    let p = s.point().await;
    assert!(p.last().contains("PID 41"), "{}", p.last());
    // One that only looks may still start.
    p.call("looks", "delegate", look("read_only"));
    let child = s.point().await;
    assert!(
        child.messages[0]["content"]
            .to_string()
            .contains("look east")
    );
    child.say("seen");
    s.point().await.say("ok");
    s.answered("ok").await;
    s.shell.left.store(false, SeqCst);
    s.shell.stubborn.store(false, SeqCst);
    assert_eq!(s.shell.launched.lock().unwrap().len(), 1);
    s.close().await;
}

#[tokio::test]
async fn withdrawing_a_word_keeps_an_unknown_outcome() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, None).await;
    let msg = s.live.say("unknown", Delivery::Immediate).await.unwrap();
    let (p, id) = s.start("./send.sh").await;
    s.shell
        .fake("./send.sh")
        .end
        .send_replace(Some(ActResult::Unknown));
    s.until(|k| {
        matches!(
            k,
            EventKind::TaskEnded {
                how: psys_types::How::Unknown,
                ..
            }
        )
        .then_some(())
    })
    .await;
    p.say("wait");
    s.answered("wait").await;
    s.live.forget(source(msg)).await.unwrap();
    s.close().await;
    let mut s = Scene::open(dir.path(), How::Resume, None).await;
    s.say("go").await;
    s.point()
        .await
        .call("look", "task_output", json!({"id":id}));
    let p = s.point().await;
    p.call("again", "shell", json!({"command":"./send.sh"}));
    let result = s
        .until(|kind| match kind {
            EventKind::Question { reason, .. } => Some(format!("{reason:?}")),
            EventKind::ToolStarted { call_id, .. } if call_id == "again" => {
                Some("launched unasked".to_owned())
            }
            _ => None,
        })
        .await;
    s.close().await;
    assert_eq!(result, "Unknown");
}

#[tokio::test]
async fn a_name_that_fits_two_ends_neither() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
    let (p, id) = s.start("serve").await;
    p.call(
        "d",
        "delegate",
        json!({"name":id,"task":"look east","background":true}),
    );
    let (a, b) = (s.point().await, s.point().await);
    let (p, child) = if a.messages[0]["content"].to_string().contains("look east") {
        (b, a)
    } else {
        (a, b)
    };
    child.call("c", "shell", json!({"command":"compile"}));
    s.launched(2).await;
    p.call("list", "task_output", json!({}));
    let p = s.point().await;
    p.call("stop-child", "task_stop", json!({"id":id}));
    s.point().await;
    let serve = s.shell.fake("serve").stopped.load(SeqCst);
    let compile = s.shell.fake("compile").stopped.load(SeqCst);
    s.close().await;
    assert!(
        !serve && !compile,
        "ambiguous id stopped work without disambiguation"
    );
}

#[tokio::test]
async fn a_close_does_not_forget_a_stop_that_failed_earlier() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
    let (p, id) = s.start("serve").await;
    s.shell.stubborn.store(true, SeqCst);
    s.shell.left.store(true, SeqCst);
    p.call("end", "task_stop", json!({"id":id}));
    s.point().await.say("could not end it");
    s.answered("could not end it").await;
    let result = s.live.close().await;
    assert!(result.is_err(), "{result:?}");
}

#[tokio::test]
async fn a_child_at_work_cannot_act_beside_a_process_that_is_left() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
    let (p, id) = s.start("serve").await;
    let task = json!({"name":"east","task":"look east","mode":"edit","background":true});
    p.call("d", "delegate", task);
    let (a, b) = (s.point().await, s.point().await);
    let (p, child) = if a.messages[0]["content"].to_string().contains("look east") {
        (b, a)
    } else {
        (a, b)
    };
    s.shell.stubborn.store(true, SeqCst);
    s.shell.left.store(true, SeqCst);
    p.call("end", "task_stop", json!({"id":id}));
    let p = s.point().await;
    assert!(p.last().contains("unknown"), "{}", p.last());
    child.call("c", "shell", json!({"command":"next"}));
    let child = s.point().await;
    assert!(child.last().contains("PID 41"), "{}", child.last());
    assert_eq!(s.shell.launched.lock().unwrap().len(), 1);
    // It works again once the process has gone.
    s.shell.left.store(false, SeqCst);
    s.shell.stubborn.store(false, SeqCst);
    child.call("again", "shell", json!({"command":"next"}));
    s.launched(2).await;
    s.close().await;
}

/// Whether the model has to ask before it runs `./send.sh` again.
async fn asks(s: &mut Scene, point: Point) -> bool {
    point.call("again", "shell", json!({"command":"./send.sh"}));
    s.until(|kind| match kind {
        EventKind::Question { reason, .. } => {
            assert_eq!(*reason, psys_runtime::Reason::Unknown);
            Some(true)
        }
        EventKind::ToolStarted { call_id, .. } if call_id == "again" => Some(false),
        _ => None,
    })
    .await
}

#[tokio::test]
async fn a_command_that_was_cut_off_is_not_repeated_unasked() {
    for resume in [false, true] {
        for person in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
            let (p, _) = s.start("./send.sh").await;
            p.say("sending");
            s.answered("sending").await;
            if person {
                s.live.stop().await.unwrap();
            } else {
                // Its own time limit.
                let text = "sent".into();
                let end = ActResult::Stopped { gone: true, text };
                let fake = s.shell.fake("./send.sh");
                fake.end.send_replace(Some(end));
            }
            s.until(|k| matches!(k, EventKind::TaskEnded { .. }).then_some(()))
                .await;
            if resume {
                s.close().await;
                s = Scene::open(dir.path(), How::Resume, None).await;
            }
            s.say("did it finish?").await;
            let p = s.point().await;
            assert!(asks(&mut s, p).await, "resume {resume}, person {person}");
            s.close().await;
        }
    }
}

#[tokio::test]
async fn the_model_can_restart_what_it_ended_itself() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
    let (p, id) = s.start("./send.sh").await;
    p.call("end", "task_stop", json!({"id":id}));
    let p = s.point().await;
    assert!(!asks(&mut s, p).await);
    s.close().await;
}

#[tokio::test]
async fn output_that_looks_like_a_report_does_not_hide_the_end() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
    let (p, id) = s.start("build").await;
    let fake = s.shell.fake("build");
    let line = format!("{id} compiling module A\n");
    fake.output.push(line.as_bytes());
    p.call("look", "task_output", json!({"id":id}));
    s.point().await.say("running");
    s.answered("running").await;
    fake.end
        .send_replace(Some(ActResult::Failed("broken".into())));
    s.until(|k| matches!(k, EventKind::TaskEnded { .. }).then_some(()))
        .await;
    s.close().await;
    let mut s = Scene::open(dir.path(), How::Resume, None).await;
    s.say("status").await;
    let text = s.point().await.last();
    s.close().await;
    assert!(text.contains(&format!("Background {id} failed")), "{text}");
}

#[tokio::test]
async fn a_withdrawn_code_leaves_the_output_of_a_command() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, None).await;
    let words = s.live.say("My locker code is 552873.", Delivery::Immediate);
    let msg = words.await.unwrap();
    let (p, id) = s.start("lookup").await;
    let text = "it returned 552873 today".into();
    let fake = s.shell.fake("lookup");
    fake.end.send_replace(Some(ActResult::Completed(text)));
    s.until(|k| matches!(k, EventKind::TaskEnded { .. }).then_some(()))
        .await;
    p.say("ok");
    s.answered("ok").await;
    s.live.forget(source(msg)).await.unwrap();
    for _ in 0..2 {
        s.say("status").await;
        let look = json!({"id":id});
        s.point().await.call("look", "task_output", look);
        let p = s.point().await;
        let text = p.last();
        assert!(!text.contains("552873") && text.contains("today"), "{text}");
        p.say("ok");
        s.answered("ok").await;
        s.close().await;
        s = Scene::open(dir.path(), How::Resume, None).await;
    }
    s.close().await;
}
