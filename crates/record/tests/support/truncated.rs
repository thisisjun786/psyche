// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

fn limited(id: &str, text: &str, cut: usize, failed: bool) -> Entry {
    ActResult::Truncated {
        text: text.into(),
        cut,
        failed,
    }
    .into_entry(id.into())
}

#[tokio::test]
async fn only_trusted_cuts_mask_a_partial_value_and_only_normal_results_reopen() {
    let mut seed = session().await;
    seed.record(calls(&["a", "b", "c", "d"])).await.unwrap();
    let dir = std::env::temp_dir().join(format!("limited-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("s");
    let store = psyche_record::FileStore::open(&path).unwrap();
    let mut writer = store.open(key("s")).await.unwrap().writer;
    store.append(&mut writer, 0, seed.read()).await.unwrap();
    drop(store);
    let mut s = reopen(&path, 1)
        .await
        .with_hidden(vec!["violet meadow".into()]);
    let before = std::fs::read(&path).unwrap();
    for cut in [1, 4, usize::MAX] {
        assert!(s.record(limited("a", "日", cut, false)).await.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
    let text = "[limit]\n日 violet";
    let escaped = r"vi\u006flet";
    let suffix = r" \u2603";
    let saved = s
        .record_batch(vec![
            limited("a", text, text.len(), false),
            limited("b", &format!("{escaped}{suffix}"), escaped.len(), true),
            ActResult::Completed(text.into()).into_entry("c".into()),
            limited("d", "ordinary words", 14, false),
        ])
        .await
        .unwrap();
    drop(s);
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(!raw.to_lowercase().contains("truncated"));
    let all = reopen(&path, 1).await.items().unwrap().to_vec();
    assert_eq!(&all[2..], saved);
    for (item, (expected, status)) in saved.iter().zip([
        ("[limit]\n日 «redacted-secret»", How::Done),
        (r"«redacted-secret» \u2603", How::Failed),
        (text, How::Done),
        ("ordinary words", How::Done),
    ]) {
        assert!(
            matches!(&item.event,Entry::ToolResult{text,view,how,..} if text==expected && &text[view.clone()]==expected && *how==status)
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_limited_late_result_keeps_its_slot() {
    let mut s = session().await.with_hidden(vec!["violet meadow".into()]);
    s.record_batch(vec![
        calls(&["a"]),
        Entry::Question {
            why: QuestionWhy::Permission,
            id: QuestionId(1),
            call_id: "a".into(),
            call: Call {
                act: Act {
                    id: 0,
                    rev: 0,
                    kind: Kind::Read,
                },
                tool: "t".into(),
                args: "{}".into(),
            },
        },
        Entry::Pending { id: "a".into() },
        Entry::QuestionClosed {
            id: QuestionId(1),
            yes: true,
        },
    ])
    .await
    .unwrap();
    let item = s.record(limited("a", "violet", 6, true)).await.unwrap();
    assert!(
        matches!(item.event,Entry::LateTool{text,how:How::Failed,..} if text==psyche_masking::SECRET)
    );
}
