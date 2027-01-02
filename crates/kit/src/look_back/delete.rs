// SPDX-License-Identifier: AGPL-3.0-only
//! Let the model delete messages when the conversation asks for it. It finds them
//! by their words, in any conversation of this person, and names what goes. The
//! text leaves every copy for good, and the order of what happened stays.
use super::{Phrase, View, around};
use crate::evidence;
use psys_outlets::BoxFuture;
use psys_session_journal::{Sessions, tools::Tools, visible};
use psys_types::{ActResult, Entry, Json, SessionKey, SourceRef, Tool};
use serde::Deserialize;
use serde_json::json;
use std::{collections::BTreeMap, sync::Arc};

/// The tool's name.
pub const DELETE_MESSAGES: &str = "delete_messages";
const MATCHES: usize = 20;
const ITEMS: usize = 200;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    #[serde(default)]
    find: Option<String>,
    #[serde(default)]
    offset: Option<usize>,
    #[serde(default)]
    delete: Vec<Place>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Place {
    #[serde(default)]
    session: Option<String>,
    seq: u64,
}

/// Add it to a new session's opening and grant only. A saved session keeps
/// the tools it opened with.
#[must_use]
pub fn tool() -> Tool {
    Tool {
        name: DELETE_MESSAGES.into(),
        about: "Delete messages and tool results for good when the person asks you to forget or \
            remove something they said. First call it with find to see every message with a word \
            or phrase, in this and earlier conversations. Then call it with delete and the session \
            and seq of each one that belongs to the request. Judge by meaning and leave the rest. \
            Tell the person what you deleted, and do not claim more than that."
            .into(),
        schema: Json(
            json!({"type":"object","additionalProperties":false,"properties":{
                "find":{"type":"string","minLength":1,"maxLength":super::QUERY,
                    "description":"A word or phrase as it stood there. Leave out delete."},
                "offset":{"type":"integer","minimum":0,"description":"With find, the matches to skip."},
                "delete":{"type":"array","maxItems":ITEMS,"description":"What to delete.",
                    "items":{"type":"object","additionalProperties":false,"required":["seq"],"properties":{
                        "session":{"type":"string","description":"As find named it. Leave it out for this conversation."},
                        "seq":{"type":"integer","minimum":1}}}}
            }})
            .to_string(),
        ),
    }
}

/// Brings what a product keeps from these conversations, such as a memory and its
/// search index, up to date with them. It gets every deleted line at its new revision.
/// `false` means that it could not be done now.
pub type Refresh = Arc<dyn Fn(Vec<SourceRef>) -> BoxFuture<'static, bool> + Send + Sync>;

/// Serve [`DELETE_MESSAGES`] beside the session's other tools. A memory or
/// index that keeps something of the lines has to follow before the tool reports
/// success, so `refresh` runs after every deletion. Without one there is neither.
#[must_use]
pub fn wrap(
    tools: Arc<dyn Tools>,
    sessions: Sessions,
    key: SessionKey,
    refresh: Option<Refresh>,
) -> Arc<dyn Tools> {
    crate::actions::answered_later_in(tools, DELETE_MESSAGES, move |session, call| {
        // A product can hand the same tools to another session by mistake.
        let asked = match *session == key {
            true => serde_json::from_str::<Arguments>(&call.args)
                .map_err(|error| format!("invalid {DELETE_MESSAGES} arguments: {error}")),
            false => Err("This session has no record to delete from.".into()),
        };
        let result = asked.and_then(|asked| answer(&sessions, &key, &asked));
        let refresh = refresh.clone();
        Box::pin(async move {
            match result {
                Ok(Answer::Found(result)) => result,
                Ok(Answer::Deleted(mut text, lines)) => {
                    if let Some(refresh) = refresh
                        && !refresh(lines).await
                    {
                        text.push_str(
                            "\nMemory could not follow now. It can still hold what it kept from the \
                             deleted text. Delete the same messages again to finish it.",
                        );
                    }
                    ActResult::Completed(text)
                }
                Err(why) => ActResult::Failed(why),
            }
        })
    })
}

enum Answer {
    Found(ActResult),
    /// At least one line is gone.
    Deleted(String, Vec<SourceRef>),
}

fn answer(sessions: &Sessions, key: &SessionKey, asked: &Arguments) -> Result<Answer, String> {
    let phrase = asked.find.as_deref().map(str::trim).unwrap_or_default();
    match (phrase, asked.delete.as_slice()) {
        ("", []) => Err("Give either find or delete.".into()),
        ("", places) => delete(sessions, key, places),
        (phrase, []) if phrase.len() <= super::QUERY * 4 => {
            find(sessions, key, phrase, asked.offset.unwrap_or(0)).map(Answer::Found)
        }
        (_, []) => Err("The phrase is too long. Use a short one.".into()),
        _ => Err("Give find or delete, not both.".into()),
    }
}

