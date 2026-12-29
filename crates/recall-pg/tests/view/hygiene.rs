// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psyche_cognition::mind::{
    decision::{Confirmer, Event},
    hygiene::{LastRank, Memory, Opening, Retention, Signal},
    recall::{RankAudit, Selection, Usage, Withdrawals},
};
use psyche_outlets::{BoxFuture, commit::Unsure, outlets::SourceRef};
use psyche_recall_pg::memory::{MemoryBook, Report, Settled};

fn day(n: i64) -> Moment {
    Moment(n * 86_400_000)
}

fn memory(id: &str, at: i64) -> Memory {
    Memory {
        source: reference(id),
        text: format!("choose payment {id}"),
        created_at: day(at),
        prune_at: day(at + 10),
        private: true,
        retention: Retention::Standard,
        opening: Opening::Unresolved,
    }
}

// A second connection to the authoritative installation stays live while
// the test restores a snapshot that predates the withdrawal.
struct Live(Pool);
impl Withdrawals for Live {
    fn fallen<'a>(
        &'a self,
        refs: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        Box::pin(async move {
            let db = self.0.get().await.unwrap();
            let rows = db
                .query(
                    "SELECT id FROM psyche_seat.sources WHERE seat=1 AND fallen IS NOT NULL",
                    &[],
                )
                .await
                .unwrap();
            Ok(refs
                .iter()
                .filter(|r| rows.iter().any(|row| row.get::<_, &str>(0) == r.id))
                .cloned()
                .collect())
        })
    }
}

async fn setup(name: &str) -> Pool {
    let admin = pool().get().await.unwrap();
    admin
        .batch_execute(&format!("CREATE DATABASE {name}"))
        .await
        .unwrap();
    let mut cfg: tokio_postgres::Config = std::env::var("DATABASE_URL").unwrap().parse().unwrap();
    cfg.dbname(name);
    let pool = Pool::builder(Manager::new(cfg, NoTls)).build().unwrap();
    pool.get().await.unwrap().batch_execute(concat!(
        "CREATE SCHEMA psyche_seat;",
        include_str!("../../../storage/migrations/seat/001.sql"),
        include_str!("../../../storage/migrations/seat/002.sql"),
        include_str!("../../../storage/migrations/seat/003.sql"),
        include_str!("../../../storage/migrations/seat/004.sql"),
        include_str!("../../../storage/migrations/seat/005.sql"),
        include_str!("../../../storage/migrations/seat/006.sql"),
        include_str!("../../../storage/migrations/seat/007_memory.sql"),
        "INSERT INTO psyche_seat.seats(name,last_record) VALUES ('desk',1),('other',0);
         INSERT INTO psyche_seat.sources SELECT 1,id,1,NULL FROM unnest(ARRAY['root','record:1','stay','pending','next']) AS id;
         INSERT INTO psyche_seat.sources VALUES (2,'root',1,NULL);
         INSERT INTO psyche_seat.records VALUES
            (1,1,'mind','{p,reader,a}','key','summary',1,'copy','{root}','{1}');
         INSERT INTO psyche_seat.edges VALUES (1,'root',1);"
    )).await.unwrap();
    pool
}

