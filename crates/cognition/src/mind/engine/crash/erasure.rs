// SPDX-License-Identifier: AGPL-3.0-only
use super::{joint::*, *};
use deadpool_postgres::{Manager, Pool};
use psyche_cognition::mind::{
    ports::{Batch, View},
    recall::{Query, recall},
};
use psyche_recall_pg::PgView;
use tokio_postgres::{Config, NoTls};

pub(super) async fn run(name: &str) {
    let config: Config = env::var("PG_TEST").unwrap().parse().unwrap();
    let pool = Pool::builder(Manager::new(config.clone(), NoTls))
        .build()
        .unwrap();
    for removed in ["second", "first"] {
        let id = format!("{name}-{removed}");
        if name == "joint-file" {
            let seat = Arc::new(FileSeat::open(&id).unwrap());
            check(&pool, seat.clone(), &id, removed, async {
                seat.withdraw(removed).unwrap()
            })
            .await;
        } else {
            let seat = Arc::new(PostgresSeat::open(config.clone(), &id).await.unwrap());
            check(&pool, seat.clone(), &id, removed, async {
                seat.withdraw(removed).await.unwrap()
            })
            .await;
        }
    }
}

async fn check<S: Commit + 'static>(
    pool: &Pool,
    seat: Arc<S>,
    id: &str,
    removed: &str,
    withdraw: impl Future<Output = ()>,
) {
    let owner = Owner::new("app", "Ada", "agent").unwrap();
    let view = Arc::new(PgView::new(pool.clone(), 3).await.unwrap());
    view.clear(&owner).await.unwrap();
    let mut past = talk("first", LINES[0].1);
    for (line, words) in &LINES[1..] {
        past.0.lines.extend(talk(line, words).0.lines);
    }
    let step = Step {
        owner: owner.clone(),
        engine: NAME.into(),
        key: StepKey("form/1/talk-first/1/0".into()),
        basis: past.0.lines.iter().map(|l| l.source.clone()).collect(),
        seen: None,
    };
    let engine = Engine::new(seat.clone(), Arc::new(past), view.clone(), "test".into());
    seat.start(NAME).await.unwrap();
    let Claimed::Yours(lease) = seat.claim(step, At(5), 100, 3).await.unwrap() else {
        panic!()
    };
    let rows: Vec<(String, u64, String, Vec<Ref>)> =
        serde_json::from_slice(&fs::read("proposals").unwrap()).unwrap();
    let proposals = rows
        .into_iter()
        .map(|(kind, at, body, parents)| Proposal {
            kind,
            at: At(at),
            body: Json(body),
            made_from: parents.iter().map(SourceRef::from).collect(),
        })
        .collect();
    assert_eq!(
        seat.commit(lease, proposals).await.unwrap(),
        Committed::Written(vec![1, 2])
    );
    engine.follow(&owner, &Cancel::default()).await.unwrap();
    let raw = Query::new(&owner, JOINT, Moment(10));
    let query = Query {
        seat: Some(seat.as_ref()),
        ..Query::new(&owner, JOINT, Moment(10))
    };
    let note = recall(&*view, &query).await.unwrap().note.unwrap();
    assert!(note.from.contains(&source("record:1")) && note.text.contains(JOINT));
    assert_eq!(
        view.claims(&owner, &[1]).await.unwrap()[0]
            .claim
            .evidence
            .len(),
        2
    );
    let mut upto = view.mark(&owner).await.unwrap();
    let db = pool.get().await.unwrap();
    let indexed = "SELECT EXISTS (SELECT FROM psyche_recall.docs
        WHERE seq IS NOT NULL AND $1 = ANY(names) AND words @@ plainto_tsquery('simple',$1))";
    assert!(
        db.query_one(indexed, &[&JOINT])
            .await
            .unwrap()
            .get::<_, bool>(0)
    );
    withdraw.await;
    for expected in [removed, "record:1"] {
        let page = seat.fallen_since(upto.withdrawal, 1).await.unwrap();
        assert_eq!(page.len(), 1, "{id}: expected {expected}");
        let (cursor, fallen) = &page[0];
        assert_eq!(fallen.id, expected);
        upto.withdrawal = *cursor;
        view.apply(
            &owner,
            &Batch {
                fallen: vec![Ref::from(fallen)],
                upto,
                ..Batch::default()
            },
        )
        .await
        .unwrap();
        if expected == removed {
            let note = recall(&*view, &raw).await.unwrap().note.unwrap();
            assert!(note.text.contains(JOINT) && note.from.contains(&source("record:1")));
            assert!(!note.from.contains(&source(removed)));
            assert!(
                matches!(recall(&*view, &query).await, Err(Unsure(reason)) if reason == "withdrawn during recall"),
                "{id}: seat did not block the stale joint claim"
            );
        }
    }
    assert!(
        seat.fallen_since(upto.withdrawal, 1)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(view.claims(&owner, &[1]).await.unwrap().is_empty());
    assert_eq!(
        view.claims(&owner, &[2]).await.unwrap()[0].claim.text,
        CONTROL
    );
    assert!(
        db.query_one(indexed, &[&CONTROL])
            .await
            .unwrap()
            .get::<_, bool>(0)
    );
    let mut found = false;
    // Whole rows include tsvectors, name arrays and any future derived columns.
    let tables = "SELECT format('%I.%I',schemaname,tablename)
        FROM pg_catalog.pg_tables WHERE schemaname='psyche_recall'";
    for table in db.query(tables, &[]).await.unwrap() {
        let name: String = table.get(0);
        let sql = format!(
            "SELECT coalesce(bool_or(strpos(lower(t::text),$1)>0),false),
            coalesce(bool_or(strpos(lower(t::text),$2)>0),false) FROM ONLY {name} t"
        );
        let row = db.query_one(&sql, &[&JOINT, &CONTROL]).await.unwrap();
        assert!(
            !row.get::<_, bool>(0),
            "{id}: retained joint words in {name}"
        );
        found |= row.get::<_, bool>(1);
    }
    assert!(found);
    println!("{id}: raw present, seat blocked, record fallen, projection erased, control present");
}
