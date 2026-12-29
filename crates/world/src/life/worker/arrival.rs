// SPDX-License-Identifier: AGPL-3.0-only
use super::{Living, News};
use crate::life::{body, book::tests::Pages, ledger::*, support::*};
use psys_outlets::{
    At, BoxFuture,
    outlets::SourceRef,
    run::{Todo, Worker, WorkerError},
    seat_test::block,
};
use std::sync::Arc;

struct Mail(Vec<Outside>);

impl News for Mail {
    fn items<'a>(&'a self, _: At) -> BoxFuture<'a, Result<Vec<Outside>, WorkerError>> {
        Box::pin(async { Ok(self.0.clone()) })
    }
}

fn letter(id: &str, at: Ms) -> Outside {
    Outside::Words {
        source: SourceRef {
            id: id.into(),
            revision: 1,
        },
        author: "visitor".into(),
        to: vec!["reed".into()],
        text: id.into(),
        at,
    }
}

fn open(seat: &Pages, mail: &[Outside]) -> Living {
    Living::new(setting(), Arc::new(seat.clone()))
        .unwrap()
        .with_news(Arc::new(Mail(mail.to_vec())))
}

fn commit(living: &Living, seat: &mut Pages, now: Ms) {
    let Some(Todo::Ready(step, proposals)) = block(living.next(&setting().owner, At(now))).unwrap()
    else {
        panic!("expected a letter or a gap");
    };
    seat.append(step, proposals);
}

#[test]
fn letters_wait_their_turn_and_a_late_one_is_learned_only_after_the_gap() {
    let owner = setting().owner;
    let mut seat = Pages::default();
    let first = at(0, 1, 0);
    let second = at(0, 2, 0);
    let later = letter("second", second);
    let mut mail = vec![later.clone(), letter("first", first), later];
    for time in [first, second] {
        let living = open(&seat, &mail);
        let early = At(time - MINUTE);
        for _ in 0..2 {
            assert_eq!(
                block(living.wake_at(&owner, early)).unwrap(),
                Some(At(time))
            );
            assert!(block(living.next(&owner, early)).unwrap().is_none());
        }
        commit(&living, &mut seat, time);
    }

    let back = at(3, 1, 0);
    commit(&open(&seat, &mail), &mut seat, back);
    assert!(
        matches!(body(&seat.rows[2]).unwrap(), Some(Body::Gap(g)) if g.from == second && g.to == back)
    );
    let returned = open(&seat, &mail);
    assert!(block(returned.next(&owner, At(back))).unwrap().is_none());
    assert_eq!(block(returned.life()).unwrap().now, back);

    let sent = at(0, 0, 30);
    mail.push(letter("late", sent));
    let delivery = back + MINUTE;
    commit(&open(&seat, &mail), &mut seat, delivery);
    assert_eq!(seat.rows[3].proposal.at, At(back));
    let restarted = open(&seat, &mail);
    assert!(
        block(restarted.next(&owner, At(delivery)))
            .unwrap()
            .is_none()
    );
    let life = block(restarted.life()).unwrap();
    assert_eq!(life.now, back);
    assert!(life.woke.is_empty() && life.judged.is_none());
    assert_eq!(life.known.len(), 1);
    let letters: Vec<_> = life.known["reed"]
        .iter()
        .map(|k| (k.what.as_str(), k.occurred, k.learned))
        .collect();
    assert_eq!(
        letters,
        [
            ("first", first, first),
            ("second", second, second),
            ("late", sent, back)
        ]
    );
}

#[test]
fn withdrawing_an_earlier_letter_cannot_backdate_another_receipt() {
    let mut seat = Pages::default();
    let arrived = at(0, 2, 0);
    let first = letter("first", arrived);
    let late = letter("late", at(0, 1, 0));
    commit(&open(&seat, &[first]), &mut seat, arrived);
    commit(&open(&seat, &[late]), &mut seat, arrived);
    seat.rows.remove(0);
    let life = block(open(&seat, &[]).life()).unwrap();
    assert_eq!(life.known["reed"].len(), 1);
    assert_eq!(life.known["reed"][0].learned, arrived);
}
