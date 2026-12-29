// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::*;
use psyche_outlets::commit::RecordReader;
use psyche_outlets::{
    BoxFuture,
    model::{Answering, Model},
};
use psyche_types::{ModelError, Piece, Request, Wire};
use psyche_world::{Activity, Day, Participant, Schedule, World};
use std::sync::atomic::{AtomicU64, Ordering};

const START: u64 = 100_000;

struct Time(Arc<AtomicU64>);
impl Clock for Time {
    fn now(&self) -> At {
        At(self.0.load(Ordering::SeqCst))
    }
}

struct Journal;
struct Answer(std::vec::IntoIter<Piece>);
impl Answering for Answer {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async { self.0.next().map(Ok) })
    }
}

impl Model for Journal {
    fn wire(&self, request: &Request) -> Result<Wire, ModelError> {
        use psyche_outlets::wire::{affinity, wire};
        wire(
            request,
            psyche_outlets::model::Format::Messages,
            &affinity(request, b"journal"),
        )
    }

    fn send<'a>(
        &'a self,
        _: &'a Wire,
        _: &'a Cancel,
    ) -> BoxFuture<'a, Result<Box<dyn Answering + 'a>, ModelError>> {
        Box::pin(async {
            let text = r#"{"cause":"tide","summary":"Kite logged it.","detail":"Kite saw it.","made_from":[],"post":null}"#;
            let pieces = vec![
                Piece::Text(text.into()),
                Piece::End(psyche_types::Stop::Done),
            ];
            Ok(Box::new(Answer(pieces.into_iter())) as Box<dyn Answering>)
        })
    }
}

fn planned(
    seat: Arc<dyn psyche_runtime::drive::DriverSeat>,
    slot: At,
    model: Arc<dyn Model>,
) -> (Background, Owner, Arc<AtomicU64>) {
    let owner = Owner::new("app", "user", "world").unwrap();
    let day = Activity::Journal(Day {
        name: "day".into(),
        agent: Participant {
            agent_id: "kite".into(),
            character: "Kite.".into(),
            place: "pier".into(),
            free: true,
            stance: String::new(),
        },
        slots: vec![slot],
        close: At(START + 9_000_000),
        observations: vec![],
        basis: vec![],
    });
    let world = World::new(
        Schedule::new(owner.clone(), vec![day]).unwrap(),
        seat.clone(),
        "script".into(),
    );
    let wall = Arc::new(AtomicU64::new(START));
    let mut bg = Background::new(true);
    bg.start_with(
        &tokio::runtime::Handle::current(),
        Arc::new(PrivateHost::new(model, 64)),
        seat,
        owner.clone(),
        world,
        Time(wall.clone()),
    );
    (bg, owner, wall)
}

#[tokio::test(start_paused = true)]
async fn alternate_seat_commits_a_due_journal_entry() {
    let dir = tempfile::tempdir().unwrap();
    let seat = Arc::new(crate::seat::alternate::open(dir.path().join("seat")));
    let (bg, owner, _) = planned(seat.clone(), At(START), Arc::new(Journal));
    bg.finish(false).await;
    let rows = seat.read("world", &owner, 0, 2).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].proposal.body.0.contains("Kite logged it."));
}