async fn drop_database(name: &str) {
    pool()
        .get()
        .await
        .unwrap()
        .batch_execute(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 18 and database creation"]
async fn exact_demotion_and_idle_resume_rollback_every_partial_write() {
    let name = format!("demotion_{}", std::process::id());
    let db = setup(&name).await;
    let live = Live(db.clone());
    let owner = Owner::new("p", "reader", "a").unwrap();
    let book = MemoryBook::new(&db, &live, 1, &owner, "shop", true);
    let original = memory("root", 0);
    book.resume(day(0), &[], &original).await.unwrap();
    let admin = db.get().await.unwrap();
    // Corrupt the stored value during the move, including the key and the
    // visibility fence. Suppressing the update simulates a missing re-read.
    for fault in [
        "NEW.payload=jsonb_set(NEW.payload,'{memory,text}',to_jsonb('summary'::text));",
        "NEW.source='stay';",
        "NEW.revision=2;",
        "NEW.owner='someone else';",
        "NEW.project='elsewhere';",
        "NEW.private=false;",
        "NEW.seat=2;",
        "NEW.payload=jsonb_set(NEW.payload,'{memory,retention}',to_jsonb('Permanent'::text));",
        "RETURN NULL;",
        "RAISE EXCEPTION 'interrupted';",
    ] {
        admin
            .batch_execute(&format!(
                "CREATE OR REPLACE FUNCTION fault() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN {fault} RETURN NEW; END $$;
            CREATE OR REPLACE TRIGGER fault BEFORE UPDATE ON psyche_seat.memories
            FOR EACH ROW WHEN (NOT NEW.working) EXECUTE FUNCTION fault()"
            ))
            .await
            .unwrap();
        assert!(book.demote(day(2), &original).await.is_err(), "{fault}");
        let rows = book.read(day(2)).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].working);
        assert_eq!(rows[0].stored.memory, original);
    }
    admin
        .batch_execute(
            "DROP TRIGGER fault ON psyche_seat.memories;
        CREATE FUNCTION fail_flush() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN RAISE EXCEPTION 'flush failed'; END $$;
        CREATE TRIGGER fail_flush BEFORE INSERT ON psyche_seat.memories
        FOR EACH ROW WHEN (NEW.source='pending') EXECUTE FUNCTION fail_flush()",
        )
        .await
        .unwrap();
    let pending = [memory("stay", 1), memory("pending", 2)];
    let next = memory("next", 100);
    assert!(book.resume(day(100), &pending, &next).await.is_err());
    let rows = book.read(day(100)).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].working);
    admin
        .batch_execute(
            "DROP TRIGGER fail_flush ON psyche_seat.memories;
        CREATE FUNCTION check_order() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
          IF (SELECT count(*) FROM psyche_seat.memories WHERE source IN ('stay','pending')) <> 2
          THEN RAISE EXCEPTION 'pruned or wrote before flush'; END IF;
          RETURN NEW;
        END $$;
        CREATE TRIGGER ordered BEFORE INSERT OR UPDATE ON psyche_seat.memories
        FOR EACH ROW WHEN (NOT NEW.working OR NEW.source='next') EXECUTE FUNCTION check_order()",
        )
        .await
        .unwrap();
    for _ in 0..2 {
        book.resume(day(100), &pending, &next).await.unwrap();
        let rows = book.read(day(100)).await.unwrap();
        assert_eq!(rows.len(), 4);
        for row in &rows {
            assert_eq!(row.working, row.stored.memory == next);
        }
        for item in [&original, &pending[0], &pending[1], &next] {
            assert!(rows.iter().any(|row| &row.stored.memory == item));
        }
    }
    // A promise to keep something only until day 50 lapsed during the absence.
    admin
        .batch_execute(
            "INSERT INTO psyche_seat.sources VALUES (1,'lapsed',1,NULL),(1,'later',1,NULL)",
        )
        .await
        .unwrap();
    let mut lapsed = memory("lapsed", 1);
    lapsed.retention = Retention::Until(day(50));
    lapsed.prune_at = day(500);
    let later = memory("later", 101);
    for _ in 0..2 {
        book.resume(day(101), std::slice::from_ref(&lapsed), &later)
            .await
            .unwrap();
        let rows = book.read(day(101)).await.unwrap();
        assert_eq!(rows.len(), 5);
        assert!(
            rows.iter()
                .any(|row| row.working && row.stored.memory == later)
        );
        assert!(rows.iter().all(|row| row.stored.memory != lapsed));
        let working: bool = admin
            .query_one(
                "SELECT working FROM psyche_seat.memories WHERE source='lapsed'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert!(!working);
    }
    // One source was replaced and one withdrawn before the flush. Neither
    // may keep the rest from being stored.
    admin
        .batch_execute(
            "INSERT INTO psyche_seat.sources VALUES (1,'moved',2,NULL),(1,'gone',1,NULL),
                (1,'edge',1,NULL),(1,'long',1,NULL),(1,'talk',1,NULL);
             UPDATE psyche_seat.sources SET fallen=99 WHERE id='gone'",
        )
        .await
        .unwrap();
    let edge = memory("edge", 102);
    let talk = memory("talk", 102);
    let mut buffer = vec![memory("moved", 1), memory("gone", 1), edge.clone()];
    let left_out = book.resume(day(102), &buffer, &talk).await.unwrap();
    assert_eq!(left_out, [reference("moved"), reference("gone")]);
    // What cannot be stored is named instead of dropped.
    let mut bad = [(); 4].map(|()| memory("long", 1));
    bad[0].text = "a\0b".into();
    bad[1].source.id = "unknown".into();
    bad[2].source.revision = 2;
    bad[3] = edge.clone();
    bad[3].prune_at = day(300);
    for item in bad {
        let id = format!("{:?}", item.source.id);
        buffer.push(item);
        let error = book.resume(day(102), &buffer, &talk).await.unwrap_err();
        assert!(error.0.contains(&id), "{error:?}");
        buffer.pop();
    }
    let working = async |now| {
        let rows = book.read(now).await.unwrap();
        let row = rows.iter().find(|row| row.stored.memory == edge);
        row.unwrap().working
    };
    for (now, kept) in [(Moment(day(112).0 - 1), true), (day(112), false)] {
        assert!(book.resume(now, &[], &talk).await.unwrap().is_empty());
        assert_eq!(working(now).await, kept);
    }
    // One huge text must not break the search of everything else.
    let mut long = memory("long", 112);
    long.text = (0..130_000).map(|n| format!("w{n:06} ")).collect();
    book.resume(day(112), &[], &long).await.unwrap();
    let found = book.search(day(112), "edge", 5).await.unwrap().selected;
    assert_eq!(found, [edge]);
    let found = book.search(day(112), "w000007", 5).await.unwrap().selected;
    assert_eq!(found, [long]);
    // PostgreSQL's parser alone needs many seconds for each of these.
    let (conn, mut slow) = (db.get().await.unwrap(), Vec::new());
    for (n, run) in ["a_", "a-b.", "<!--", "aZ3_x-", "snake_case_"]
        .iter()
        .enumerate()
    {
        let id = format!("run{n}");
        conn.execute(
            "INSERT INTO psyche_seat.sources VALUES (1,$1,1,NULL)",
            &[&id],
        )
        .await
        .unwrap();
        slow.push(memory(&id, 112));
        slow[n].text = format!("snake_case needle {}", run.repeat(65_536 / run.len()));
    }
    book.resume(day(112), &slow, &talk).await.unwrap();
    let search = book.search(day(112), "snake_case needle", 9);
    let found = tokio::time::timeout(std::time::Duration::from_secs(4), search).await;
    assert_eq!(found.expect("search stalled").unwrap().selected.len(), 5);
    drop_database(&name).await;
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 18 and database creation"]
async fn writers_share_one_connection_with_the_authority_and_count_each_event_once() {
    let name = format!("events_{}", std::process::id());
    let many = setup(&name).await;
    let mut cfg: tokio_postgres::Config = std::env::var("DATABASE_URL").unwrap().parse().unwrap();
    cfg.dbname(&name);
    let one = Pool::builder(Manager::new(cfg, NoTls))
        .max_size(1)
        .build()
        .unwrap();
    let live = Live(one.clone());
    let owner = Owner::new("p", "reader", "a").unwrap();
    let book = MemoryBook::new(&one, &live, 1, &owner, "shop", true);
    let root = memory("root", 0);
    let work = async {
        book.resume(day(0), &[], &root).await.unwrap();
        // Each event is reported twice at the same time.
        let report = async |book: &MemoryBook<'_>, prefix: &str| {
            let mut counted = 0;
            for n in 0..20 {
                let id = format!("{prefix}-{n}");
                let changed = book.record(day(1), &root.source, &id, Signal::ConfirmedUse);
                counted += u64::from(changed.await.unwrap());
            }
            counted
        };
        let (a, b) = tokio::join!(report(&book, "a"), report(&book, "a"));
        assert_eq!(a + b, 20);
        // Separate connections must not overwrite each other's counts.
        let wide = MemoryBook::new(&many, &live, 1, &owner, "shop", true);
        tokio::join!(report(&wide, "b"), report(&wide, "c"));
        let rows = book.read(day(1)).await.unwrap();
        assert_eq!(rows[0].stored.usage.confirmed, 60);
        book.demote(day(2), &root).await.unwrap();
    };
    tokio::time::timeout(std::time::Duration::from_secs(20), work)
        .await
        .expect("a writer waited for a connection it was holding");
    drop_database(&name).await;
}

