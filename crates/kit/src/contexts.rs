// SPDX-License-Identifier: AGPL-3.0-only
//! Let the model open guidance for a kind of work inside a running conversation.
//!
//! The opening holds one tool with a line for each kind. The text of a kind
//! arrives as that tool's result, so instructions and tool definitions keep
//! their bytes however often the subject changes. Nothing is classified ahead
//! of an answer, and every other tool works with or without a kind open.
use crate::actions::{Local, gone};
use crate::evidence;
use psys_outlets::BoxFuture;
use psys_outlets::outlets::{Cx, Instructing, OpeningIn, Plug, PlugError};
use psys_record::Begun;
use psys_record::Entries;
use psys_record::tools::{
    Effect, Gone, Identity, Launched, Pending, Release, Reopened, Running, Stopped, Survivors,
    Tools,
};
use psys_types::{
    ActResult, Block, Call, Entry, How, Instructions, Item, Json, Opening, RunId, SessionKey,
    SourceRef, Stop, Tool,
};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;

/// The tool that opens a kind of work. It reads the host's own text.
pub const OPEN: &str = "use_kit";
const DELEGATE: &str = "delegate";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    kit: String,
}

fn asked(args: &str) -> Option<String> {
    serde_json::from_str::<Arguments>(args)
        .ok()
        .map(|args| args.kit)
}

/// Add the table of contents to a new session's opening. `delegates` names the
/// kinds that a child can have as its own. Leave an opening alone when there is
/// nothing to choose, and never call this for a saved session.
pub fn offer(opening: &mut Opening, contents: &str, kinds: &[&str], delegates: &[&str]) {
    if kinds.is_empty() {
        return;
    }
    opening.grant.tools.push(OPEN.into());
    opening.tools.push(Tool {
        name: OPEN.into(),
        about: format!(
            "Get short guidance as a task of one of these kinds begins. Ordinary talk needs none, \
             and no tool depends on it.\n{contents}"
        ),
        schema: Json(
            json!({"type":"object","additionalProperties":false,"required":["kit"],
                "properties":{"kit":{"type":"string","enum":kinds}}})
            .to_string(),
        ),
    });
    if delegates.is_empty() {
        return;
    }
    if let Some(tool) = opening.tools.iter_mut().find(|t| t.name == DELEGATE)
        && let Ok(mut schema) = serde_json::from_str::<serde_json::Value>(&tool.schema.0)
    {
        schema["properties"]["kit"] = json!({"type":"string","enum":delegates,
            "description":"The kind of work. Give a large or long task of that kind to a child, which then has the whole kit."});
        tool.schema = Json(schema.to_string());
    }
}

/// Serve [`OPEN`] beside the session's other tools.
#[must_use]
pub fn wrap(tools: Arc<dyn Tools>, guidance: BTreeMap<String, String>) -> Arc<dyn Tools> {
    Arc::new(ContextTools { tools, guidance })
}

struct ContextTools {
    tools: Arc<dyn Tools>,
    guidance: BTreeMap<String, String>,
}

impl ContextTools {
    fn answer(&self, call: &Call) -> ActResult {
        match asked(&call.args).and_then(|kit| self.guidance.get(&kit)) {
            Some(text) => ActResult::Completed(text.clone()),
            None => {
                let known: Vec<_> = self.guidance.keys().map(String::as_str).collect();
                ActResult::Failed(format!(
                    "No such kit. Go on without one, or use {}.",
                    known.join(", ")
                ))
            }
        }
    }
}

