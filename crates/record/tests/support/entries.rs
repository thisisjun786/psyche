// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

#[tokio::test]
async fn whole_journal_retains_positions_and_marks_withdrawn_copies() {
    let folder = Folder::new("entries");
    let db = Sessions::at(&folder.0);
    let mut s = start(&db).await;
    let path = folder.journal();
    let before = s.items().unwrap().to_vec();
    assert_eq!(db.entries(&key()).unwrap().items, before);
    let copy = db.fork(&key(), 11, "copy").await.unwrap();
    let mut child = Session::open(
        copy.clone(),
        RunId(4),
        &Gate::new(Box::new(Deny)),
        db.resume(&copy).unwrap(),
    )
    .await
    .unwrap();
    let cut = say(&mut child, 2, "local").await;
    let nested = db.fork(&copy, cut, "nested").await.unwrap();
    let lines = past_lines(&db, &key().name).await;
    for source in [
        source(1),
        lines[0].source.clone(),
        lines[3].source.clone(),
        lines[4].source.clone(),
    ] {
        s.record(Entry::Withdrawn { source }).await.unwrap();
    }
    for k in [&key(), &copy, &nested] {
        let all = db.entries(k).unwrap();
        assert_eq!(
            all.withdrawn.into_iter().collect::<Vec<_>>(),
            [2, 4, 7, 8, 10]
        );
        assert!(
            matches!(&all.items.iter().find(|i| i.seq==10).unwrap().event,Entry::Shortened(s) if s.summary.is_empty())
        );
        assert!(matches!(&all.items[1].event,Entry::Words(m) if m.text.is_empty()));
        assert!(matches!(&all.items[3].event,Entry::Note(_,n) if n.text.is_empty()));
        assert!(
            matches!(&all.items[6].event,Entry::Answer{answer,..} if matches!(answer.blocks[1],Block::Call{..}) && answer.blocks[0]==Block::Text(String::new()))
        );
        assert!(
            matches!(&all.items[7].event,Entry::ToolResult{text,view,..} if text.is_empty() && view.is_empty())
        );
        assert_eq!(all.items[5], before[5]);
    }
    assert_eq!(
        db.entries(&nested).unwrap().origins,
        [(11, key()), (cut, copy)]
    );
    drop(s);
    fs::write(path, b"broken\n").unwrap();
    let all = db.entries(&nested).unwrap();
    assert!(all.withdrawn.contains(&2));
    assert!(
        matches!(&all.items.iter().find(|i|i.seq==cut-1).unwrap().event,Entry::Words(m) if m.text=="local")
    );
}

#[tokio::test]
async fn launches_keep_sequence_and_optional_time() {
    use psys_session_journal::{
        Store,
        tools::{Identity, Launched},
    };
    let folder = Folder::new("launches");
    let db = Sessions::at(&folder.0);
    let store = db.create(&key()).unwrap();
    let mut writer = store.open(key()).await.unwrap().writer;
    let receipt = Launched {
        run: RunId(2),
        act: 4,
        revision: 1,
        identity: Identity {
            pid: 123,
            start_time: 7,
            launch_id: [3; 16],
        },
    };
    let lines = [
        serde_json::json!({"launched":receipt}),
        serde_json::json!({"launched":receipt,"at":88}),
    ]
    .map(|v| Json(v.to_string()));
    store.append(&mut writer, 0, &lines).await.unwrap();
    let all = db.entries(&key()).unwrap();
    assert_eq!(all.launches.len(), 2);
    for (i, l) in all.launches.iter().enumerate() {
        assert_eq!(l.seq, i as u64 + 1);
        assert_eq!(l.at, (i == 1).then_some(At(88)));
        assert_eq!(l.receipt, receipt);
    }
}
