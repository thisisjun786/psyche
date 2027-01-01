// SPDX-License-Identifier: AGPL-3.0-only
//! Let the model look after the person's provider sign-ins.
//!
//! Looking runs at once. Every change is an outward act, so a session that asks
//! before those needs the person's answer to that exact call. The product
//! implements [`SignIns`] and keeps every credential to itself: the arguments
//! have no place for one, and only the product's own words come back.
use crate::served::{self, Serves};
use psys_outlets::BoxFuture;
use psys_session_journal::{
    Sessions,
    tools::{Effect, Tools},
};
use psys_types::{ActResult, Json, Kind, SessionKey, Tool};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

pub const TOOL: &str = "provider_auth";
/// The longest provider name or account label.
const LONGEST: usize = 64;
const MOST: usize = 32;

/// One thing the model may ask for. Without an account it means the only one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Status,
    Login {
        provider: String,
        account: Option<String>,
    },
    Logout {
        provider: String,
        account: Option<String>,
    },
    /// Start new conversations on this account.
    Pin {
        provider: String,
        account: String,
    },
    Unpin {
        provider: String,
    },
    /// Use these accounts first, in this order.
    Order {
        provider: String,
        accounts: Vec<String>,
    },
}

/// The sign-ins of a product.
pub trait SignIns: Send + Sync {
    /// Do it and describe the result for the model. Neither text may hold a
    /// credential or a provider's reply. Dropping the future must leave no
    /// process of an unfinished sign-in running.
    fn act<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<String, String>>;

    /// Whether a request that was cut off took effect. This changes nothing.
    fn effect<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Effect>;
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Status,
    Login,
    Logout,
    Pin,
    Unpin,
    Order,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    action: Action,
    provider: Option<String>,
    account: Option<String>,
    accounts: Option<Vec<String>>,
}

/// Read a call's arguments. An error never repeats them.
///
/// # Errors
/// Says which part is missing or out of place.
pub fn parse(args: &str) -> Result<Request, &'static str> {
    let read = serde_json::from_str(args);
    let Arguments {
        action,
        provider,
        account,
        accounts,
    } = read.map_err(|_| "invalid provider_auth arguments. No key or token belongs in them")?;
    let fits = |name: &String| {
        !name.trim().is_empty()
            && name.chars().count() <= LONGEST
            && !name.contains(char::is_control)
            && !name.starts_with('-')
    };
    let mut names = provider
        .iter()
        .chain(&account)
        .chain(accounts.iter().flatten());
    if !names.all(fits) || accounts.as_ref().is_some_and(|names| names.len() > MOST) {
        return Err("provider and account must be short names");
    }
    let request = match (action, provider, account, accounts) {
        (Action::Status, None, None, None) => Request::Status,
        (Action::Login, Some(provider), account, None) => Request::Login { provider, account },
        (Action::Logout, Some(provider), account, None) => Request::Logout { provider, account },
        (Action::Pin, Some(provider), Some(account), None) => Request::Pin { provider, account },
        (Action::Unpin, Some(provider), None, None) => Request::Unpin { provider },
        (Action::Order, Some(provider), None, Some(accounts)) => {
            Request::Order { provider, accounts }
        }
        _ => {
            return Err(
                "status takes nothing else, login and logout a provider and maybe an account, pin a provider and an account, unpin a provider, order a provider and accounts",
            );
        }
    };
    Ok(request)
}

/// Only a change is an act. Arguments that cannot be read do nothing.
#[must_use]
pub fn kind(args: &str) -> Kind {
    match parse(args) {
        Ok(Request::Status) | Err(_) => Kind::Read,
        Ok(_) => Kind::Outward,
    }
}