impl Tools for ContextTools {
    fn prerequisites(&self, begun: &Begun) -> Option<Vec<u64>> {
        if begun.call().tool == OPEN {
            return Some(Vec::new());
        }
        self.tools.prerequisites(begun)
    }

    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        if begun.call().tool != OPEN {
            return self.tools.launch(begun);
        }
        let result = self.answer(begun.call());
        Box::pin(async move {
            let local = Local::reserve()?;
            let act = begun.call().act;
            Ok(Box::new(Ready {
                expected: Launched {
                    run: begun.run(),
                    act: act.id,
                    revision: act.rev,
                    identity: local.identity(),
                },
                _local: local,
                result,
            }) as Box<dyn Pending>)
        })
    }

    fn reopen<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Reopened> {
        if identity.pid != 0 {
            return self.tools.reopen(identity);
        }
        Box::pin(async move { gone(identity) })
    }

    fn survivors<'a>(&'a self, identity: &'a Identity) -> BoxFuture<'a, Survivors> {
        if identity.pid != 0 {
            return self.tools.survivors(identity);
        }
        Box::pin(async move { matches!(gone(identity), Reopened::Gone).then(Vec::new) })
    }

    fn check<'a>(&'a self, act: Gone<'a>) -> BoxFuture<'a, Effect> {
        self.tools.check(act)
    }
}

struct Ready {
    expected: Launched,
    _local: Local,
    result: ActResult,
}

impl Pending for Ready {
    fn identity(&self) -> Identity {
        self.expected.identity.clone()
    }

    fn release(self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
        if permit.receipt() != &self.expected {
            return None;
        }
        Some(self)
    }
}

impl Running for Ready {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        let result = self.result.clone();
        Box::pin(async move { result })
    }

    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        Box::pin(async {
            Stopped {
                gone: true,
                text: String::new(),
            }
        })
    }
}

/// The text of an agent's only kind of work. It belongs in the opening, where
/// it needs neither a table of contents nor a call.
pub struct Fixed(pub String);

impl Plug<Instructing> for Fixed {
    fn name(&self) -> &str {
        "kit"
    }

    fn at<'a>(
        &'a self,
        _: &'a OpeningIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Instructions, PlugError>> {
        Box::pin(async {
            Ok(Instructions {
                fixed: format!("\n\n{}", self.0),
                ..Instructions::default()
            })
        })
    }
}

/// A line the person wrote, with the source that a withdrawal removes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Said {
    pub source: SourceRef,
    pub text: String,
}

/// One recorded change of context. An engine that learns habits reads these in
/// the background, for example to notice "that was no coding task", and can offer
/// what it learned as a note on a later turn. Reading holds nothing up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Switch {
    pub run: RunId,
    /// The answer that asked for the kit.
    pub seq: u64,
    pub kit: String,
    /// What the person had said last.
    pub before: Option<Said>,
    /// What the person said next. A correction stands here.
    pub after: Option<Said>,
}

/// Whether the first result of this call brought the kit's text.
fn opened(after: &[Item], run: RunId, call: &str) -> bool {
    let result = after.iter().find_map(|item| match &item.event {
        Entry::ToolResult { id, how, .. } if item.run == run && id == call => Some(*how),
        _ => None,
    });
    result == Some(How::Done)
}

/// Every change of context in one conversation, in order. A withdrawn line is
/// left out and no other line takes its place.
#[must_use]
pub fn switches(entries: &Entries, key: &SessionKey) -> Vec<Switch> {
    let said = |item: Option<&Item>| {
        let item = item.filter(|item| !entries.withdrawn.contains(&item.seq))?;
        let Entry::Words(words) = &item.event else {
            return None;
        };
        Some(Said {
            source: evidence::source(key, item, &entries.origins),
            text: words.text.clone(),
        })
    };
    let words = |item: &&Item| matches!(item.event, Entry::Words(_));
    let mut found = Vec::new();
    for (at, item) in entries.items.iter().enumerate() {
        let Entry::Answer { answer, .. } = &item.event else {
            continue;
        };
        if answer.end != Some(Stop::Calls) || entries.withdrawn.contains(&item.seq) {
            continue;
        }
        for block in &answer.blocks {
            let Block::Call { id, tool, args, .. } = block else {
                continue;
            };
            if tool == OPEN
                && opened(&entries.items[at..], item.run, id)
                && let Some(kit) = asked(&args.0)
            {
                found.push(Switch {
                    run: item.run,
                    seq: item.seq,
                    kit,
                    before: said(entries.items[..at].iter().rfind(words)),
                    after: said(entries.items[at..].iter().find(words)),
                });
            }
        }
    }
    found
}
