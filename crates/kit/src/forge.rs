// SPDX-License-Identifier: AGPL-3.0-only
//! Let the model work with the repositories, issues and pull requests that this
//! installation keeps itself. The product owns the server and implements
//! [`Serves`]. This module says what the model may ask and what only looks.
use crate::served::{self, Serves};
use psys_session_journal::{Sessions, tools::Tools};
use psys_types::{Json, Kind, SessionKey, Tool};
use serde_json::{Value, json};
use std::sync::Arc;

pub const TOOL: &str = "forge";

/// What changes nothing.
pub const LOOKS: [&str; 12] = [
    "repositories",
    "branches",
    "log",
    "files",
    "read",
    "issues",
    "issue",
    "pulls",
    "pull",
    "diff",
    "versions",
    "source",
];
/// What changes a repository, an issue or a pull request.
pub const ACTS: [&str; 15] = [
    "create",
    "require",
    "write",
    "delete",
    "restore",
    "open_issue",
    "comment",
    "close",
    "reopen",
    "open_pull",
    "check",
    "review",
    "merge",
    "clone",
    "push",
];

/// Only a known look runs without permission. Anything else counts as an act.
#[must_use]
pub fn kind(args: &str) -> Kind {
    let args: Value = serde_json::from_str(args).unwrap_or_default();
    match args["do"].as_str() {
        Some(name) if LOOKS.contains(&name) => Kind::Read,
        _ => Kind::Outward,
    }
}

#[must_use]
pub fn tool() -> Tool {
    let text = |about: &str| json!({"type":"string","description":about});
    let names: Vec<_> = LOOKS.into_iter().chain(ACTS).collect();
    Tool {
        name: TOOL.into(),
        about: "Use the Git server of this computer: repositories, issues, pull requests, checks, \
            reviews and merges, without any other host. Change a program on a branch of its own: \
            clone makes a working folder, and push sends its commits back. Then open_pull, run the \
            tests, report them with check, and have the exact commit reviewed before merge. Where a \
            repository requires approval, somebody else gives it. pull says what still blocks it. Look at the state again after an answer was lost."
            .into(),
        schema: Json(
            json!({"type":"object","additionalProperties":false,"required":["do"],"properties":{
                "do":{"type":"string","enum":names},
                "repo":text("The repository, for everything but repositories, versions and source."),
                "kind":{"type":"string","enum":["code","desk","runs","inbox","research"],"description":"For create."},
                "number":{"type":"integer","description":"Of the issue or pull request."},
                "title":text("For open_issue and open_pull."),
                "body":text("For open_issue and open_pull. Say why a test was changed."),
                "text":text("The whole file for write, or the comment."),
                "branch":text("For open_pull, clone, push, write and delete."),
                "base":text("The branch a pull request goes into. The trunk if left out."),
                "closes":{"type":"array","items":{"type":"integer"},"description":"Issues that this pull request settles."},
                "commit":text("The full ID, for check, review, merge and restore."),
                "name":text("The name of the check, such as tests."),
                "passed":{"type":"boolean"},
                "detail":text("What the check found."),
                "approve":{"type":"boolean","description":"For review. false asks for changes."},
                "note":text("For review."),
                "checks":{"type":"array","items":{"type":"string"},"description":"For require: the checks a merge needs."},
                "path":text("A file of the repository. For clone and push, the working folder."),
                "expected":text("The version that read returned. Leave it out for a new file."),
                "message":text("Of the commit."),
                "at":text("A branch or full commit to look at."),
                "folder":text("Only the files below it."),
                "state":{"type":"string","enum":["open","closed","merged"]},
                "card":text("A card of the design map, for open_issue."),
                "after":{"type":"integer","description":"The last version number you know."},
                "source":text("For source: the git: name that a memory gives as its source. Opens that exact version of the document."),
                "limit":{"type":"integer"}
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
#[test]
fn only_a_known_look_is_a_read() {
    assert_eq!(kind(r#"{"do":"pull","repo":"a","number":1}"#), Kind::Read);
    for act in [r#"{"do":"merge"}"#, r#"{"do":"other"}"#, "{}", "no"] {
        assert_eq!(kind(act), Kind::Outward, "{act}");
    }
}
