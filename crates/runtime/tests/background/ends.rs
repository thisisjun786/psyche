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
