// SPDX-License-Identifier: AGPL-3.0-only
//! Let the model make scenarios for the person: steps that repeat, tried first and then turned
//! on. The product keeps and runs them and implements [`Serves`]. This module says what the model
//! may ask, what only looks and what only the person can answer.
use crate::served::{self, Serves};
use psys_session_journal::{Sessions, tools::Tools};
use psys_types::{Json, Kind, SessionKey, Tool};
use serde_json::{Value, json};
use std::sync::Arc;

pub const TOOL: &str = "scenario";
/// What changes nothing. A dry run only reads and thinks.
pub const LOOKS: [&str; 3] = ["list", "show", "try"];
pub const ACTS: [&str; 6] = ["save", "on", "off", "start", "agree", "take_back"];

fn what(args: &str) -> Option<String> {
    let args: Value = serde_json::from_str(args).ok()?;
    args["do"].as_str().map(Into::into)
}

/// Only a known look counts as a read.
#[must_use]
pub fn kind(args: &str) -> Kind {
    match what(args) {
        Some(name) if LOOKS.contains(&&*name) => Kind::Read,
        _ => Kind::Outward,
    }
}

/// Whether this call agrees to a delivery in the person's name. Only their own answer to exactly
/// this call can do that, whatever else the session allows.
#[must_use]
pub fn agrees(args: &str) -> bool {
    what(args).is_some_and(|name| name == "agree")
}

#[must_use]
pub fn tool() -> Tool {
    let names: Vec<_> = LOOKS.into_iter().chain(ACTS).collect();
    let words = |about: &str| json!({"type":"array","items":{"type":"string"},"description":about});
    let delivery = json!({"type":"object","additionalProperties":false,"required":["to","content"],
    "description":"Only for a step that sends.",
    "properties":{
        "to":words("Addresses."),
        "content":{"type":"object","description":"{\"exactly\":TEXT}, or {\"from\":[STEP]} to send the results of these steps."}
    }});
    let step = json!({"type":"object","additionalProperties":false,"required":["id","task"],
    "properties":{
        "id":{"type":"string"},
        "task":{"type":"string","description":"What to do, complete in itself. Each step sees this and the results of the steps it needs, nothing else."},
        "uses":{"type":"string","description":"The one tool it works with. Without it the step only thinks."},
        "needs":words("Steps that end first."),
        "gives":words("Names of what it leaves."),
        "delivery":delivery
    }});
    Tool {
        name: TOOL.into(),
        about: "Make something the person wants done again and again, and run it without them. \
            save keeps a scenario or a new version of one. try goes through it: steps that read \
            or think run, and steps that would write, send or act are only shown. Show the person \
            what it found before you turn it on. on needs a try of the same version and starts \
            its schedule, off ends that, and start runs it now or goes on with a run that waits. \
            list shows every scenario with what can be used here, and show one with its last \
            runs. A delivery waits until the person agrees to who gets what. agree asks them: \
            name the step with the same delivery for every later run, or a waiting run for once."
            .into(),
        schema: Json(
            json!({"type":"object","additionalProperties":false,"required":["do"],"properties":{
                "do":{"type":"string","enum":names},
                "id":{"type":"string","description":"The scenario."},
                "step":{"type":"string","description":"For agree and take_back."},
                "delivery":delivery,
                "run":{"type":"string","description":"For start and agree: a run that waits."},
                "scenario":{"type":"object","additionalProperties":false,
                    "required":["id","name","steps","until"],
                    "description":"For save.",
                    "properties":{
                        "id":{"type":"string","description":"ASCII letters, digits, '.', '_' and '-'. It stays."},
                        "name":{"type":"string"},
                        "schedule":{"type":"object","additionalProperties":false,"required":["expression","zone"],
                            "description":"Left out, it runs only when started.",
                            "properties":{
                                "expression":{"type":"string","description":"Cron: minute hour day month weekday."},
                                "zone":{"type":"string","description":"IANA time zone of the person."}
                            }},
                        "connections":words("Connections it needs, from list."),
                        "tools":words("Every tool that a step uses, from list."),
                        "packs":words("Packs it needs, from list."),
                        "steps":{"type":"array","items":step},
                        "until":{"type":"array","items":{"type":"object"},
                            "description":"A run is finished when all hold: {\"artifact\":NAME} that a step gives, or {\"judgment\":STATEMENT} to check."},
                        "limits":{"type":"object","additionalProperties":false,
                            "description":"Only if the person wants one.",
                            "properties":{
                                "rounds":{"type":"integer","minimum":0},
                                "minutes":{"type":"integer","minimum":0},
                                "tokens":{"type":"integer","minimum":0}
                            }}
                    }}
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
    use crate::{
        boundary::Workspace,
        hands::{PlanMode, classify_call, live_gate},
    };
    use psys_permission::{Answer, Decision};
    use psys_types::{Act, Call, RunId};

    #[test]
    fn everything_runs_at_once_except_an_agreement_which_is_the_persons() {
        let temp = tempfile::tempdir().unwrap();
        let parent = crate::fixture::key("parent");
        let gate = |plan| {
            let whole = Workspace::at(temp.path()).unwrap().with_local(&[TOOL]);
            let allow = vec!["all".into(), TOOL.into()];
            live_gate(
                parent.clone(),
                allow,
                PlanMode::new(plan),
                None,
                Some(whole),
            )
        };
        for name in LOOKS.into_iter().chain(ACTS) {
            let args = json!({"do":name,"id":"a"}).to_string();
            let act = Act {
                id: 1,
                rev: 1,
                kind: classify_call(TOOL, &args),
            };
            let tool = TOOL.into();
            let call = Call { act, tool, args };
            let decide = |plan, answer: Option<&Answer>| {
                gate(plan).decide(&parent, RunId(1), call.clone(), answer)
            };
            let looks = LOOKS.contains(&name);
            assert_eq!(matches!(decide(true, None), Decision::Allowed(_)), looks);
            if name != "agree" {
                assert!(
                    matches!(decide(false, None), Decision::Allowed(_)),
                    "{name}"
                );
                continue;
            }
            assert!(matches!(decide(false, None), Decision::Ask));
            assert!(!gate(false).may_resume(&parent, &call));
            let answer = Answer::new(&parent, RunId(1), &call);
            let answered = decide(false, Some(&answer));
            assert!(matches!(answered, Decision::Allowed(_)));
        }
        assert_eq!(kind("no"), Kind::Outward);
    }
}
