// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::fs;

#[tokio::test]
async fn settled_unknown_action_cannot_begin_again() {
    use psys_permission::Decision;
    use psys_session_journal::{FileStore, Refused};
    let dir = std::env::temp_dir().join(format!("completed-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("s");
    let mut seed = session().await;
    seed.record(calls(&["read", "send"])).await.unwrap();
    let store = FileStore::open(&path).unwrap();
    let mut writer = store.open(key("s")).await.unwrap().writer;
    store.append(&mut writer, 0, seed.read()).await.unwrap();
    drop(store);
    let gate = Gate::new(Box::new(Yes));
    let open = || Session::open(key("s"), RunId(1), &gate, FileStore::open(&path).unwrap());
    let token = |id, kind| {
        let call = Call {
            act: Act { id, rev: 0, kind },
            tool: "t".into(),
            args: "{}".into(),
        };
        let Decision::Allowed(a) = gate.decide(&key("s"), RunId(1), call, None) else {
            panic!()
        };
        a
    };
    let mut s = open().await.unwrap();
    s.begin(vec![token(1, Kind::Outward)]).await.unwrap();
    drop(s);
    let mut bytes = fs::read(&path).unwrap();
    let pos = bytes.len() - 60;
    bytes[pos] ^= 1;
    fs::write(&path, bytes).unwrap();
    let mut s = open().await.unwrap();
    s.settle_doubtful_tail(vec![ActResult::Unknown.into_entry("send".into())])
        .await
        .unwrap();
    for _ in 0..2 {
        assert_eq!(s.doubtful_tail(), None);
        assert!(matches!(
            s.begin(vec![token(1, Kind::Outward)]).await,
            Err(Refused::Duplicate)
        ));
        drop(s);
        s = open().await.unwrap();
    }
    s.begin(vec![token(0, Kind::Read)]).await.unwrap();
    s.record(result("read", "done")).await.unwrap();
    drop(s);
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn settling_a_doubtful_tail_is_one_batch() {
    let dir = std::env::temp_dir().join(format!("settle-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("session.jsonl");
    let mut seed = session().await;
    seed.record_batch(vec![
        calls(&["read", "child", "ask", "send"]),
        started("child"),
        Entry::Question {
            why: QuestionWhy::Permission,
            id: QuestionId(1),
            call_id: "ask".into(),
            call: Call {
                act: Act {
                    id: 2,
                    rev: 0,
                    kind: Kind::Outward,
                },
                tool: "t".into(),
                args: "{}".into(),
            },
        },
    ])
    .await
    .unwrap();
    let store = psys_session_journal::FileStore::open(&path).unwrap();
    let mut writer = store.open(key("s")).await.unwrap().writer;
    store.append(&mut writer, 0, seed.read()).await.unwrap();
    drop(store);
    let before = fs::read(&path).unwrap();
    let mut damaged = before.clone();
    damaged.extend_from_slice(b"damaged\n");
    fs::write(&path, damaged).unwrap();
    let mut s = reopen(&path, 1).await;
    assert_eq!(s.doubtful_tail(), Some(0));
    let unknown = Entry::ToolResult {
        id: "send".into(),
        text: "unknown".into(),
        view: 0..7,
        how: How::Unknown,
        from: vec![],
        gaps: Vec::new(),
        repeats: Vec::new(),
        files: Vec::new(),
    };
    assert!(
        s.settle_doubtful_tail(vec![unknown.clone(), unknown.clone()])
            .await
            .is_err()
    );
    assert_eq!(s.doubtful_tail(), Some(0));
    assert_eq!(fs::read(&path).unwrap(), before);
    let written = s.settle_doubtful_tail(vec![unknown]).await.unwrap();
    assert_eq!(written.len(), 4);
    for (item, id) in written.iter().zip(["read", "child", "ask"]) {
        assert_eq!(item.event, Entry::Pending { id: id.into() });
    }
    assert_eq!(s.doubtful_tail(), None);
    drop(s);
    let bytes = fs::read(&path).unwrap();
    assert_eq!(
        bytes[before.len()..]
            .iter()
            .filter(|&&b| b == b'\n')
            .count(),
        1
    );
    for cut in before.len()..=bytes.len() {
        fs::write(&path, &bytes[..cut]).unwrap();
        let full = cut == bytes.len();
        for _ in 0..2 {
            let s = reopen(&path, 1).await;
            assert_eq!(s.doubtful_tail().is_none(), full, "cut {cut}");
            assert_eq!(
                s.items().unwrap().len(),
                seed.read().len() + if full { 4 } else { 0 }
            );
        }
        // Each cut starts with just the original doubtful copy.
        if cut > before.len() && !full {
            fs::remove_file(dir.join("session.jsonl.torn.1")).unwrap();
        }
    }
    let mut s = reopen(&path, 1).await;
    assert!(matches!(
        s.record(result("read", "done")).await.unwrap().event,
        Entry::LateTool { .. }
    ));
    s.record(settled("child")).await.unwrap();
    s.record(Entry::QuestionClosed {
        id: QuestionId(1),
        yes: false,
    })
    .await
    .unwrap();
    drop(s);
    fs::remove_dir_all(dir).unwrap();
}
