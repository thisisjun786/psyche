// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::sync::atomic::Ordering;

pub(super) async fn check_overlap(dir: &Path) {
    let mut starts = 0;
    for item in journal(dir, parent()).await {
        match item.event {
            Entry::ChildStarted(c) => {
                starts += 1;
                let child = journal(dir, c.child).await;
                assert!(child.iter().any(|i| matches!(i.event, Entry::Words(_))));
                assert!(
                    !child
                        .iter()
                        .any(|i| { matches!(i.event, Entry::Answer { .. } | Entry::Ended { .. }) })
                );
            }
            Entry::ChildSettled(_) => panic!("child settled before overlap cut"),
            _ => {}
        }
    }
    assert_eq!(starts, 2);
}

impl Plan {
    pub(super) async fn successive(&self, dir: &Path, kill: usize, seed: u64) -> (usize, usize) {
        let mut delegates = self.calls.into_iter().filter(|&i| i < WRITE);
        let first = delegates.next().unwrap();
        let later = delegates.next().unwrap();
        let approvals = [later, first];
        let order = if seed & 2 == 0 {
            approvals
        } else {
            [first, later]
        };
        let history = if dir.join("parent").exists() {
            journal(dir, parent()).await
        } else {
            vec![]
        };
        // Children with a durable answer can finish without entering send again.
        let mut answered = [false; 3];
        for item in &history {
            if let Entry::ChildStarted(c) = &item.event
                && dir.join(&c.child.name).exists()
            {
                let i = IDS.iter().position(|&id| id == c.call_id).unwrap();
                answered[i] = journal(dir, c.child.clone())
                    .await
                    .iter()
                    .any(|item| matches!(item.event, Entry::Answer { .. }));
            }
        }
        let mut script = script::Script::new(self);
        script.pair = Some([first, later]);
        let script = Arc::new(script);
        let disk = disk::Disk::new(dir, kill);
        let count = disk.count.clone();
        let parts = Parts::new(script.clone(), Gate::new(Box::new(Ask)), move |key| {
            disk.store(key)
        });
        let live = Icarus::new(parts)
            .open(
                parent(),
                script::opening(dir, self.format),
                Open::Either,
                history
                    .is_empty()
                    .then(|| (GOAL.into(), Delivery::Immediate)),
            )
            .await
            .unwrap();
        let mut events = live.events_after(0);
        let mut questions = [None; 3];
        let mut outputs = vec![];
        let mut remaining = order.into_iter();
        let mut overlap = 0;
        loop {
            match events.recv().await.expect("driver closed").kind {
                EventKind::Question {
                    id,
                    call_id,
                    reason,
                    ..
                } => {
                    assert_eq!(reason, Reason::Permission);
                    let i = IDS.iter().position(|&id| id == call_id).unwrap();
                    assert!(questions[i].replace(id).is_none());
                    if i == first {
                        if !history
                            .iter()
                            .any(|item| matches!(&item.event, Entry::Words(m) if m.text == UPDATE))
                        {
                            live.say(UPDATE, self.delivery).await.unwrap();
                        }
                        continue;
                    }
                    assert_eq!(i, later);
                    for j in approvals {
                        let q = questions[j].unwrap();
                        if !history.iter().any(|item| {
                            matches!(item.event, Entry::QuestionClosed { id, .. } if id == q)
                        }) {
                            assert_eq!(live.answer(q, Decision::Yes).await.unwrap(), Status::Taken);
                        }
                        if !answered[j] {
                            script.entered[j].notified().await;
                        }
                    }
                    // In the control run both sends are now blocked. The last
                    // successful append left both starts live, neither settled.
                    overlap = count.load(Ordering::Relaxed);
                    script.release[order[0]].notify_one();
                }
                EventKind::ToolOutput { call_id, text } => outputs.push((call_id, text)),
                EventKind::ToolEnded { call_id, how } => {
                    assert_eq!(call_id, IDS[remaining.next().expect("extra settlement")]);
                    assert_eq!(how, How::Done);
                    if let Some(&next) = remaining.as_slice().first() {
                        script.release[next].notify_one();
                    }
                }
                EventKind::Ended { answer, why } => {
                    assert_eq!(answer.as_deref(), Some(DONE), "{why}");
                    break;
                }
                EventKind::Failure(e) => panic!("{e}"),
                EventKind::Unread { .. } => panic!("lost update"),
                _ => {}
            }
        }
        live.close().await.unwrap();
        assert_eq!(remaining.len(), 0);
        assert_eq!(
            outputs,
            order.map(|i| (IDS[i].to_owned(), format!("{} clear", IDS[i])))
        );
        let items = journal(dir, parent()).await;
        let mut starts = vec![];
        let mut decisions = vec![];
        let mut pending = vec![];
        let mut settled = vec![];
        let mut answers = vec![];
        for item in &items {
            match &item.event {
                Entry::Answer { answer, .. } => answers.push(answer.end.clone().unwrap()),
                Entry::QuestionClosed { id, yes } => {
                    assert_eq!(answers, [Stop::Calls, Stop::Calls]);
                    assert!(*yes);
                    decisions.push(*id);
                }
                Entry::Pending { id } => pending.push(id.as_str()),
                Entry::ChildStarted(c) => {
                    assert!(settled.is_empty());
                    starts.push(c.call_id.as_str());
                    let child = journal(dir, c.child.clone()).await;
                    check_end(&child, &format!("{} clear", c.call_id));
                }
                Entry::ChildSettled(c) => {
                    assert_eq!(c.how, ChildHow::Done);
                    settled.push((c.call_id.clone(), c.result.clone()));
                }
                Entry::ToolResult { .. } | Entry::LateTool { .. } => panic!("extra result"),
                _ => {}
            }
        }
        assert_eq!(answers, [Stop::Calls, Stop::Calls, Stop::Done]);
        assert_eq!(decisions, approvals.map(|i| questions[i].unwrap()));
        assert_eq!(starts, approvals.map(|i| IDS[i]));
        assert_eq!(pending, [IDS[first]]);
        assert_eq!(settled, outputs);
        check_end(&items, DONE);
        (count.load(Ordering::Relaxed), overlap)
    }
}
