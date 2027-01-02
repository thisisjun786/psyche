// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psys_outlets::{
    At, Owner,
    model::{Answering, Stop, Wire},
    wire::wire,
};
use psys_types::BudgetStop;
use std::{collections::VecDeque, sync::Mutex};

type Reply = Result<Vec<Piece>, ModelError>;

#[derive(Default)]
struct Script {
    replies: Mutex<VecDeque<Reply>>,
    requests: Mutex<Vec<Value>>,
    expired: Arc<Mutex<Vec<bool>>>,
}

struct Pieces {
    left: VecDeque<Piece>,
    cancel: Cancel,
    expired: Arc<Mutex<Vec<bool>>>,
}

impl Answering for Pieces {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async {
            match self.left.pop_front() {
                Some(piece) => Some(Ok(piece)),
                None => std::future::pending().await,
            }
        })
    }
}

impl Drop for Pieces {
    fn drop(&mut self) {
        self.expired.lock().unwrap().push(self.cancel.expired());
    }
}

impl Model for Script {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        wire(request, Format::Responses, "test")
    }
    fn send<'a>(
        &'a self,
        wire: &'a Wire,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        let body = serde_json::from_slice(&wire.bytes).unwrap();
        self.requests.lock().unwrap().push(body);
        let reply = self.replies.lock().unwrap().pop_front();
        Box::pin(async move {
            Ok(Box::new(Pieces {
                left: reply.expect("an unexpected send")?.into(),
                cancel: cancel.clone(),
                expired: self.expired.clone(),
            }) as Box<dyn Answering>)
        })
    }
}

fn judge(replies: Vec<Reply>) -> (ModelJudge, Arc<Script>) {
    let script = Arc::new(Script {
        replies: Mutex::new(replies.into()),
        ..Script::default()
    });
    let profile = CallProfile::new("writer", "low");
    (ModelJudge::new(script.clone(), profile, 512), script)
}

fn says(text: &str) -> Reply {
    let counts = Usage {
        input: Some(10),
        output: Some(2),
        ..Usage::default()
    };
    Ok(vec![
        Piece::Text(text.into()),
        Piece::Usage(counts),
        Piece::End(Stop::Done),
    ])
}

fn questions() -> Vec<JudgmentQuestion> {
    let primitives = [
        Primitive::Noul,
        Primitive::Choice {
            options: ["answer", "ask", "remain silent"].map(String::from).into(),
        },
        Primitive::Score { grades: vec![0, 1] },
    ];
    let question = |(index, primitive): (usize, Primitive)| JudgmentQuestion {
        id: 40 + index as u64,
        scope: JudgmentScope {
            owner: Owner::new("desk", "reader", "agent").unwrap(),
            visibility_scope: "private".into(),
            reference_timestamp: At(1),
            source_revision: 1,
            model_path: "writer".into(),
            deadline: At(u64::MAX),
        },
        prompt: format!("Question {index}?"),
        inputs: vec![],
        primitive,
        min_confidence: 0.7,
        depends_on: None,
    };
    primitives.into_iter().enumerate().map(question).collect()
}

const GOOD: &str = r#"{"q0":{"yes":0.9},"q1":{"choice":"ask","confidence":0.8},"q2":{"choice":1,"confidence":0.75}}"#;

#[tokio::test]
async fn one_structured_request_answers_every_question_by_its_id() {
    let (judge, script) = judge(vec![says(GOOD)]);
    let questions = questions();
    let reply = judge.send(&questions, &Cancel::default()).await;
    let answers = reply.answers.unwrap();
    assert_eq!(
        answers.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        [40, 41, 42]
    );
    for ((_, answer), question) in answers.iter().zip(&questions) {
        assert!(answer.confidence(&question.primitive).unwrap() >= 0.75);
    }
    let usage = reply.usage.unwrap();
    assert_eq!(
        (usage.tokens.input, usage.tokens.output),
        (Some(10), Some(2))
    );
    assert_eq!(usage.cost_micros, None);

    let sent = script.requests.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        (&sent[0]["model"], &sent[0]["max_output_tokens"]),
        (&json!("writer"), &json!(512))
    );
    assert_eq!(sent[0]["tools"], json!([]));
    let format = &sent[0]["text"]["format"];
    assert_eq!(
        (&format["type"], &format["strict"]),
        (&json!("json_schema"), &json!(true))
    );
    let properties = &format["schema"]["properties"];
    assert_eq!(
        properties["q1"]["properties"]["choice"]["enum"][2],
        "remain silent"
    );
    assert_eq!(
        properties["q2"]["properties"]["choice"]["enum"],
        json!([0, 1])
    );
}

#[test]
fn the_model_can_read_every_option_before_it_answers() {
    let (judge, _) = judge(vec![]);
    let request = judge.request(&questions()).unwrap();
    let input = text(&request.messages[0].blocks);
    let (_, shape) = input.split_once("Answer with one JSON object").unwrap();
    for line in [
        r#""q0": {"yes": number from 0 to 1}"#,
        r#""q1": {"choice": one of ["answer","ask","remain silent"], "confidence": number from 0 to 1}"#,
        r#""q2": {"choice": one of [0,1], "confidence": number from 0 to 1}"#,
    ] {
        assert!(shape.contains(line), "{line}: {input}");
    }
}

