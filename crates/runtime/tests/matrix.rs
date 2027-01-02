// SPDX-License-Identifier: AGPL-3.0-only
//! Each engine and the core have their own run. A shared conversation would
//! legitimately change when a plug adds text, so compare independent requests.
mod common;

use psys_outlets::{
    BoxFuture, Cancel, Json, Owner,
    model::*,
    outlets::*,
    plug_test,
    run::{Host, Lane, Limits, Private, PrivateEnd, Shape, Urgency},
};
use psys_runtime::host::{
    dispatch::{Dispatcher, Failure, Reason},
    private::PrivateHost,
};
use serde_json::json;
use std::sync::{Arc, Mutex};

const PIERIA: u8 = 1;
const MOIRAI: u8 = 2;
const CRADLE: u8 = 4;

fn owner() -> Owner {
    Owner::new("demo", "reader", "guide").unwrap()
}

fn opening() -> OpeningIn {
    OpeningIn {
        owner: owner(),
        session: "desk".into(),
    }
}

fn heard() -> HeardIn {
    HeardIn {
        owner: owner(),
        session: "desk".into(),
        words: "map".into(),
    }
}

fn note(text: String, source: &str, seen: Seen) -> Note {
    Note {
        text,
        from: vec![SourceRef {
            id: source.into(),
            revision: 2,
        }],
        seen,
    }
}

struct Pieria;
impl Plug<Instructing> for Pieria {
    fn name(&self) -> &str {
        "pieria"
    }
    fn at<'a>(
        &'a self,
        input: &'a OpeningIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Instructions, PlugError>> {
        Box::pin(async {
            Ok(Instructions {
                fixed: format!("Role: {}", input.owner.agent()),
                session: format!("Workspace: {}", input.session),
            })
        })
    }
}

struct Moirai;
impl Plug<Heard> for Moirai {
    fn name(&self) -> &str {
        "moirai"
    }
    fn at<'a>(
        &'a self,
        input: &'a HeardIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async {
            Ok(vec![note(
                format!("Recall {}", input.words),
                "memory",
                Seen::ModelOnly,
            )])
        })
    }
}

struct Cradle;
impl Plug<Opening> for Cradle {
    fn name(&self) -> &str {
        "cradle"
    }
    fn at<'a>(
        &'a self,
        input: &'a OpeningIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async {
            Ok(vec![note(
                format!("Welcome to {}", input.session),
                "world",
                Seen::Everyone,
            )])
        })
    }
}

#[test]
fn three_scripted_engines_pass_the_public_test() {
    let sound = Vec::<&str>::new();
    let pieria = || Box::new(Pieria) as Box<dyn Plug<Instructing>>;
    let role = Instructions {
        fixed: "Role: guide".into(),
        session: "Workspace: desk".into(),
    };
    assert_eq!(plug_test::broken((pieria, opening, role)), sound);
    let moirai = || Box::new(Moirai) as Box<dyn Plug<Heard>>;
    let recall = vec![note("Recall map".into(), "memory", Seen::ModelOnly)];
    assert_eq!(plug_test::broken((moirai, heard, recall)), sound);
    let cradle = || Box::new(Cradle) as Box<dyn Plug<Opening>>;
    let welcome = vec![note("Welcome to desk".into(), "world", Seen::Everyone)];
    assert_eq!(plug_test::broken((cradle, opening, welcome)), sound);
}

struct Broken(String);
impl<O: Outlet> Plug<O> for Broken {
    fn name(&self) -> &str {
        &self.0
    }
    fn at<'a>(&'a self, _: &'a O::In, _: &'a Cx) -> BoxFuture<'a, Result<O::Out, PlugError>> {
        Box::pin(async { Err(PlugError("offline".into())) })
    }
}

fn assembly(mask: u8, broken: u8) -> Dispatcher {
    fn slot<O: Outlet>(
        enabled: bool,
        failed: bool,
        plug: impl Plug<O> + 'static,
    ) -> Vec<Box<dyn Plug<O>>> {
        if !enabled {
            return vec![];
        }
        if failed {
            return vec![Box::new(Broken(plug.name().into()))];
        }
        vec![Box::new(plug)]
    }
    Dispatcher::new(Plugs {
        instructing: slot(mask & PIERIA != 0, broken == PIERIA, Pieria),
        heard: slot(mask & MOIRAI != 0, broken == MOIRAI, Moirai),
        opening: slot(mask & CRADLE != 0, broken == CRADLE, Cradle),
        ..Plugs::default()
    })
    .unwrap()
}

// The scripted model records bytes at send, after the runtime built its request.
#[derive(Default)]
struct Script {
    requests: Mutex<Vec<Request>>,
    sent: Mutex<Vec<Vec<u8>>>,
}

struct Reply(std::vec::IntoIter<Piece>);