#[must_use]
pub fn tool() -> Tool {
    let name = |about: &str| json!({"type":"string","minLength":1,"maxLength":LONGEST,"description":about});
    Tool {
        name: TOOL.into(),
        about: "Show or change which AI providers the person is signed in to. status lists every \
            sign-in. Use the other actions only when the person asks for it. login \
            starts the provider's own sign-in and may return a page and a code to pass on. Never \
            ask for a password, key or token, and never accept one in the conversation."
            .into(),
        schema: Json(
            json!({"type":"object","additionalProperties":false,"required":["action"],
                "properties":{
                    "action":{"type":"string","enum":["status","login","logout","pin","unpin","order"],
                        "description":"pin starts new conversations on one account. order sets which accounts come first, and an empty list clears it."},
                    "provider":name("A provider name from status, or key:NAME for a stored API key."),
                    "account":name("The account label. Leave it out for the only account. login adds a new label."),
                    "accounts":{"type":"array","maxItems":MOST,"items":name("An account label."),
                        "description":"Only for order."}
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
    sign_ins: Arc<dyn SignIns>,
) -> Arc<dyn Tools> {
    served::wrap(tools, sessions, key, TOOL, Arc::new(Served(sign_ins)))
}

struct Served(Arc<dyn SignIns>);

impl Serves for Served {
    fn kind(&self, args: &str) -> Kind {
        kind(args)
    }

    fn act(&self, args: &str) -> Result<BoxFuture<'static, ActResult>, String> {
        let (request, sign_ins) = (parse(args)?, self.0.clone());
        Ok(Box::pin(async move {
            match sign_ins.act(&request).await {
                Ok(text) => ActResult::Completed(text),
                Err(cause) => ActResult::Failed(cause),
            }
        }))
    }

    fn effect<'a>(&'a self, args: &str) -> Option<BoxFuture<'a, Effect>> {
        let request = parse(args).ok()?;
        Some(Box::pin(async move { self.0.effect(&request).await }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        boundary::Workspace,
        hands::{PlanMode, classify, classify_call, live_gate, worker_tool},
    };
    use psys_permission::{Answer, Decision};
    use psys_types::{Act, Call, RunId};

    const CHANGES: [&str; 6] = [
        r#"{"action":"login","provider":"chatgpt"}"#,
        r#"{"action":"login","provider":"claude","account":"work"}"#,
        r#"{"action":"logout","provider":"chatgpt","account":"default"}"#,
        r#"{"action":"pin","provider":"claude","account":"work"}"#,
        r#"{"action":"unpin","provider":"claude"}"#,
        r#"{"action":"order","provider":"claude","accounts":["b","a"]}"#,
    ];
    const LOOK: &str = r#"{"action":"status"}"#;

    fn call(args: &str) -> Call {
        Call {
            act: Act {
                id: 1,
                rev: 1,
                kind: classify_call(TOOL, args),
            },
            tool: TOOL.into(),
            args: args.into(),
        }
    }

    #[test]
    fn arguments_have_no_place_for_a_credential_and_errors_do_not_repeat_one() {
        for args in CHANGES {
            assert!(parse(args).is_ok() && kind(args) == Kind::Outward, "{args}");
        }
        assert_eq!((parse(LOOK), kind(LOOK)), (Ok(Request::Status), Kind::Read));
        let long = format!(r#"{{"action":"login","provider":"{}"}}"#, "k".repeat(65));
        for args in [
            r#"{"action":"login","provider":"openai","key":"marker"}"#,
            r#"{"action":"login","provider":"openai","token":"marker"}"#,
            r#"{"action":"status","provider":"marker"}"#,
            r#"{"action":"login"}"#,
            r#"{"action":"pin","provider":"marker"}"#,
            r#"{"action":"logout","provider":"--all"}"#,
            r#"{"action":"marker"}"#,
            "marker",
            &long,
        ] {
            let why = parse(args).unwrap_err();
            assert!(!why.contains("marker"), "{args}");
            // It can do nothing, so nobody is asked about it.
            assert_eq!(kind(args), Kind::Read);
        }
        assert_eq!(classify(TOOL), Kind::Outward);
        assert!(!worker_tool(TOOL));
        assert!(serde_json::from_str::<serde_json::Value>(&tool().schema.0).is_ok());
    }

    #[test]
    fn an_open_session_changes_sign_ins_and_one_that_asks_needs_an_answer_to_that_call() {
        let temp = tempfile::tempdir().unwrap();
        let (parent, child) = (crate::fixture::key("parent"), crate::fixture::key("child"));
        let run = RunId(1);
        for allow in [vec![], vec!["all".to_owned()], vec![TOOL.to_owned()]] {
            for whole in [false, true] {
                let gate = |plan| {
                    let workspace = whole.then(|| Workspace::at(temp.path()).unwrap());
                    let plan = PlanMode::new(plan);
                    live_gate(parent.clone(), allow.clone(), plan, None, workspace)
                };
                let (open, planning) = (gate(false), gate(true));
                for gate in [&open, &planning] {
                    let decided = gate.decide(&parent, run, call(LOOK), None);
                    assert!(matches!(decided, Decision::Allowed(_)));
                    // A child has no business with the person's accounts.
                    for args in CHANGES.into_iter().chain([LOOK]) {
                        let decided = gate.decide_child(&parent, &child, run, call(args));
                        assert!(!matches!(decided, Decision::Allowed(_)));
                    }
                }
                for args in CHANGES {
                    let call = call(args);
                    let decide = |answer| open.decide(&parent, run, call.clone(), answer);
                    let asked = matches!(decide(None), Decision::Ask);
                    assert_eq!(asked, !whole, "{args} {allow:?}");
                    assert!(!open.may_resume(&parent, &call));
                    let answer = Answer::new(&parent, run, &call);
                    assert!(matches!(decide(Some(&answer)), Decision::Allowed(_)));
                    // Not even a yes gets past planning.
                    let planned = planning.decide(&parent, run, call.clone(), Some(&answer));
                    assert!(matches!(planned, Decision::Denied));
                    // A change cannot pass as a look.
                    let mut disguised = call.clone();
                    disguised.act.kind = Kind::Read;
                    let decided = open.decide(&parent, run, disguised, None);
                    assert!(matches!(decided, Decision::Denied));
                }
            }
        }
    }
}