#[tokio::test]
async fn prose_and_bad_values_get_one_more_try_and_then_no_answer() {
    for bad in [
        "Probably yes.",
        r#"{"q0":{"yes":0.9}}"#,
        &GOOD.replace("0.9", "1.9"),
        &GOOD.replace("ask", "shout"),
        &GOOD.replace(r#""choice":1"#, r#""choice":7"#),
    ] {
        let (first, script) = judge(vec![says(bad), says(GOOD)]);
        let reply = first.send(&questions(), &Cancel::default()).await;
        assert_eq!(reply.answers.unwrap().len(), 3, "{bad}");
        // Both sends count.
        assert_eq!(reply.usage.unwrap().tokens.input, Some(20));
        let again = script.requests.lock().unwrap()[1]["input"].to_string();
        assert!(again.contains(AGAIN));
        // The unscreened answer never goes back out.
        assert!(
            !again.contains("Probably") && !again.contains("0.75"),
            "{again}"
        );

        let (never, _) = judge(vec![says(bad), says(bad)]);
        let reply = never.send(&questions(), &Cancel::default()).await;
        assert_eq!(reply.answers, Ok(vec![]), "{bad}");
    }
}

#[tokio::test(start_paused = true)]
async fn failures_keep_their_reason_and_only_passing_ones_are_retried() {
    let later = || Err(ModelError::Later { after_ms: Some(5) });
    let fatal = || Err(ModelError::Fatal("offline".into()));
    let deferred = || Err(ModelError::BudgetDeferred(BudgetStop::Tokens));
    for (replies, expected) in [
        (vec![later(), says(GOOD)], Ok(3)),
        (vec![later(), later(), says(GOOD)], Ok(3)),
        (
            vec![later(), later(), later()],
            Err(ProviderError::Transient),
        ),
        (vec![fatal()], Err(ProviderError::Transient)),
        (
            vec![deferred()],
            Err(ProviderError::BudgetDeferred(BudgetStop::Tokens)),
        ),
        (vec![Err(ModelError::TooLong)], Ok(0)),
    ] {
        let sends = replies.len();
        let (judge, script) = judge(replies);
        let reply = judge.send(&questions(), &Cancel::default()).await;
        assert_eq!(reply.answers.map(|a| a.len()), expected);
        assert_eq!(script.requests.lock().unwrap().len(), sends);
    }
}

#[tokio::test]
async fn a_complete_answer_is_read_inside_other_text() {
    let other = GOOD.replace("0.9", "0.1");
    for text in [
        format!("```json\n{GOOD}\n```"),
        format!("The {{person}} asked for it.\n\n{GOOD}\nThat is my answer."),
        format!("{GOOD}\n{GOOD}"),
        format!("{{\"note\":1}} {GOOD}"),
    ] {
        let (judge, script) = judge(vec![says(&text)]);
        let reply = judge.send(&questions(), &Cancel::default()).await;
        assert_eq!(reply.answers.unwrap().len(), 3, "{text}");
        assert_eq!(script.requests.lock().unwrap().len(), 1);
    }
    // Two answers that disagree, or one that is cut off, are no answer.
    for text in [format!("{GOOD}\n{other}"), GOOD[..GOOD.len() - 1].into()] {
        let (judge, script) = judge(vec![says(&text), says(GOOD)]);
        let reply = judge.send(&questions(), &Cancel::default()).await;
        assert_eq!(reply.answers.unwrap().len(), 3, "{text}");
        assert_eq!(script.requests.lock().unwrap().len(), 2);
    }
}

#[tokio::test(start_paused = true)]
async fn a_judgment_waits_for_another_call_to_finish_until_its_deadline() {
    let busy = || Err(ModelError::BudgetDeferred(BudgetStop::Busy));
    let mut replies: Vec<_> = (0..20).map(|_| busy()).collect();
    replies.push(says(GOOD));
    let (patient, _) = judge(replies);
    let reply = patient.send(&questions(), &Cancel::default()).await;
    assert_eq!(reply.answers.unwrap().len(), 3);

    let (late, _) = judge((0..1000).map(|_| busy()).collect());
    let start = tokio::time::Instant::now();
    let reply = late.send(&questions(), &Cancel::default()).await;
    assert_eq!(reply.answers, Err(ProviderError::Transient));
    assert!(start.elapsed() < Duration::from_millis(late.time_limit_ms()));
}

#[tokio::test(start_paused = true)]
async fn a_withdrawal_stops_every_further_send() {
    for first in [
        Err(ModelError::Later { after_ms: Some(5) }),
        Err(ModelError::BudgetDeferred(BudgetStop::Busy)),
        says("Probably yes."),
    ] {
        let (judge, script) = judge(vec![first, says(GOOD)]);
        let (questions, cancel) = (questions(), Cancel::default());
        let gone = || -> BoxFuture<'_, bool> { Box::pin(async { false }) };
        let reply = judge.send_while(&questions, &gone, &cancel).await;
        assert_eq!(reply.answers, Err(ProviderError::Transient));
        assert_eq!(script.requests.lock().unwrap().len(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn a_silent_model_expires_within_the_limit_and_a_stop_drops_the_send() {
    let (silent, script) = judge(vec![Ok(vec![])]);
    let start = tokio::time::Instant::now();
    let reply = silent.send(&questions(), &Cancel::default()).await;
    assert_eq!(reply.answers, Err(ProviderError::Transient));
    assert!(start.elapsed() < Duration::from_millis(silent.time_limit_ms()));
    // The send saw its deadline, so a metered gateway books a failure.
    assert_eq!(*script.expired.lock().unwrap(), [true]);

    let (stopped, script) = judge(vec![Ok(vec![])]);
    let (cancel, questions) = (Cancel::default(), questions());
    let (reply, ()) = tokio::join!(stopped.send(&questions, &cancel), async {
        sleep(Duration::from_millis(5)).await;
        cancel.cancel();
    });
    assert_eq!(reply.answers, Err(ProviderError::Transient));
    assert_eq!(*script.expired.lock().unwrap(), [false]);
}
