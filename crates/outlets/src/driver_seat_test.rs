// SPDX-License-Identifier: AGPL-3.0-only
//! Run this kit in addition to the outlet seat tests, on a fresh proof store.
use crate::seat::{Disposition, DriverSeat};
use crate::{At, Json, Owner, commit::*};

pub trait Bench {
    fn seat(&self) -> &dyn DriverSeat;
    fn reopen(&mut self);
    fn withdraw(&self, id: &str);
}

const ENGINE: &str = "driver-proof";

async fn write(
    bench: &dyn Bench,
    owner: &Owner,
    (key, how, expected): (&str, Disposition, &[u64]),
) {
    let step = Step {
        engine: ENGINE.into(),
        owner: owner.clone(),
        key: StepKey(key.into()),
        basis: vec![],
        seen: None,
    };
    let seat = bench.seat();
    let Claimed::Yours(claim) = seat.claim(step.clone(), At(1), 10, 2).await.unwrap() else {
        panic!("claim {key}")
    };
    let proposals = expected
        .iter()
        .map(|seq| Proposal {
            kind: "proof".into(),
            body: Json(format!(r#"{{"n":{seq}}}"#)),
            made_from: vec![],
            at: At(1),
        })
        .collect();
    let Committed::Written(seqs) = seat.finish_step(claim, proposals, how).await.unwrap() else {
        panic!("commit {key}")
    };
    assert_eq!(seqs, expected);
    assert_eq!(
        seat.claim(step, At(99), 10, 2).await.unwrap(),
        Claimed::Already
    );
}

pub async fn check(mut bench: impl Bench) {
    use Disposition::*;
    let first = Owner::new("kit", "first", "a").unwrap();
    let other = Owner::new("kit", "other", "a").unwrap();
    bench.seat().start(ENGINE).await.unwrap();
    assert_eq!(bench.seat().give_ups(ENGINE, &first).await.unwrap(), 0);
    // Two records count as one give-up. An empty answer still resets the streak.
    for (count, batch) in [
        (1, ("x", GiveUp, &[1, 2][..])),
        (2, ("y", GiveUp, &[3])),
        (0, ("answer", Answer, &[])),
        (1, ("a", GiveUp, &[5])),
        (1, ("gap", Ready, &[6])),
        (2, ("b", GiveUp, &[])),
    ] {
        write(&bench, &first, batch).await;
        bench.reopen();
        assert_eq!(bench.seat().halted(ENGINE, &first).await.unwrap(), None);
        assert_eq!(bench.seat().give_ups(ENGINE, &first).await.unwrap(), count);
    }
    write(&bench, &first, ("c", GiveUp, &[8])).await;
    let expected = Some(["a", "b", "c"].map(|s| StepKey(s.into())));
    assert_eq!(bench.seat().halted(ENGINE, &first).await.unwrap(), expected);
    assert_eq!(bench.seat().give_ups(ENGINE, &first).await.unwrap(), 3);
    assert_eq!(bench.seat().give_ups(ENGINE, &other).await.unwrap(), 0);
    bench.withdraw("record:8");
    bench.reopen();
    bench.seat().start(ENGINE).await.unwrap();
    assert_eq!(bench.seat().halted(ENGINE, &first).await.unwrap(), expected);
    assert_eq!(bench.seat().halted("another", &first).await.unwrap(), None);
    write(&bench, &other, ("c", Answer, &[9])).await;
    bench.seat().resume(ENGINE, &other).await.unwrap();
    assert_eq!(bench.seat().halted(ENGINE, &first).await.unwrap(), expected);
    bench.seat().resume(ENGINE, &first).await.unwrap();
    bench.reopen();
    write(&bench, &first, ("d", GiveUp, &[10])).await;
    assert_eq!(bench.seat().halted(ENGINE, &first).await.unwrap(), None);
}