fn find(
    sessions: &Sessions,
    key: &SessionKey,
    phrase: &str,
    skip: usize,
) -> Result<ActResult, String> {
    let wanted = Phrase::new(phrase);
    let mut keys = sessions
        .keys(&key.owner)
        .map_err(|_| "The conversations cannot be read now.")?;
    // This conversation first, then the others by name.
    keys.sort_by_key(|other| other != key);
    let (mut text, mut from) = (String::new(), Vec::new());
    let (mut found, mut unread) = (0_usize, 0_usize);
    for other in &keys {
        let Ok(entries) = sessions.current(other) else {
            unread += 1;
            continue;
        };
        let view = View::new(entries, other);
        let record = view.record();
        for item in record.all.iter().rev() {
            let Some(at) = wanted.find(&item.text, 0) else {
                continue;
            };
            found += 1;
            if found <= skip || found > skip + MATCHES {
                continue;
            }
            let place = match other == key {
                true => "this conversation".into(),
                false => format!("session {}", json!(other.name)),
            };
            text.push_str(&format!(
                "[{place} | seq {} | {}]\n{}\n\n",
                item.item.seq,
                item.label(),
                &item.text[around(&item.text, &at)]
            ));
            from.extend(record.sources(item));
        }
    }
    if text.is_empty() {
        text = "No message has these words. Try one distinctive word.\n\n".into();
    }
    if found > skip + MATCHES {
        text.push_str(&format!(
            "{found} matches in all. Continue with offset {}.\n",
            skip + MATCHES
        ));
    }
    if unread > 0 {
        text.push_str(&format!("{unread} conversations could not be read.\n"));
    }
    let text = text.trim_end().to_owned();
    Ok(match from.is_empty() {
        true => ActResult::Completed(text),
        // Deleting one of them takes this copy along.
        false => ActResult::Quoted {
            text,
            from,
            files: vec![],
        },
    })
}

fn delete(sessions: &Sessions, key: &SessionKey, places: &[Place]) -> Result<Answer, String> {
    if places.len() > ITEMS {
        return Err(format!("Delete at most {ITEMS} messages in one call."));
    }
    let mut wanted = BTreeMap::<&str, Vec<u64>>::new();
    for place in places {
        let name = place.session.as_deref().unwrap_or(&key.name);
        wanted.entry(name).or_default().push(place.seq);
    }
    let (mut done, mut failed, mut lines) = (Vec::new(), Vec::new(), Vec::new());
    for (name, seqs) in wanted {
        let holder = SessionKey {
            owner: key.owner.clone(),
            name: name.into(),
        };
        let parts = parts(sessions, &holder, &seqs);
        let gone = sessions.clear(&holder, &seqs).unwrap_or_default();
        lines.extend(sources(sessions, &holder, &gone, &parts));
        let place = |seq: u64| match name == key.name {
            true => format!("seq {seq}"),
            false => format!("seq {seq} of session {}", json!(name)),
        };
        for seq in seqs {
            match gone.contains(&seq) {
                true => done.push(place(seq)),
                false => failed.push(place(seq)),
            }
        }
    }
    let mut text = String::new();
    if !done.is_empty() {
        text = format!(
            "Deleted the text and files of {} for good, with every copy in a fork, a search result or a recalled note. A summary or \
             impression that was written from them in other words can remain, and so can an old backup.",
            done.join(", ")
        );
    }
    if failed.is_empty() {
        return Ok(Answer::Deleted(text, lines));
    }
    let failed = format!(
        "Not deleted: {}. There is no such message, or its conversation cannot be changed now.",
        failed.join(", ")
    );
    match text.is_empty() {
        true => Err(failed),
        false => Ok(Answer::Deleted(format!("{text}\n{failed}"), lines)),
    }
}

/// How many parts an answer has for an engine. Deletion can leave fewer of them.
fn parts(sessions: &Sessions, holder: &SessionKey, seqs: &[u64]) -> BTreeMap<u64, usize> {
    let items = sessions.entries(holder).map_or(vec![], |all| all.items);
    let answers = items.into_iter().filter_map(|item| match item.event {
        Entry::Answer { mut answer, .. } if seqs.contains(&item.seq) => {
            visible(&mut answer);
            Some((item.seq, answer.blocks.len()))
        }
        _ => None,
    });
    answers.collect()
}

/// The lines that an engine reads at these places, as they stand now.
fn sources(
    sessions: &Sessions,
    holder: &SessionKey,
    seqs: &[u64],
    parts: &BTreeMap<u64, usize>,
) -> Vec<SourceRef> {
    let Ok(entries) = sessions.entries(holder) else {
        return vec![];
    };
    let items = entries.items.iter().filter(|item| seqs.contains(&item.seq));
    let lines = items.flat_map(|item| {
        let first = evidence::source(holder, item, &entries.origins);
        let entry = first.id.strip_suffix('0').unwrap_or_default().to_owned();
        (0..parts.get(&item.seq).copied().unwrap_or(1).max(1)).map(move |part| SourceRef {
            id: format!("{entry}{part}"),
            revision: first.revision,
        })
    });
    lines.collect()
}
