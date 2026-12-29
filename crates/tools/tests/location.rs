// SPDX-License-Identifier: AGPL-3.0-only
use psyche_outlets::{At, BoxFuture, Cancel, Owner, judgment::*};
use psyche_tools::location::*;
use std::{
    sync::Mutex,
    task::{Context, Poll, Waker},
};

fn element() -> Element {
    Element {
        id: "save".into(),
        revision: 7,
        bounds: Bounds {
            left: 10,
            top: 20,
            right: 80,
            bottom: 50,
        },
        viewport: (100, 60),
    }
}

fn scope() -> JudgmentScope {
    JudgmentScope {
        owner: Owner::new("desk", "reader", "agent").unwrap(),
        visibility_scope: "private".into(),
        reference_timestamp: At(1),
        source_revision: 7,
        model_path: "vision".into(),
        deadline: At(500),
    }
}

type Reply = Result<Vec<JudgmentOutcome>, JudgmentError>;
struct Script {
    reply: Mutex<Option<Reply>>,
    cancel: Cancel,
    interrupt: bool,
}
impl JudgmentOutlet for Script {
    fn judge<'a>(
        &'a self,
        request: JudgmentBatchRequest,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Reply> {
        assert!(std::ptr::eq(cancel, &self.cancel));
        request.validate().unwrap();
        let [position, presence] = request.questions.as_slice() else {
            panic!("expected one pair")
        };
        assert_eq!(
            position.primitive,
            Primitive::Box {
                images: vec!["frame".into()]
            }
        );
        assert_eq!(presence.primitive, Primitive::Noul);
        for q in &request.questions {
            assert_eq!(q.scope, scope());
            assert_eq!(q.min_confidence, 0.8);
            assert!(q.prompt.contains("save") && q.prompt.contains("frame"));
            assert!(!q.prompt.contains(['0', '1', '2', '5', '8']));
        }
        Box::pin(async move {
            if self.interrupt {
                cancel.cancel();
            }
            self.reply
                .lock()
                .unwrap()
                .take()
                .expect("unexpected judgment")
        })
    }
}

fn ready(future: impl Future<Output = Location>) -> Location {
    let Poll::Ready(result) = std::pin::pin!(future).poll(&mut Context::from_waker(Waker::noop()))
    else {
        panic!("script should finish immediately")
    };
    result
}

fn answer() -> Vec<JudgmentOutcome> {
    vec![
        Ok(Judgment::Box {
            image_index: 0,
            bounds: [0.1, 1. / 3., 0.8, 5. / 6.],
            confidence: 0.8,
        }),
        Ok(Judgment::Noul { yes: 0.8 }),
    ]
}

fn run(
    reply: Option<Reply>,
    interrupt: bool,
    read: impl FnMut(&str) -> Option<Element>,
) -> Location {
    let outlet = Script {
        reply: Mutex::new(reply),
        cancel: Cancel::default(),
        interrupt,
    };
    ready(verify_location(
        &outlet,
        &scope(),
        &outlet.cancel,
        "save",
        "frame",
        read,
    ))
}

fn check(reply: Vec<JudgmentOutcome>, read: impl FnMut(&str) -> Option<Element>) -> Location {
    run(Some(Ok(reply)), false, read)
}

#[test]
fn unsupported_box_disables_location_even_with_positive_noul() {
    let mut reply = answer();
    reply[0] = Err(FallbackReason::UnsupportedPrimitive);
    assert_eq!(check(reply, |_| Some(element())), Location::Disabled);
}

#[test]
fn rechecks_by_id_after_judgment() {
    let mut reads = 0;
    let result = check(answer(), |id| {
        assert_eq!(id, "save");
        reads += 1;
        Some(element())
    });
    assert_eq!(reads, 2);
    assert_eq!(result, Location::Matched(element().bounds));
}

