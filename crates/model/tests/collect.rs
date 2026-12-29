// SPDX-License-Identifier: AGPL-3.0-only
use psyche_model::collect;
use psyche_outlets::{BoxFuture, model::Answering};
use psyche_types::{Block, Cancel, Json, ModelError, Piece, Stop};
use std::task::{Context, Poll, Waker};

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