impl Answering for Reply {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

impl Model for Script {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        self.requests.lock().unwrap().push(request.clone());
        common::render(request)
    }

    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        self.sent.lock().unwrap().push(wire.bytes.clone());
        Box::pin(async {
            let input: serde_json::Value = serde_json::from_str(&common::input(wire)).unwrap();
            let answer = vec![Piece::Text(input[0].to_string()), Piece::End(Stop::Done)];
            Ok(Box::new(Reply(answer.into_iter())) as Box<dyn Answering>)
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Trace {
    contribution: String,
    request: Request,
    sent: Vec<u8>,
    result: PrivateEnd,
    usage: Vec<Usage>,
}

async fn run(host: &PrivateHost, script: &Script, label: &str, contribution: String) -> Trace {
    let task = Private {
        attempt_ms: None,
        call: None,
        thinking: None,
        max_output: None,
        owner: owner(),
        label: label.into(),
        lane: Lane(label.into()),
        model: "script".into(),
        effort: "low".into(),
        instructions: "Classify the contribution".into(),
        input: contribution.clone(),
        looks: vec![],
        files: vec![],
        shape: Shape {
            name: "label".into(),
            schema: Json(r#"{"type":"string"}"#.into()),
            tries: 1,
        },
        urgency: Urgency::Work,
        limits: Limits {
            turns: 1,
            retries: 0,
            deaths: 0,
            all_deaths: 0,
            ms: 5000,
        },
    };
    let result = host.private(task, None, &Cancel::default()).await;
    assert_eq!(
        result.end,
        PrivateEnd::Answer(Json(json!(label).to_string()))
    );
    let mut requests = script.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let request = requests.pop().unwrap();
    assert_eq!(request.lane.0, label);
    assert_eq!(request.affinity, Affinity::Lane(Lane(label.into())));
    assert!(request.tools.is_empty());
    assert!(request.shape.is_some());
    assert_eq!(
        request.messages,
        [Message {
            role: Role::User,
            blocks: vec![Block::Text(contribution.clone())],
        }]
    );
    let mut sent = script.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    Trace {
        contribution,
        request,
        sent: sent.pop().unwrap(),
        result: result.end,
        usage: result.usage,
    }
}

async fn scene(mask: u8, broken: u8) -> [Option<Trace>; 4] {
    let dispatcher = assembly(mask, broken);
    let cancel = Cancel::default();
    let (instructions, heard, opening, gate) = tokio::join!(
        dispatcher.instructing(opening(), &cancel),
        dispatcher.heard(heard(), &cancel),
        dispatcher.opening(opening(), &cancel),
        dispatcher.act_before(
            ActIn {
                owner: owner(),
                session: "desk".into(),
                tool: "write".into(),
                args: Json("{}".into()),
                outward: true,
            },
            &cancel
        ),
    );
    assert!(gate.failures.is_empty());
    assert_eq!(gate.value, Narrow::NoObjection);
    for (bit, plug, outlet, failures) in [
        (PIERIA, "pieria", Instructing::NAME, instructions.failures),
        (MOIRAI, "moirai", Heard::NAME, heard.failures),
        (CRADLE, "cradle", Opening::NAME, opening.failures),
    ] {
        if broken == bit {
            assert_eq!(
                failures,
                [Failure {
                    outlet: outlet.into(),
                    plug: plug.into(),
                    reason: Reason::Failed
                }]
            );
        } else {
            assert!(failures.is_empty());
        }
    }
    assert_eq!(instructions.value.is_none(), broken == PIERIA);
    let script = Arc::new(Script::default());
    let host = PrivateHost::new(script.clone(), 64);
    let mut traces = [None, None, None, None];
    let parts = instructions.value.unwrap_or_default();
    assert!(parts.len() <= 1);
    if let Some((name, part)) = parts.first() {
        assert_eq!(name, "pieria");
        traces[1] = Some(
            run(
                &host,
                &script,
                name,
                json!([name, part.fixed, part.session]).to_string(),
            )
            .await,
        );
    }
    for (index, label, notes) in [(2, "moirai", heard.value), (3, "cradle", opening.value)] {
        assert!(notes.len() <= 1);
        if let Some((name, note)) = notes.first() {
            assert_eq!(name, label);
            let sources: Vec<_> = note.from.iter().map(|s| (&s.id, s.revision)).collect();
            let bytes = json!([name, note.text, sources, note.seen == Seen::ModelOnly]).to_string();
            traces[index] = Some(run(&host, &script, label, bytes).await);
        }
    }
    // Run the core last to expose any state that leaked out of an earlier run.
    let core = json!(["core", format!("{:?}", gate.value)]).to_string();
    traces[0] = Some(run(&host, &script, "core", core).await);
    traces
}

#[tokio::test]
async fn eight_assemblies_and_every_single_failure_match_isolated_runs() {
    let core = scene(0, 0).await;
    let isolated = [
        scene(PIERIA, 0).await,
        scene(MOIRAI, 0).await,
        scene(CRADLE, 0).await,
    ];
    for mask in 0..8 {
        for broken in [0, PIERIA, MOIRAI, CRADLE] {
            if broken & mask != broken {
                continue;
            }
            let actual = scene(mask, broken).await;
            assert_eq!(actual[0], core[0], "core mask={mask} broken={broken}");
            for (i, bit) in [PIERIA, MOIRAI, CRADLE].into_iter().enumerate() {
                let expected = if mask & bit != 0 && broken != bit {
                    Some(isolated[i][i + 1].as_ref().unwrap())
                } else {
                    None
                };
                assert_eq!(
                    actual[i + 1].as_ref(),
                    expected,
                    "bit={bit} mask={mask} broken={broken}"
                );
            }
        }
    }
}
