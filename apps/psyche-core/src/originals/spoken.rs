// SPDX-License-Identifier: AGPL-3.0-only
//! What the agents of this installation wrote themselves, from their conversations. A file, a
//! screen or a message that repeats it word for word is no outside source for it.
use super::written::{Into, Place, file, shell};
use psys_cognition::mind::external::{OwnWords, SourceKind, Version};
use psys_outlets::{At, BoxFuture, Owner, commit::Unsure};
use psys_session_journal::Sessions;
use psys_types::{Block, Entry, How, Item};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

/// Many versions come at once. They are checked against one reading of the conversations.
const FRESH: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Way {
    /// It put this into a file or sent it, with the call it did that with.
    Did,
    Said,
}

#[derive(Debug)]
struct Own {
    at: At,
    how: Way,
    /// Where the conversation worked.
    folder: Arc<str>,
    into: Into,
    words: String,
}

/// The words with one space between them, as facts are quoted.
fn plain(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strings(value: &Value, all: &mut String) {
    match value {
        Value::String(text) => {
            all.push_str(text);
            all.push('\n');
        }
        Value::Array(items) => items.iter().for_each(|one| strings(one, all)),
        Value::Object(fields) => fields.values().for_each(|one| strings(one, all)),
        _ => {}
    }
}

/// What a call puts somewhere, without what it only looks for or takes away.
fn put(tool: &str, args: &str) -> Option<(Into, String)> {
    if psys_tools::catalog::is_read(tool) {
        return None;
    }
    let mut args: Value = serde_json::from_str(args).ok()?;
    let mut all = String::new();
    strings(&args, &mut all);
    let into = match tool {
        "shell" => shell(args["command"].as_str().unwrap_or(&all))?,
        _ => args["path"].as_str().map_or(Into::text(all), file),
    };
    if tool == "edit" {
        without_old(&mut args);
    }
    let mut words = String::new();
    strings(&args, &mut words);
    Some((into, plain(&words)))
}

/// The text that an edit takes away was there before the agent came.
fn without_old(args: &mut Value) {
    match args {
        Value::Object(fields) => {
            fields.retain(|name, _| !name.starts_with("old"));
            fields.values_mut().for_each(without_old);
        }
        Value::Array(items) => items.iter_mut().for_each(without_old),
        _ => {}
    }
}

fn own(items: &[Item]) -> Vec<Own> {
    let ended = items.iter().filter_map(|item| match &item.event {
        Entry::ToolResult { id, how, .. } | Entry::LateTool { id, how, .. } => {
            Some(((item.run, id.as_str()), *how))
        }
        _ => None,
    });
    let ended: HashMap<_, _> = ended.collect();
    let opened = items.iter().find_map(|item| match &item.event {
        Entry::Opened(opening) => Some(opening.grant.folder.as_str()),
        _ => None,
    });
    let folder: Arc<str> = opened.unwrap_or_default().into();
    let mut all = vec![];
    for item in items {
        let Entry::Answer { answer, .. } = &item.event else {
            continue;
        };
        for block in &answer.blocks {
            match block {
                Block::Text(text) => all.push(Own {
                    at: item.at,
                    how: Way::Said,
                    folder: folder.clone(),
                    into: Into::default(),
                    words: plain(text),
                }),
                // What was not allowed put nothing anywhere, nor did a tool that failed. A command
                // may have written something before a later part of it failed.
                Block::Call { id, tool, args, .. }
                    if !match ended.get(&(item.run, id.as_str())) {
                        Some(How::Blocked) => true,
                        Some(How::Failed) => tool != "shell",
                        _ => false,
                    } =>
                {
                    all.extend(put(tool, &args.0).map(|(into, words)| Own {
                        at: item.at,
                        how: Way::Did,
                        folder: folder.clone(),
                        into,
                        words,
                    }));
                }
                _ => {}
            }
        }
    }
    all
}

/// The quotes of this version that stand in `own` from before it.
fn among(own: &[Own], version: &Version) -> HashSet<String> {
    let place = Place {
        address: &version.address,
        project: &version.workspace,
    };
    let counts = |one: &&Own| {
        one.at <= version.at
            && match version.from.kind {
                // A person who writes down what the agent said makes it theirs. Only what the
                // agent wrote into this very file stays the agent's.
                SourceKind::Document => one.how == Way::Did && one.into.holds(&one.folder, &place),
                _ => true,
            }
    };
    let before: Vec<_> = own.iter().filter(counts).collect();
    let quotes = version.facts.iter().map(|fact| &fact.quote);
    let repeated = quotes.filter(|quote| {
        let quote = plain(quote);
        before.iter().any(|one| one.words.contains(&quote))
    });
    repeated.cloned().collect()
}

type Read = Option<(Instant, At, Owner, Arc<Vec<Own>>)>;

pub(crate) struct Spoken {
    sessions: Sessions,
    /// Everybody of the product. They write into the same folders.
    agents: Vec<String>,
    last: Arc<Mutex<Read>>,
}

impl Spoken {
    pub fn new(sessions: Sessions, agents: Vec<String>) -> Self {
        Self {
            sessions,
            agents,
            last: Arc::default(),
        }
    }
}

impl OwnWords for Spoken {
    fn among<'a>(
        &'a self,
        owner: &'a Owner,
        version: &'a Version,
    ) -> BoxFuture<'a, Result<HashSet<String>, Unsure>> {
        let (sessions, last) = (self.sessions.clone(), self.last.clone());
        let (owner, version) = (owner.clone(), version.clone());
        let others = self.agents.iter().filter(|id| *id != owner.agent());
        let others = others.filter_map(|id| Owner::new(owner.product(), owner.person(), id));
        let everyone: Vec<_> = std::iter::once(owner.clone()).chain(others).collect();
        let read = move || {
            let mut last = last.lock().unwrap_or_else(PoisonError::into_inner);
            let fresh = last.as_ref().filter(|(since, until, of, _)| {
                since.elapsed() < FRESH && *until >= version.at && *of == owner
            });
            if let Some((.., own)) = fresh {
                return Ok(among(own, &version));
            }
            let (since, until) = (Instant::now(), psys_model::Clock::now(&crate::live::Wall));
            let mut all = vec![];
            let mut keys = vec![];
            for one in &everyone {
                let found = sessions.keys(one);
                keys.extend(found.map_err(|_| Unsure("cannot read the conversations".into()))?);
            }
            for key in keys {
                // A damaged conversation must not hold up the memory of everything else.
                let Ok(trace) = sessions.trace(&key) else {
                    continue;
                };
                all.extend(own(&trace.items));
            }
            let found = among(&all, &version);
            *last = Some((since, until, owner, Arc::new(all)));
            Ok(found)
        };
        Box::pin(async move {
            let read = tokio::task::spawn_blocking(read).await;
            read.map_err(|_| Unsure("cannot read the conversations".into()))?
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_cognition::mind::external::{Fact, Provenance};
    use psys_outlets::outlets::SourceRef;
    use serde_json::json;

    const MAY: &str = "The launch is in May.";

    fn version(kind: SourceKind, at: u64) -> Version {
        let source = |id: &str| SourceRef {
            id: id.into(),
            revision: 1,
        };
        Version {
            from: Provenance::person(kind),
            root: source("external/a"),
            source: source("external/a/watch/1"),
            address: "notes/plan.md".into(),
            title: "plan".into(),
            at: At(at),
            workspace: "harbor".into(),
            facts: vec![Fact {
                quote: MAY.into(),
                replaces: None,
            }],
            ended: vec![],
        }
    }

    fn did(tool: &str, args: Value) -> Vec<Own> {
        let put = put(tool, &args.to_string()).into_iter();
        put.map(|(into, words)| Own {
            at: At(5),
            how: Way::Did,
            folder: "/gone/harbor".into(),
            into,
            words,
        })
        .collect()
    }

    #[test]
    fn only_what_the_agent_wrote_into_this_file_before_is_not_the_persons() {
        let wrote = |own: &[Own], at| !among(own, &version(SourceKind::Document, at)).is_empty();
        let text = "# Plan\n\nThe launch\nis in May.";
        for (tool, args, own) in [
            (
                "write",
                json!({"path":"notes/plan.md","content":text}),
                true,
            ),
            (
                "write",
                json!({"path":"notes/other.md","content":text}),
                false,
            ),
            (
                "edit",
                json!({"path":"notes/plan.md","edits":[{"oldText":"Soon.","newText":MAY}]}),
                true,
            ),
            (
                "edit",
                json!({"path":"notes/plan.md","edits":[{"oldText":MAY,"newText":"Soon."}]}),
                false,
            ),
            (
                "shell",
                json!({"command":format!("echo '{MAY}' >> notes/plan.md")}),
                true,
            ),
            (
                "shell",
                json!({"command":format!("grep '{MAY}' notes/plan.md")}),
                false,
            ),
            ("read", json!({"path":"plan.md","pattern":MAY}), false),
            ("write", json!({"path":"myplan.md","content":text}), false),
            ("write", json!({"path":"plan.md.bak","content":text}), false),
            ("write", json!({"path":"old/plan.md","content":text}), false),
            (
                "write",
                json!({"path":"log.md","content":format!("plan.md says: {MAY}")}),
                false,
            ),
            (
                "shell",
                json!({"command":format!("grep -i '{MAY}' notes/plan.md")}),
                false,
            ),
            (
                "shell",
                json!({"command":format!("cat > notes/plan.md <<'EOF'\n# Plan\n{MAY}\nEOF")}),
                true,
            ),
        ] {
            let all = did(tool, args.clone());
            assert_eq!(wrote(&all, 9), own, "{tool} {args}");
            // The person had written it before the agent did.
            assert!(!wrote(&all, 4), "{tool} {args}");
        }
    }

    #[test]
    fn a_call_that_was_not_allowed_or_failed_wrote_nothing() {
        use psys_types::{Answer, RunId};
        let item = |seq, event| Item {
            seq,
            revision: 1,
            at: At(5),
            run: RunId(1),
            event,
        };
        let whole = json!({"path":"notes/plan.md","content":MAY});
        // Its first part is done by the time the second one fails.
        let parts = json!({"command":format!("echo '{MAY}' > notes/plan.md; false")});
        for (tool, args, how, wrote) in [
            ("write", &whole, How::Done, true),
            ("write", &whole, How::Cut, true),
            ("write", &whole, How::Unknown, true),
            ("write", &whole, How::Failed, false),
            ("write", &whole, How::Blocked, false),
            ("shell", &parts, How::Failed, true),
            ("shell", &parts, How::Blocked, false),
        ] {
            let call = Block::Call {
                item_id: None,
                id: "a".into(),
                tool: tool.into(),
                args: psys_types::Json(args.to_string()),
            };
            let items = [
                item(
                    1,
                    Entry::Answer {
                        request: 1,
                        attempt: 1,
                        answer: Answer {
                            blocks: vec![call],
                            end: None,
                            native_stop: None,
                        },
                    },
                ),
                item(
                    2,
                    Entry::ToolResult {
                        id: "a".into(),
                        text: String::new(),
                        how,
                        view: 0..0,
                        from: vec![],
                        gaps: vec![],
                        repeats: vec![],
                        files: vec![],
                    },
                ),
            ];
            let found = among(&own(&items), &version(SourceKind::Document, 9));
            assert_eq!(!found.is_empty(), wrote, "{tool} {how:?}");
        }
    }

    /// Mara looks at what Reed wrote in a conversation of their own.
    #[tokio::test]
    async fn what_another_agent_of_the_product_wrote_is_not_the_persons_either() {
        use psys_types::{Answer, RunId, SessionKey};
        let dir = tempfile::tempdir().unwrap();
        let sessions = Sessions::at(dir.path());
        let of = |agent: &str| Owner::new("harbor", "local", agent).unwrap();
        let key = SessionKey {
            owner: of("reed"),
            name: "talk".into(),
        };
        let file = sessions.create(&key).unwrap();
        let gate = crate::hands::gate();
        let session = psys_session_journal::Session::open(key.clone(), RunId(1), &gate, file);
        let mut session = session.await.unwrap();
        let args = json!({"path":"notes/plan.md","content":MAY}).to_string();
        let call = Block::Call {
            item_id: None,
            id: "a".into(),
            tool: "write".into(),
            args: psys_types::Json(args),
        };
        let answer = Entry::Answer {
            request: 1,
            attempt: 1,
            answer: Answer {
                blocks: vec![call],
                end: None,
                native_stop: None,
            },
        };
        let Entry::Opened(mut opening) = crate::live::talks::opening(&key) else {
            unreachable!()
        };
        opening.grant.folder = "/gone/harbor".into();
        let lines = vec![Entry::Opened(opening), answer];
        session.record_batch(lines).await.unwrap();
        let version = version(SourceKind::Document, u64::MAX);
        for (agents, known) in [(vec![], false), (vec!["mara".into(), "reed".into()], true)] {
            let spoken = Spoken::new(sessions.clone(), agents);
            let found = OwnWords::among(&spoken, &of("mara"), &version)
                .await
                .unwrap();
            assert_eq!(found.contains(MAY), known);
        }
    }

    #[test]
    fn a_screen_or_a_message_that_repeats_the_agent_brings_nothing_from_outside() {
        let said = [Own {
            at: At(5),
            how: Way::Said,
            folder: "".into(),
            into: Into::default(),
            words: plain("I think so. The launch is in May."),
        }];
        let own = |kind, at| !among(&said, &version(kind, at)).is_empty();
        assert!(own(SourceKind::Screen, 9) && own(SourceKind::Message, 9));
        assert!(!own(SourceKind::Screen, 4) && !own(SourceKind::Message, 4));
        // A person who writes down what the agent said has made it their own.
        assert!(!own(SourceKind::Document, 9));
    }
}
