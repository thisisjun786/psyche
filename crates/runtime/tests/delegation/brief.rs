// SPDX-License-Identifier: AGPL-3.0-only
//! The host words a child's first message, and refuses a request that is too wide before anything starts.
use super::{refusal::finish, *};
use psys_types::How as Outcome;

#[derive(Default)]
struct Asked(Mutex<Vec<String>>);
impl Model for Asked {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        common::render(request)
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        let body = String::from_utf8_lossy(&wire.bytes).into_owned();
        let first = self.0.lock().unwrap().is_empty();
        self.0.lock().unwrap().push(body);
        let mut pieces = Vec::new();
        if first {
            for (name, folder) in [("east", "."), ("west", "..")] {
                let args = serde_json::json!({"name": name, "task": "look", "folder": folder, "tools": []});
                pieces.push(Piece::Block(Block::Call {
                    id: name.into(),
                    item_id: None,
                    tool: "delegate".into(),
                    args: Json(args.to_string()),
                }));
            }
            pieces.push(Piece::End(Stop::Calls));
        } else {
            pieces.extend([Piece::Text("finished".into()), Piece::End(Stop::Done)]);
        }
        Box::pin(async move { Ok(Box::new(Reply(pieces.into_iter())) as Box<dyn Answering>) })
    }
}

#[tokio::test]
async fn a_child_gets_the_hosts_brief_and_a_wider_request_never_starts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    let model = Arc::new(Asked::default());
    let mut parts = Parts::new(model.clone(), Gate::new(Box::new(Policy)), move |key| {
        FileStore::open(root.join(&key.name)).map_err(|e| StoreError::Unsure(e.to_string()))
    });
    parts.child_brief = Some(Arc::new(|items, spec| {
        assert!(matches!(items[0].event, Entry::Opened(_)));
        let brief = match spec.folder.as_deref() {
            Some("..") => Err("\"..\" lies outside the scope".into()),
            _ => Ok(Some(format!("{}\n\nPiece of: the harbour", spec.task))),
        };
        Box::pin(async { brief })
    }));
    finish(parts, opening(dir.path())).await;

    let log = items(dir.path(), parent()).await;
    let started: Vec<_> = (log.iter())
        .filter_map(|item| match &item.event {
            Entry::ChildStarted(start) => Some(start),
            _ => None,
        })
        .collect();
    assert_eq!(started.len(), 1, "the wider request starts nothing");
    let brief = "look\n\nPiece of: the harbour";
    assert_eq!(started[0].brief.as_deref(), Some(brief));
    let child = items(dir.path(), started[0].child.clone()).await;
    assert!(
        child
            .iter()
            .any(|item| matches!(&item.event, Entry::Words(words) if words.text == brief))
    );
    assert!(log.iter().any(|item| matches!(
        &item.event,
        Entry::ToolResult { id, how: Outcome::Blocked, text, .. }
            if id == "west" && text.contains("lies outside the scope")
    )));
}