/// Another session reports a use while this one asks what still stands.
struct Rival<'a>(MemoryBook<'a>, &'a Live, Report);
impl Withdrawals for Rival<'_> {
    fn fallen<'a>(
        &'a self,
        refs: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<SourceRef>, Unsure>> {
        Box::pin(async move {
            self.0.report(std::slice::from_ref(&self.2), &[]).await?;
            self.1.fallen(refs).await
        })
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 18 and database creation"]
async fn a_memory_used_during_the_sweep_stays_and_sets_the_next_one() {
    let name = format!("rival_{}", std::process::id());
    let db = setup(&name).await;
    let guarded = limited(&db, &name).await;
    let live = Live(db.clone());
    let owner = Owner::new("p", "reader", "a").unwrap();
    let book = MemoryBook::new(&guarded, &live, 1, &owner, "shop", true);
    let root = [memory("root", 0)];
    let stored = book.settle(day(0), &root, &[], &[]).await.unwrap();
    assert_eq!(stored.next, Some(day(10)));
    let used = Report {
        source: reference("root"),
        event: "run/1#used".into(),
        signal: Signal::ConfirmedUse,
        at: day(9),
    };
    let rival = Rival(book, &live, used);
    let book = MemoryBook::new(&guarded, &rival, 1, &owner, "shop", true);
    let swept = book.settle(day(10), &[], &[], &[]).await.unwrap();
    assert_eq!((swept.archived, swept.next), (0, Some(day(19))));
    let swept = book.settle(day(19), &[], &[], &[]).await.unwrap();
    assert_eq!((swept.archived, swept.next), (1, None));
    drop_database(&name).await;
    drop_role(&name).await;
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 18 and database creation"]
async fn settling_stores_everything_and_its_use_before_it_archives_anything() {
    let name = format!("settle_{}", std::process::id());
    let db = setup(&name).await;
    let guarded = limited(&db, &name).await;
    let live = Live(db.clone());
    let owner = Owner::new("p", "reader", "a").unwrap();
    let book = MemoryBook::new(&guarded, &live, 1, &owner, "shop", true);
    let admin = db.get().await.unwrap();
    admin
        .batch_execute(
            "INSERT INTO psyche_seat.sources
                SELECT 1,'record:'||n,1,NULL FROM generate_series(2,700) n;
             INSERT INTO psyche_seat.sources VALUES (1,'moved',2,NULL),(1,'gone',1,NULL);
             UPDATE psyche_seat.sources SET fallen=99 WHERE id='gone';
             CREATE FUNCTION fault() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN RAISE EXCEPTION 'interrupted'; END $$;
             CREATE TRIGGER fault BEFORE INSERT ON psyche_seat.memories
             FOR EACH ROW WHEN (NEW.source='record:600') EXECUTE FUNCTION fault()",
        )
        .await
        .unwrap();
    assert_eq!(book.through().await, Ok(0));
    let old = memory("root", 0);
    book.settle(day(0), std::slice::from_ref(&old), &[], &[])
        .await
        .unwrap();
    // More than one transaction holds, and one item in the last is refused.
    let backlog: Vec<_> = (2..=700)
        .map(|n| memory(&format!("record:{n}"), 1))
        .collect();
    assert!(book.settle(day(50), &backlog, &[], &[]).await.is_err());
    let rows = book.read(day(50)).await.unwrap();
    assert!(rows.iter().all(|row| row.working), "archived before stored");
    // What came through is a prefix, so the host can go on after it.
    let through = book.through().await.unwrap();
    assert_eq!(rows.len() as u64, through);
    assert!((2..600).contains(&through), "{through}");

    admin
        .batch_execute("DROP TRIGGER fault ON psyche_seat.memories")
        .await
        .unwrap();
    let mut pending = backlog[through as usize - 1..].to_vec();
    pending.extend([memory("moved", 1), memory("gone", 1)]);
    // Two were used shortly before the absence. That was not stored either.
    let event = |id: &str, signal| Report {
        source: reference(id),
        event: format!("run/1#{id}"),
        signal,
        at: day(45),
    };
    let events = [vec![
        event("root", Signal::ConfirmedUse),
        event("record:700", Signal::HandoffAttached),
        event("record:3", Signal::Exposed),
        event("gone", Signal::ConfirmedUse),
    ]];
    let reason = Usage::default().reason(day(45), day(1), 0.1 + 0.2);
    let selection = Selection::ExcludedByBudget;
    let audit = RankAudit { reason, selection };
    let ranks = [44, 45, 43].map(|at| (reference("record:3"), LastRank { at: day(at), audit }));
    let settled = book.settle(day(50), &pending, &events, &ranks).await;
    let left_out = vec![reference("moved"), reference("gone")];
    let expected = Settled {
        left_out: left_out.clone(),
        counted: 3,
        archived: 698,
        next: Some(day(55)),
    };
    assert_eq!(settled, Ok(expected));
    // The same call after a lost acknowledgement changes nothing.
    let again = book.settle(day(50), &pending, &events, &ranks).await;
    let expected = Settled {
        left_out,
        next: Some(day(55)),
        ..Settled::default()
    };
    assert_eq!(again, Ok(expected));
    let rows = book.read(day(50)).await.unwrap();
    assert_eq!(rows.len(), 700);
    let working: Vec<_> = rows.iter().filter(|row| row.working).collect();
    let ids: Vec<_> = working
        .iter()
        .map(|row| row.stored.memory.source.id.as_str())
        .collect();
    assert_eq!(ids, ["record:700", "root"]);
    let seen = book.find(day(50), &[reference("record:3")]).await.unwrap();
    let last = LastRank { at: day(45), audit };
    assert_eq!(seen[0].stored.ranked, Some(last));
    assert_eq!(seen[0].stored.usage.exposures, 1);
    assert_eq!(seen[0].stored.memory, backlog[1]);
    let remembered = book.events().await.unwrap();
    let ids = ["root", "record:700", "record:3"].map(|id| format!("run/1#{id}"));
    assert_eq!(remembered, ids.into());
    let habits = book.habits().await.unwrap();
    assert_eq!(habits.len(), 700);
    let used = habits.iter().filter(|(_, _, u)| u.last_used_at.is_some());
    assert_eq!(used.count(), 2);

    // A move that cannot be read back is undone, and the next call finishes.
    admin
        .batch_execute(
            "CREATE FUNCTION garble() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN NEW.payload=jsonb_set(NEW.payload,'{memory,text}','\"x\"'); RETURN NEW; END $$;
             CREATE TRIGGER garble BEFORE UPDATE ON psyche_seat.memories
             FOR EACH ROW WHEN (NEW.source='root') EXECUTE FUNCTION garble()",
        )
        .await
        .unwrap();
    assert!(book.settle(day(55), &[], &[], &[]).await.is_err());
    let kept = book.find(day(55), &[reference("root")]).await.unwrap();
    assert!(kept[0].working && kept[0].stored.memory == old);
    admin
        .batch_execute("DROP TRIGGER garble ON psyche_seat.memories")
        .await
        .unwrap();
    // Ten days after the use, as a new memory stays for ten.
    let settled = book.settle(day(55), &[], &[], &[]).await.unwrap();
    assert_eq!(settled.archived, 2);
    drop_database(&name).await;
    drop_role(&name).await;
}

async fn drop_role(name: &str) {
    pool()
        .get()
        .await
        .unwrap()
        .batch_execute(&format!("DROP ROLE {name}"))
        .await
        .unwrap();
}

// The same database through a login that row-level security applies to.
async fn limited(db: &Pool, name: &str) -> Pool {
    db.get()
        .await
        .unwrap()
        .batch_execute(&format!(
            "CREATE ROLE {name} NOLOGIN NOSUPERUSER NOBYPASSRLS;
             GRANT USAGE ON SCHEMA psyche_seat TO {name};
             GRANT SELECT, UPDATE ON psyche_seat.seats TO {name};
             GRANT SELECT ON psyche_seat.sources TO {name};
             GRANT SELECT, INSERT, UPDATE ON psyche_seat.memories TO {name}"
        ))
        .await
        .unwrap();
    let mut cfg: tokio_postgres::Config = std::env::var("DATABASE_URL").unwrap().parse().unwrap();
    cfg.dbname(name).options(format!("-c role={name}"));
    let pool = Pool::builder(Manager::new(cfg, NoTls)).build().unwrap();
    let active: bool = pool
        .get()
        .await
        .unwrap()
        .query_one("SELECT row_security_active('psyche_seat.memories')", &[])
        .await
        .unwrap()
        .get(0);
    assert!(active);
    pool
}

async fn scope_checks(db: &Pool, expected: i64) {
    let mut conn = db.get().await.unwrap();
    let tx = conn.transaction().await.unwrap();
    let role = format!("memory_reader_{}", std::process::id());
    tx.batch_execute(&format!(
        "CREATE ROLE {role} NOLOGIN NOBYPASSRLS;
        GRANT USAGE ON SCHEMA psyche_seat TO {role};
        GRANT SELECT ON psyche_seat.memories TO {role};
        SET LOCAL ROLE {role}"
    ))
    .await
    .unwrap();
    for (settings, count) in [
        ("SELECT 1", 0),
        (
            r#"SET LOCAL psyche_memory.seat='1'; SET LOCAL psyche_memory.project='shop';
             SET LOCAL psyche_memory.owner='["p","reader","a"]'"#,
            0,
        ),
        ("SET LOCAL psyche_memory.private='yes'", expected),
        ("SET LOCAL psyche_memory.seat='2'", 0),
        (
            "SET LOCAL psyche_memory.seat='1'; SET LOCAL psyche_memory.project='elsewhere'",
            0,
        ),
        (
            r#"SET LOCAL psyche_memory.project='shop'; SET LOCAL psyche_memory.owner='["p","reader","b"]'"#,
            0,
        ),
    ] {
        tx.batch_execute(settings).await.unwrap();
        let n:i64 = tx.query_one("SELECT count(*) FROM psyche_seat.memories WHERE source IN ('root','record:1') AND payload->'memory'->>'text' LIKE 'choose payment%'", &[]).await.unwrap().get(0);
        assert_eq!(n, count);
    }
    tx.rollback().await.unwrap();
}

async fn survives(db: &Pool, live: &Live, owner: &Owner) {
    let book = MemoryBook::new(db, live, 1, owner, "shop", true);
    for _ in 0..2 {
        let hits = book.search(day(200), "payment", 5).await.unwrap();
        assert_eq!(hits.selected.len(), 1);
        assert_eq!(hits.selected[0].source, reference("stay"));
        assert_eq!(hits.audit.len(), 1);
        assert_eq!(hits.audit[0].0, reference("stay"));
        assert!(
            book.read(day(200))
                .await
                .unwrap()
                .iter()
                .all(|row| row.stored.due(day(200)).is_none() && !row.stored.doctor(day(200)))
        );
        let mut next = memory("next", 200);
        next.text = "an unrelated reply".into();
        let left_out = book
            .resume(day(200), &[memory("root", 0)], &next)
            .await
            .unwrap();
        assert_eq!(left_out, [reference("root")]);
        assert!(book.demote(day(200), &memory("root", 0)).await.is_err());
        assert!(
            book.record(day(200), &reference("record:1"), "late", Signal::Exposed)
                .await
                .is_err()
        );
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL 18 with role and database creation"]
async fn scoped_usage_decisions_and_withdrawal_across_an_old_dump() {
    let name = format!("decisions_{}", std::process::id());
    let db = setup(&name).await;
    let guarded = limited(&db, &name).await;
    let live = Live(db.clone());
    let owner = Owner::new("p", "reader", "a").unwrap();
    let book = MemoryBook::new(&guarded, &live, 1, &owner, "shop", true);
    let root = memory("root", 0);
    let mut copy = memory("record:1", 1);
    copy.opening = Opening::Candidate;
    let mut other = memory("root", -30);
    other.text = "older secret payment".into();
    for (seat, project) in [(2, "shop"), (1, "tax")] {
        MemoryBook::new(&guarded, &live, seat, &owner, project, true)
            .resume(day(0), &[], &other)
            .await
            .unwrap();
    }
    book.resume(day(1), std::slice::from_ref(&root), &copy)
        .await
        .unwrap();
    scope_checks(&db, 2).await;
    let public = MemoryBook::new(&guarded, &live, 1, &owner, "shop", false);
    assert!(public.read(day(100)).await.unwrap().is_empty());
    assert!(
        public
            .search(day(100), "payment", 10)
            .await
            .unwrap()
            .audit
            .is_empty()
    );
    assert!(public.demote(day(100), &root).await.is_err());
    let due = async |n| {
        let mut list = book
            .read(day(n))
            .await
            .unwrap()
            .into_iter()
            .filter_map(|e| {
                e.stored
                    .due(day(n))
                    .map(|at| (at, e.stored.memory.source.id))
            })
            .collect::<Vec<_>>();
        list.sort();
        list
    };
    assert!(due(89).await.is_empty());
    assert_eq!(due(90).await, [(day(90), "root".into())]);
    let before = book.search(day(90), "payment", 1).await.unwrap();
    assert_eq!(before.selected, [copy.clone()]);
    book.record(day(90), &root.source, "shown", Signal::Exposed)
        .await
        .unwrap();
    assert_eq!(
        book.search(day(90), "payment", 1).await.unwrap().audit,
        before.audit
    );
    assert_eq!(due(90).await.len(), 1);
    for (id, signal) in [
        Signal::ConfirmedUse,
        Signal::HandoffAttached,
        Signal::HandoffAttached,
        Signal::Decision(Event::Delivered { at: day(90) }),
        Signal::Decision(Event::KeepDeferred),
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("event-{id}");
        for fresh in [true, false] {
            // The second call is a retry after a lost acknowledgement.
            let changed = book.record(day(90), &root.source, &id, signal).await;
            assert_eq!(changed, Ok(fresh));
        }
    }
    assert!(due(103).await.is_empty());
    assert_eq!(due(104).await.len(), 1);
    assert!(
        book.record(
            day(104),
            &copy.source,
            "registered",
            Signal::Decision(Event::Register(Confirmer::Core))
        )
        .await
        .unwrap()
    );
    book.demote(day(104), &root).await.unwrap();
    scope_checks(&db, 2).await;
    let mut stay = memory("stay", 105);
    stay.opening = Opening::None;
    book.resume(day(105), &[], &stay).await.unwrap();
    scope_checks(&db, 2).await;
    let rows = book.read(day(183)).await.unwrap();
    assert_eq!(rows.iter().filter(|e| e.stored.doctor(day(183))).count(), 1);
    let usage = rows
        .iter()
        .find(|r| r.stored.memory == root)
        .unwrap()
        .stored
        .usage;
    assert_eq!(
        (usage.exposures, usage.confirmed, usage.handoffs),
        (1, 1, 2)
    );
    assert_eq!(
        due(194).await,
        [(day(90), "root".into()), (day(194), "record:1".into())]
    );
    let hits = book.search(day(120), "payment", 1).await.unwrap();
    assert_eq!(hits.selected, std::slice::from_ref(&root));
    assert_eq!(hits.audit.len(), 3);
    assert_eq!(hits.audit[0].1.selection, Selection::Selected);
    assert_eq!(hits.audit[0].1.reason.decay, 1);
    assert_eq!(hits.audit[1].1.selection, Selection::ExcludedByBudget);
    // An exact copy of the database from before the withdrawal.
    for pool in [&db, &guarded] {
        pool.retain(|_, _| false);
    }
    let old = format!("{name}_old");
    pool()
        .get()
        .await
        .unwrap()
        .batch_execute(&format!("CREATE DATABASE {old} TEMPLATE {name}"))
        .await
        .unwrap();
    db.get()
        .await
        .unwrap()
        .execute(
            include_str!("../../../storage/migrations/withdraw.sql"),
            &[&1i64, &"root"],
        )
        .await
        .unwrap();
    scope_checks(&db, 0).await;
    survives(&db, &live, &owner).await;
    survives(&guarded, &live, &owner).await;
    let mut cfg: tokio_postgres::Config = std::env::var("DATABASE_URL").unwrap().parse().unwrap();
    cfg.dbname(&old);
    let restored = Pool::builder(Manager::new(cfg, NoTls)).build().unwrap();
    // The copy still contains both private rows. Only the current authority
    // knows about the later withdrawal.
    scope_checks(&restored, 2).await;
    survives(&restored, &live, &owner).await;
    drop_database(&old).await;
    drop_database(&name).await;
    drop_role(&name).await;
}
