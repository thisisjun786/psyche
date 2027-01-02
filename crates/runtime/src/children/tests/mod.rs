// SPDX-License-Identifier: AGPL-3.0-only
mod late;
mod lifecycle;
mod receipt;
mod worker;

use psys_types::*;
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

pub const RUN: RunId = RunId(1);

pub fn key(name: &str) -> SessionKey {
    SessionKey {
        owner: Owner::new("editor", "author", "assistant").unwrap(),
        name: name.into(),
    }
}

pub fn grant(root: &std::path::Path) -> ChildGrant {
    ChildGrant {
        tools: vec!["read".into()],
        folder: root.canonicalize().unwrap().to_str().unwrap().into(),
        limits: Limits {
            turns: 5,
            retries: 2,
            deaths: 1,
            all_deaths: 3,
            ms: 500,
        },
    }
}

pub fn opening(name: &str, grant: ChildGrant, parent: Option<ChildFirst>) -> Entry {
    Entry::Opened(Box::new(Opening {
        affinity: key(name),
        format: Format::Messages,
        model: "test".into(),
        effort: "".into(),
        thinking: None,
        max_output: 1024,
        lane: Lane("test".into()),
        fixed: "test".into(),
        tail: String::new(),
        tools: vec![],
        shape: None,
        grant,
        parent,
    }))
}

pub fn calls(ids: &[&str]) -> Entry {
    Entry::Answer {
        request: 1,
        attempt: 1,
        answer: Answer {
            blocks: ids
                .iter()
                .map(|id| Block::Call {
                    id: (*id).into(),
                    item_id: None,
                    tool: format!("review_{id}"),
                    args: Json("{}".into()),
                })
                .collect(),
            end: Some(Stop::Calls),
            native_stop: None,
        },
    }
}

pub fn start(id: &str, grant: ChildGrant) -> ChildStarted {
    ChildStarted {
        child: key(id),
        call_id: id.into(),
        grant,
        carry: None,
        route: None,
        brief: None,
    }
}

pub struct Sandbox(pub PathBuf);

impl Sandbox {
    pub fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "psyche-children-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
