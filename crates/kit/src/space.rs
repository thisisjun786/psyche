// SPDX-License-Identifier: AGPL-3.0-only
//! Let the model open spaces for the person: a watch over a folder, a review by several views, a
//! what-if, a workshop or a story. The product keeps and runs them and implements [`Serves`].
//! This module says what the model may ask and what only looks.
use crate::served::{self, Serves};
use psys_session_journal::{Sessions, tools::Tools};
use psys_types::{Json, Kind, SessionKey, Tool};
use serde_json::{Value, json};
use std::sync::Arc;

pub const TOOL: &str = "space";
/// What changes nothing.
pub const LOOKS: [&str; 2] = ["list", "show"];
pub const ACTS: [&str; 3] = ["open", "stop", "forget"];
/// What can be opened.
pub const KINDS: [&str; 5] = ["watch", "review", "what_if", "workshop", "life"];

/// Only a known look counts as a read.
#[must_use]
pub fn kind(args: &str) -> Kind {
    let args: Option<Value> = serde_json::from_str(args).ok();
    let name = args.as_ref().and_then(|args| args["do"].as_str());
    match name {
        Some(name) if LOOKS.contains(&name) => Kind::Read,
        _ => Kind::Outward,
    }
}

#[must_use]
pub fn tool() -> Tool {
    let names: Vec<_> = ACTS[..1].iter().chain(&LOOKS).chain(&ACTS[1..]).collect();
    let evidence = json!({"type":"object","additionalProperties":false,"required":["text"],
    "properties":{
        "text":{"type":"string","description":"One fact, option or finding, complete in itself. Quote it exactly if somebody wrote it."},
        "files":{"type":"array","items":{"type":"string"},"description":"Names of files that the person attached to this conversation, such as pictures to compare."}
    }});
    Tool {
        name: TOOL.into(),
        about: "Open and look after spaces that work beside this conversation, when the person \
            asks for one in their own words. You write everything it needs, and they never edit a \
            file. open takes a kind: watch follows the documents of this folder, review lets \
            several members judge a question apart from each other before they compare, what_if \
            talks through a supposition and keeps it apart from the facts, workshop drafts, \
            criticizes and revises a proposal, and life tells a story about people who live in it. \
            review, what_if and workshop need the question and at least two different pieces of \
            evidence. It starts at once, and its result comes into this conversation by itself, \
            so do not wait or look again and again. always_on is for a watch that should go on \
            with the window closed. Opening one that was stopped starts it again. stop lets a \
            space rest and keeps what it found. forget removes a space with all it found for good, \
            only if the person wants that."
            .into(),
        schema: Json(
            json!({"type":"object","additionalProperties":false,"required":["do"],"properties":{
                "do":{"type":"string","enum":names},
                "id":{"type":"string","description":"The space, from list. Leave it out to open a new one."},
                "kind":{"type":"string","enum":KINDS},
                "title":{"type":"string","description":"A few words in the person's language."},
                "question":{"type":"string","description":"What the members answer, complete in itself. They see only this and the evidence."},
                "evidence":{"type":"array","items":evidence},
                "always_on":{"type":"boolean"},
                "people":{"type":"object","description":"For life: {\"cast\":[{\"id\",\"name\",\"character\",\"voice\",\"home\"}],\"places\":[{\"id\",\"name\"}]}. Every home is the ID of a place."}
            }})
            .to_string(),
        ),
    }
}

/// Serve [`TOOL`] beside the session's other tools.
#[must_use]
pub fn wrap(
    tools: Arc<dyn Tools>,
    sessions: Sessions,
    key: SessionKey,
    serves: Arc<dyn Serves>,
) -> Arc<dyn Tools> {
    served::wrap(tools, sessions, key, TOOL, serves)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hands::classify_call;

    #[test]
    fn only_a_look_counts_as_a_read() {
        for name in LOOKS {
            let args = json!({"do":name}).to_string();
            assert_eq!(classify_call(TOOL, &args), Kind::Read);
        }
        for name in ACTS {
            let args = json!({"do":name,"id":"a"}).to_string();
            assert_eq!(classify_call(TOOL, &args), Kind::Outward);
        }
        assert_eq!(kind("no"), Kind::Outward);
        assert_eq!(kind("{}"), Kind::Outward);
    }
}
