// SPDX-License-Identifier: AGPL-3.0-only
//! Let the model look after the person's provider sign-ins.
//!
//! Looking runs at once. Every change is an outward act that needs the person's
//! answer to that exact call, whatever else the session allows. The product
//! implements [`SignIns`] and keeps every credential to itself: the arguments
//! have no place for one, and only the product's own words come back.
use crate::{
    actions::{Local, gone},
    evidence,
};
use psys_outlets::BoxFuture;
use psys_session_journal::{
    Begun, Sessions,
    tools::{
        Effect, Gone, Identity, Launched, Pending, Release, Reopened, Running, Stopped, Survivors,
        Tools,
    },
};
use psys_types::{Act, ActResult, Json, Kind, SessionKey, Tool};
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

/// Only a change needs the person. Arguments that cannot be read do nothing.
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
            sign-in. The other actions ask the person first, so use them only on request. login \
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
    Arc::new(AuthTools {
        tools,
        sessions,
        key,
        sign_ins,
    })
}

struct AuthTools {
    tools: Arc<dyn Tools>,
    sessions: Sessions,
    key: SessionKey,
    sign_ins: Arc<dyn SignIns>,
}

impl AuthTools {
    /// What a launch without a process was asked to do, if it was this tool.
    fn recorded(&self, act: &Gone<'_>) -> Option<Request> {
        let receipt = act.receipt();
        let id = Act {
            id: receipt.act,
            rev: receipt.revision,
            kind: Kind::Outward,
        };
        let entries = self.sessions.current(&self.key).ok()?;
        let (_, tool, args) = evidence::proposal(&entries.items, receipt.run, &id)?;
        (tool == TOOL).then(|| parse(args).ok()).flatten()
    }
}

impl Tools for AuthTools {
    fn prerequisites(&self, begun: &Begun) -> Option<Vec<u64>> {
        if begun.call().tool == TOOL {
            return Some(Vec::new());
        }
        self.tools.prerequisites(begun)
    }

    fn launch(&self, begun: Begun) -> BoxFuture<'_, Result<Box<dyn Pending>, String>> {
        if begun.call().tool != TOOL {
            return self.tools.launch(begun);
        }
        Box::pin(async move {
            let call = begun.call();
            if begun.session() != &self.key || call.act.kind != kind(&call.args) {
                return Err("invalid sign-in authorization".into());
            }
            let request = parse(&call.args)?;
            let sign_ins = self.sign_ins.clone();
            let local = Local::reserve()?;
            Ok(Box::new(Waiting {
                expected: Launched {
                    run: begun.run(),
                    act: call.act.id,
                    revision: call.act.rev,
                    identity: local.identity(),
                },
                work: Work {
                    _local: local,
                    // Nothing runs before the release polls it.
                    result: Some(Box::pin(async move {
                        match sign_ins.act(&request).await {
                            Ok(text) => ActResult::Completed(text),
                            Err(cause) => ActResult::Failed(cause),
                        }
                    })),
                },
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
        if act.receipt().identity.pid != 0 || act.session() != &self.key {
            return self.tools.check(act);
        }
        match self.recorded(&act) {
            Some(request) => Box::pin(async move { self.sign_ins.effect(&request).await }),
            None => self.tools.check(act),
        }
    }
}

struct Waiting {
    expected: Launched,
    work: Work,
}

impl Pending for Waiting {
    fn identity(&self) -> Identity {
        self.expected.identity.clone()
    }

    fn release(self: Box<Self>, permit: Release<'_>) -> Option<Box<dyn Running>> {
        (permit.receipt() == &self.expected).then(|| Box::new(self.work) as Box<dyn Running>)
    }
}

struct Work {
    _local: Local,
    result: Option<BoxFuture<'static, ActResult>>,
}

impl Running for Work {
    fn finish(&mut self) -> BoxFuture<'_, ActResult> {
        Box::pin(async move {
            // A cancelled wait keeps the work for the next one, or for a stop.
            let Some(result) = &mut self.result else {
                return ActResult::Unknown;
            };
            let result = result.await;
            self.result = None;
            result
        })
    }

    fn stop(self: Box<Self>) -> BoxFuture<'static, Stopped> {
        drop(self);
        Box::pin(async {
            Stopped {
                gone: true,
                text: String::new(),
            }
        })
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
    use psys_types::{Call, RunId};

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
    fn looking_is_free_and_every_change_needs_an_answer_to_that_call() {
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
                    assert!(matches!(decide(None), Decision::Ask), "{args} {allow:?}");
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
