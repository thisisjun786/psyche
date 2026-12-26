// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Run this kit in addition to the outlet seat tests, on a fresh proof store.
use super::{Disposition, DriverSeat};
use psyche_outlets::{At, Json, Owner, commit::*};

pub trait Bench {
    fn seat(&self) -> &dyn DriverSeat;
    fn reopen(&mut self);
    fn withdraw(&self, id: &str);
}

const ENGINE: &str = "driver-proof";

async fn write(bench: &dyn Bench, owner: &Owner, key: &str, how: Disposition) -> u64 {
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
    let proposal = Proposal {
        kind: "proof".into(),
        body: Json("{}".into()),
        made_from: vec![],
        at: At(1),
    };
    let Committed::Written(seq) = seat.finish_step(claim, proposal, how).await.unwrap() else {
        panic!("commit {key}")
    };
    assert_eq!(
        seat.claim(step, At(99), 10, 2).await.unwrap(),
        Claimed::Already
    );
    seq
}

pub async fn check(mut bench: impl Bench) {
    use Disposition::*;
    let first = Owner::new("kit", "first", "a").unwrap();
    let other = Owner::new("kit", "other", "a").unwrap();
    bench.seat().start(ENGINE).await.unwrap();
    for (key, how) in [
        ("x", GiveUp),
        ("y", GiveUp),
        ("answer", Answer),
        ("a", GiveUp),
        ("gap", Ready),
        ("b", GiveUp),
    ] {
        write(&bench, &first, key, how).await;
        bench.reopen();
        assert_eq!(bench.seat().halted(ENGINE, &first).await.unwrap(), None);
    }
    let third = write(&bench, &first, "c", GiveUp).await;
    let expected = Some(["a", "b", "c"].map(|s| StepKey(s.into())));
    assert_eq!(bench.seat().halted(ENGINE, &first).await.unwrap(), expected);
    bench.withdraw(&format!("record:{third}"));
    bench.reopen();
    bench.seat().start(ENGINE).await.unwrap();
    assert_eq!(bench.seat().halted(ENGINE, &first).await.unwrap(), expected);
    assert_eq!(bench.seat().halted("another", &first).await.unwrap(), None);
    write(&bench, &other, "c", Answer).await;
    bench.seat().resume(ENGINE, &other).await.unwrap();
    assert_eq!(bench.seat().halted(ENGINE, &first).await.unwrap(), expected);
    bench.seat().resume(ENGINE, &first).await.unwrap();
    bench.reopen();
    write(&bench, &first, "d", GiveUp).await;
    assert_eq!(bench.seat().halted(ENGINE, &first).await.unwrap(), None);
}
