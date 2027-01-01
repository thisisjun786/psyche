// SPDX-License-Identifier: AGPL-3.0-only
//! How long the views of Lachesis and Clotho take in PostgreSQL.
use super::{client, config, name};
use psys_ledger_pg::{PgProjection, PostgresSeat};
use psys_outlets::{
    At, Owner,
    canon::{Event, Reality, SpaceOpened, Withdrawal},
    commit::*,
    projection::{ProjectionStore, sync},
    projection_test::{oracle::Random, stream},
    stream::{EngineId, Scope},
};
use std::time::{Duration, Instant};
use tokio_postgres::NoTls;

async fn write(seat: &PostgresSeat, engine: EngineId, owner: &Owner, key: &str, rows: Vec<Event>) {
    let step = Step {
        engine: engine.name().into(),
        owner: owner.clone(),
        key: StepKey(key.into()),
        basis: vec![],
        seen: None,
    };
    let Claimed::Yours(claim) = seat.claim(step, At(0), 1_000, 3).await.unwrap() else {
        panic!("{key} is not free")
    };
    let rows = (1..).zip(rows).map(|(at, event)| event.proposal(At(at)));
    let done = seat.commit(claim, rows.collect()).await.unwrap();
    assert!(matches!(done, Committed::Written(_)), "{done:?}");
}

fn print(what: &str, mut times: Vec<Duration>) {
    times.sort();
    println!(
        "{what}: median {:?}, n={}",
        times[times.len() / 2],
        times.len()
    );
}

#[tokio::test]
#[ignore = "requires a disposable database"]
async fn a_view_of_many_records() {
    let database = name("rebuild");
    let admin = client().await;
    let sql = format!("CREATE DATABASE {database}");
    admin.batch_execute(&sql).await.unwrap();
    let mut config = config();
    config.dbname(&database);
    let (db, driver) = config.connect(NoTls).await.unwrap();
    tokio::spawn(driver);
    let seat = PostgresSeat::open(config.clone(), "views").await.unwrap();
    let mut random = Random(5);
    for (engine, scope) in [
        (EngineId::Lachesis, Scope::Conversation { agent: "mara" }),
        (EngineId::Clotho, Scope::Space { space: "village" }),
    ] {
        seat.start(engine.name()).await.unwrap();
        let owner = stream(scope);
        // Only what this stream may hold: rules and growth, or fiction.
        let mut event = || loop {
            match random.event(engine) {
                event @ (Event::Rule(_) | Event::RuleEnded(_) | Event::Growth(_)) => return event,
                Event::SpaceEvent(mut event) => {
                    event.reality = Reality::Fiction;
                    event.withdrawal = Withdrawal::Keep;
                    return Event::SpaceEvent(event);
                }
                _ => {}
            }
        };
        if engine == EngineId::Clotho {
            let opened = Event::SpaceOpened(SpaceOpened {
                reality: Reality::Fiction,
                withdrawal: Withdrawal::Keep,
            });
            write(&seat, engine, &owner, "opened", vec![opened]).await;
        }
        let mut written = 0;
        for count in [1_000, 5_000] {
            while written < count {
                let rows = (0..500).map(|_| event()).collect();
                write(&seat, engine, &owner, &format!("{written}"), rows).await;
                written += 500;
            }
            let id = seat.product_seat_id();
            let view = PgProjection::open(config.clone(), id, engine)
                .await
                .unwrap();
            let (mut rebuilds, mut follows) = (Vec::new(), Vec::new());
            for run in 0..5 {
                let sql = format!("DELETE FROM psyche_{}.marks", engine.name());
                db.batch_execute(&sql).await.unwrap();
                let start = Instant::now();
                let mark = sync(&seat, &view, &owner).await.unwrap();
                rebuilds.push(start.elapsed());
                assert_eq!(view.mark(&owner).await.unwrap(), mark);
                let key = format!("one more {count} {run}");
                write(&seat, engine, &owner, &key, vec![event()]).await;
                let start = Instant::now();
                assert_ne!(sync(&seat, &view, &owner).await.unwrap(), mark);
                follows.push(start.elapsed());
            }
            print(&format!("{} {count} rebuild", engine.name()), rebuilds);
            print(&format!("{} {count} follow", engine.name()), follows);
        }
    }
    drop((seat, db));
    let sql = format!("DROP DATABASE {database} WITH (FORCE)");
    admin.batch_execute(&sql).await.unwrap();
}
