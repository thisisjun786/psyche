// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

impl Point {
    fn is_child(&self, task: &str) -> bool {
        self.messages[0]["content"].to_string().contains(task)
    }
}

/// The parent's next request and the child's first one, in either order.
async fn both(s: &mut Scene, task: &str) -> (Point, Point) {
    let (one, two) = (s.point().await, s.point().await);
    if one.is_child(task) {
        (two, one)
    } else {
        (one, two)
    }
}

#[tokio::test]
async fn the_parent_works_on_and_reads_each_result_as_it_comes() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
    let args = json!({"name": "east", "task": "look east", "background": true});
    s.point().await.call("d", "delegate", args);
    let (parent, child) = both(&mut s, "look east").await;
    let seen = parent.messages.clone();
    parent.calls(&[
        ("look", "task_output", json!({"id": "east"})),
        ("list", "task_output", json!({})),
    ]);
    let parent = s.point().await;
    parent.extends(&seen);
    let text = parent.last();
    assert!(text.contains("is still working"), "{text}");
    assert!(text.contains("is working"), "{text}");

    // An answer now is not the last word, since a result is still to come.
    parent.say("I will tell you.");
    s.until(|kind| matches!(kind, EventKind::Used(_)).then_some(()))
        .await;
    child.say("The bridge is open.");
    let parent = s.point().await;
    assert!(
        parent.last().contains("The bridge is open."),
        "{}",
        parent.last()
    );
    parent.say("It is open.");
    s.answered("It is open.").await;
    s.close().await;
}

#[tokio::test]
async fn one_child_can_be_ended_and_a_stop_ends_all() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
    let args = json!({"name": "east", "task": "look east", "background": true});
    s.point().await.call("d", "delegate", args);
    let (parent, child) = both(&mut s, "look east").await;
    child.call("c", "shell", json!({"command": "slow"}));
    s.launched(1).await;
    parent.call("end", "task_stop", json!({"id": "east"}));
    let parent = s.point().await;
    assert!(s.shell.fake("slow").stopped.load(SeqCst));
    let text = json!(parent.messages).to_string();
    assert!(text.contains("has ended"), "{text}");

    let args = json!({"name": "west", "task": "look west", "background": true});
    parent.call("d2", "delegate", args);
    let (_parent, child) = both(&mut s, "look west").await;
    child.call("c2", "shell", json!({"command": "slower"}));
    s.launched(2).await;
    assert_eq!(s.live.stop().await, Ok(psys_runtime::Stopped::Stopped));
    assert!(s.shell.fake("slower").stopped.load(SeqCst));
    s.close().await;
}

#[tokio::test]
async fn a_child_cannot_leave_a_command_behind() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Scene::open(dir.path(), How::Create, Some("go")).await;
    let args = json!({"name": "east", "task": "look east"});
    s.point().await.call("d", "delegate", args);
    let child = s.point().await;
    assert!(!child.tools.to_string().contains("task_output"));
    child.call(
        "c",
        "shell",
        json!({"command": "serve", "background": true}),
    );
    let child = s.point().await;
    assert!(
        child.last().contains("without background"),
        "{}",
        child.last()
    );
    assert_eq!(s.shell.launched.lock().unwrap().len(), 0);
    child.say("I could not.");
    s.point().await.say("ok");
    s.answered("ok").await;
    s.close().await;
}