#[test]
fn rejects_disappeared_replaced_moved_or_resized_target() {
    for current in [
        None,
        Some(Element {
            id: "other".into(),
            ..element()
        }),
        Some(Element {
            revision: 8,
            ..element()
        }),
        Some(Element {
            bounds: Bounds {
                left: 11,
                ..element().bounds
            },
            ..element()
        }),
        Some(Element {
            viewport: (120, 60),
            ..element()
        }),
    ] {
        let mut reads = [Some(element()), current].into_iter();
        assert_eq!(
            check(answer(), |_| reads.next().unwrap()),
            Location::Unverified
        );
    }
}

#[test]
fn rejects_malformed_or_incomplete_pairs() {
    let mut reversed = answer();
    reversed.reverse();
    for reply in [
        vec![],
        answer()[..1].to_vec(),
        reversed,
        [answer(), answer()].concat(),
        vec![answer()[0].clone(), Err(FallbackReason::TimedOut)],
        vec![Err(FallbackReason::InvalidResponse), answer()[1].clone()],
        vec![
            answer()[0].clone(),
            Ok(Judgment::Choice {
                probabilities: vec![1., 1.],
            }),
        ],
    ] {
        assert_eq!(check(reply, |_| Some(element())), Location::Unverified);
    }
}

#[test]
fn rejects_negative_uncertain_or_invalid_probabilities() {
    for p in [0., 0.01, 0.799, f32::NAN, f32::INFINITY, 1.1, -0.1] {
        let mut reply = answer();
        reply[1] = Ok(Judgment::Noul { yes: p });
        assert_eq!(check(reply, |_| Some(element())), Location::Unverified);
        let mut reply = answer();
        let Ok(Judgment::Box { confidence, .. }) = &mut reply[0] else {
            unreachable!()
        };
        *confidence = p;
        assert_eq!(check(reply, |_| Some(element())), Location::Unverified);
    }
}

#[test]
fn rejects_wrong_image_and_inexact_or_invalid_coordinates() {
    for (image_index, left) in [
        (1, 0.1),
        (0, 0.11),
        (0, 0.101),
        (0, -0.1),
        (0, f32::NAN),
        (0, 0.8),
    ] {
        let mut reply = answer();
        reply[0] = Ok(Judgment::Box {
            image_index,
            bounds: [left, 1. / 3., 0.8, 5. / 6.],
            confidence: 1.,
        });
        assert_eq!(check(reply, |_| Some(element())), Location::Unverified);
    }
}

#[test]
fn cancellation_and_runner_errors_invalidate_advice() {
    assert_eq!(
        run(Some(Ok(answer())), true, |_| Some(element())),
        Location::Unverified
    );
    assert_eq!(
        run(Some(Err(JudgmentError::StaleRevision)), false, |_| Some(
            element()
        )),
        Location::Unverified
    );
}

#[test]
fn invalid_coordinates_skip_judgment() {
    for bounds in [
        Bounds {
            right: 10,
            ..element().bounds
        },
        Bounds {
            bottom: 19,
            ..element().bounds
        },
        Bounds {
            right: 101,
            ..element().bounds
        },
        Bounds {
            bottom: 61,
            ..element().bounds
        },
    ] {
        assert_eq!(
            run(None, false, |_| Some(Element {
                bounds,
                ..element()
            })),
            Location::Unverified
        );
    }
}

#[test]
fn missing_wrong_or_stale_element_skips_judgment() {
    for initial in [
        None,
        Some(Element {
            id: "other".into(),
            ..element()
        }),
        Some(Element {
            revision: 6,
            ..element()
        }),
    ] {
        assert_eq!(run(None, false, |_| initial.clone()), Location::Unverified);
    }
}

#[test]
fn invalid_handles_and_prior_cancellation_skip_live_work() {
    let outlet = Script {
        reply: Mutex::new(None),
        cancel: Cancel::default(),
        interrupt: false,
    };
    let verify = |image: &str| {
        ready(verify_location(
            &outlet,
            &scope(),
            &outlet.cancel,
            "save",
            image,
            |_| panic!("unexpected lookup"),
        ))
    };
    assert_eq!(verify("  "), Location::Unverified);
    assert_eq!(verify(&"a".repeat(4097)), Location::Unverified);
    outlet.cancel.cancel();
    assert_eq!(verify("frame"), Location::Unverified);
}
