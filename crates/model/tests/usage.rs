// SPDX-License-Identifier: MIT
use psyche_model::usage::{Attempt, Observations, below_half, miss, receipt, total};
use psyche_model::{collect, wire};
use psyche_outlets::{BoxFuture, model::Answering};
use psyche_types::{
    Block, Cancel, Format, Json, ModelError, Piece, Receipt, Reset, Stop, Usage, Wire,
};
use serde_json::json;
use std::task::{Context, Poll, Waker};

fn attempt(format: Format, sent_ms: u64) -> Attempt<'static> {
    Attempt {
        rejected: false,
        request: 7,
        attempt: 2,
        model: "requested",
        format,
        sent_ms,
        first_piece_ms: None,
        ended_ms: sent_ms + 10,
        reset: None,
    }
}

fn front(plain: &[u8], ends: &[usize]) -> Wire {
    Wire {
        bytes: plain.to_vec(),
        plain: plain.to_vec(),
        ends: ends.to_vec(),
        marks: vec![],
    }
}

#[test]
fn messages_replace_each_cumulative_count_and_preserve_unknowns() {
    let wire = front(b"[1]", &[2]);
    let mut counts = Observations::new(Format::Messages);
    let empty = receipt(
        attempt(Format::Messages, 20),
        &wire,
        counts.usage(None, None),
        None,
    );
    assert_eq!((empty.request, empty.attempt), (7, 2));
    assert_eq!(
        (empty.sent_ms, empty.first_piece_ms, empty.ended_ms),
        (20, None, 30)
    );
    assert_eq!(
        (empty.plain, empty.read, empty.written, empty.output),
        (None, None, None, None)
    );
    counts.observe(&json!({"input_tokens":2,"cache_read_input_tokens":12744,"output_tokens":1}));
    let partial = receipt(
        attempt(Format::Messages, 30),
        &wire,
        counts.usage(None, None),
        None,
    );
    assert_eq!(total(&partial), None);
    assert_eq!(miss(&empty, &partial), None);
    counts.observe(&json!({"cache_creation_input_tokens":622,"output_tokens":1929}));
    let mut send = attempt(Format::Messages, 40);
    send.first_piece_ms = Some(41);
    let first = receipt(
        send,
        &wire,
        counts.usage(Some("actual".into()), Some("account".into())),
        None,
    );
    assert_eq!(
        (first.plain, first.read, first.written, first.output),
        (Some(2), Some(12744), Some(622), Some(1929))
    );
    assert_eq!(total(&first), Some(13368));
    assert_eq!(first.first_piece_ms, Some(41));
    assert_eq!(first.model, "requested");
    assert_eq!(first.actual_model.as_deref(), Some("actual"));
    assert_eq!(first.account.as_deref(), Some("account"));
    assert_eq!((first.front_len, first.front), wire::front(&wire));
    assert_eq!(first.miss_reason.as_deref(), Some("first"));
}

#[test]
fn responses_subtract_cached_tokens_once_and_never_invent_writes() {
    let mut counts = Observations::new(Format::Responses);
    counts.observe(&json!({"input_tokens":10165,"output_tokens":5}));
    assert_eq!(counts.usage(None, None).input, None);
    counts.observe(&json!({"input_tokens_details":{"cached_tokens":9503}}));
    let usage = counts.usage(None, None);
    assert_eq!(
        (
            usage.input,
            usage.cache_read,
            usage.cache_write,
            usage.output
        ),
        (Some(662), Some(9503), None, Some(5))
    );
    let first = receipt(
        attempt(Format::Responses, 0),
        &front(b"[1]", &[2]),
        usage,
        None,
    );
    assert_eq!(total(&first), Some(10165));
    counts.observe(&json!({"input_tokens":2}));
    assert_eq!(counts.usage(None, None).input, None);
    counts.observe(&json!({"input_tokens_details":{"cached_tokens":0}}));
    assert_eq!(counts.usage(None, None).input, Some(2));
    assert_eq!(counts.usage(None, None).cache_read, Some(0));
}

fn cached(input: u64, read: u64) -> Usage {
    Usage {
        input: Some(input),
        cache_read: Some(read),
        ..Usage::default()
    }
}

fn initial(wire: &Wire, input: u64) -> Receipt {
    receipt(attempt(Format::Responses, 0), wire, cached(input, 0), None)
}

#[test]
fn rejected_attempts_are_excluded_from_cache_comparisons() {
    let wire = front(b"[1]", &[2]);
    let accepted = initial(&wire, 4096);
    let mut rejected = initial(&wire, 1920000);
    rejected.rejected = true;
    for (prior, current) in [(&accepted, &rejected), (&rejected, &accepted)] {
        assert_eq!(miss(prior, current), None);
        assert_eq!(below_half(prior, current), None);
    }
    let next = receipt(
        attempt(Format::Responses, 20),
        &wire,
        cached(4096, 0),
        Some((&wire, &rejected)),
    );
    assert_eq!(next.miss_reason.as_deref(), Some("first"));
}

#[test]
fn miss_and_below_half_have_independent_denominators_and_cutoffs() {
    let wire = front(b"[1]", &[2]);
    let prior = initial(&wire, 4096);
    let next = |input, read, gap: u64| {
        receipt(
            attempt(Format::Responses, prior.ended_ms + gap),
            &wire,
            cached(input, read),
            Some((&wire, &prior)),
        )
    };
    let small = next(1024, 100, 300_000);
    assert_eq!(miss(&prior, &small), Some(false));
    assert_eq!(below_half(&prior, &small), Some(true));
    let half = next(1025, 2048, 300_000);
    assert_eq!(miss(&prior, &half), Some(true));
    assert_eq!(below_half(&prior, &half), Some(false));
    assert_eq!(below_half(&prior, &next(4096, 0, 300_001)), None);
    assert_eq!(below_half(&initial(&wire, 4097), &half), Some(true));
}

#[test]
fn expiry_requires_a_miss_after_more_than_one_hour() {
    let wire = front(b"[1]", &[2]);
    let next = front(b"[1,2]", &[2, 4]);
    let mut prior = initial(&wire, 4096);
    prior.account = Some("a".into());
    let reason = |gap: u64, read, account| {
        let usage = Usage {
            account,
            ..cached(4096, read)
        };
        receipt(
            attempt(Format::Responses, prior.ended_ms + gap),
            &next,
            usage,
            Some((&wire, &prior)),
        )
        .miss_reason
    };
    assert_eq!(reason(3_600_000, 0, None).as_deref(), Some("unknown"));
    assert_eq!(reason(3_600_001, 0, None).as_deref(), Some("expired"));
    assert_eq!(reason(3_600_001, 4096, None), None);
    assert_eq!(
        reason(3_600_001, 0, Some("b".into())).as_deref(),
        Some("account_changed")
    );
}

#[test]
fn an_unrecorded_boundary_change_is_a_defect_even_with_equal_bytes() {
    let wire = front(b"[1]", &[2]);
    let next = front(b"[1,2]", &[4]);
    let prior = initial(&wire, 4096);
    for (reset, reason) in [
        (None, "prefix_changed"),
        (Some(Reset::Shortened), "compaction"),
        (Some(Reset::ModelChanged), "model_changed"),
        (Some(Reset::Withdrawn), "withdrawn"),
    ] {
        let mut send = attempt(Format::Responses, 20);
        send.reset = reset;
        let current = receipt(send, &next, cached(0, 4096), Some((&wire, &prior)));
        assert_eq!(current.reset, reset);
        assert_eq!(current.miss_reason.as_deref(), Some(reason));
    }
}

struct Stream<I>(I);

impl<I: Iterator<Item = Result<Piece, ModelError>> + Send> Answering for Stream<I> {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(std::future::ready(self.0.next()))
    }
}

fn call() -> Piece {
    Piece::Block(Block::Call {
        id: "call".into(),
        item_id: None,
        tool: "lookup".into(),
        args: Json("{}".into()),
    })
}

fn collect_ready(
    pieces: Vec<Piece>,
    cancel: &Cancel,
    record: impl FnMut(&Piece) -> Result<(), ModelError>,
) -> Result<Vec<Piece>, ModelError> {
    collect_stream(Stream(pieces.into_iter().map(Ok)), cancel, record)
}

fn collect_stream(
    mut stream: impl Answering,
    cancel: &Cancel,
    record: impl FnMut(&Piece) -> Result<(), ModelError>,
) -> Result<Vec<Piece>, ModelError> {
    let future = std::pin::pin!(collect(&mut stream, cancel, record));
    match future.poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(result) => result,
        Poll::Pending => panic!("all pieces were ready"),
    }
}

#[test]
fn explicit_refusal_records_the_terminal_piece_and_withholds_calls() {
    let pieces = vec![call(), Piece::End(Stop::Refused)];
    let mut journal = vec![];
    let result = collect_ready(pieces.clone(), &Cancel::default(), |piece| {
        journal.push(piece.clone());
        Ok(())
    });
    assert_eq!(journal, pieces);
    assert!(matches!(result, Err(ModelError::Refused(_))));
}

#[test]
fn stream_errors_preserve_the_provider_classification_and_reason() {
    for error in [
        ModelError::Refused("content rejected".into()),
        ModelError::Fatal("unknown failure".into()),
    ] {
        let stream = Stream([Ok(call()), Err(error.clone())].into_iter());
        let result = collect_stream(stream, &Cancel::default(), |_| Ok(()));
        assert_eq!(result, Err(error));
    }
}

#[test]
fn interrupted_and_cut_off_calls_stay_in_the_journal_only() {
    for pieces in [vec![call()], vec![call(), Piece::End(Stop::CutOff)]] {
        let mut journal = vec![];
        let result = collect_ready(pieces.clone(), &Cancel::default(), |piece| {
            journal.push(piece.clone());
            Ok(())
        });
        assert_eq!(journal, pieces);
        assert_eq!(result, Err(ModelError::Later { after_ms: None }));
    }
}

#[test]
fn cancellation_during_recording_withholds_the_call() {
    let cancel = Cancel::default();
    let result = collect_ready(vec![call(), Piece::End(Stop::Calls)], &cancel, |piece| {
        assert_eq!(piece, &call());
        cancel.cancel();
        Ok(())
    });
    assert_eq!(result, Err(ModelError::Cancelled));
}

#[test]
fn journal_failure_at_the_terminal_piece_withholds_the_call() {
    let error = ModelError::Fatal("journal full".into());
    let mut journal = vec![];
    let result = collect_ready(
        vec![call(), Piece::End(Stop::Calls)],
        &Cancel::default(),
        |piece| {
            if matches!(piece, Piece::End(_)) {
                return Err(error.clone());
            }
            journal.push(piece.clone());
            Ok(())
        },
    );
    assert_eq!(journal, [call()]);
    assert_eq!(result, Err(error));
}
