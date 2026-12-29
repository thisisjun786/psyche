// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use psyche_storage::links::{
    dependencies::{Error as GraphError, Scope},
    restore_dependencies,
};

const OWNER: Scope<'_> = Scope {
    agent: "alpha",
    holder: "owner",
};
const MILESTONE: Uuid = Uuid::from_u128(1);
const TASK: Uuid = Uuid::from_u128(2);
const REMINDER: Uuid = Uuid::from_u128(3);

// Supply only the pre-0415 tables referenced by its backfill and writers.
// Use the disposable database owner in GRANTs to avoid cluster-wide role changes.
async fn migrate(db: &Client) {
    db.batch_execute(
        "BEGIN;
         CREATE SCHEMA memory;
         CREATE SCHEMA goals;
         CREATE SCHEMA talk;
         CREATE FUNCTION public.lina_current_agent() RETURNS text LANGUAGE sql AS $$ SELECT 'alpha'::text $$;
         CREATE FUNCTION public.lina_current_person() RETURNS text LANGUAGE sql AS $$ SELECT 'owner'::text $$;
         CREATE FUNCTION public.lina_current_holders() RETURNS text[] LANGUAGE sql AS $$ SELECT ARRAY['owner'] $$;
         CREATE FUNCTION public.lina_valid_holder(text) RETURNS bool LANGUAGE sql AS $$ SELECT true $$;
         CREATE FUNCTION public.lina_apply_holder_rls(regclass) RETURNS void LANGUAGE sql AS $$ SELECT $$;
         CREATE TABLE goals.task_deadlines(task_id uuid, follow_up_id uuid, milestone_id uuid, claim_id uuid);
         CREATE TABLE goals.tasks(task_id uuid, goal_id uuid);
         CREATE TABLE goals.goals(goal_id uuid, agent text, conversation_id uuid);
         CREATE TABLE talk.conversations(conversation_id uuid, holder text);
         CREATE TABLE memory.people(person_id bigint, owner boolean);
         CREATE TABLE memory.group_members(person_id bigint, group_id bigint);
         CREATE TABLE memory.pages(page_id bigint PRIMARY KEY, agent_id text, holder text, type text);
         CREATE TABLE memory.lines(line_id bigint PRIMARY KEY, agent_id text, holder text);
         CREATE TABLE memory.milestones(milestone_id uuid PRIMARY KEY, agent_id text, holder text,
             project_page_id bigint, deliverable text, kind text);
         CREATE TABLE memory.claims(claim_id uuid PRIMARY KEY DEFAULT gen_random_uuid(), agent_id text, holder text,
             milestone_id uuid, due_at timestamptz, due_date date, zone text, source_key text,
             replaced_by uuid, recorded_at timestamptz, replaced_at timestamptz);
         CREATE TABLE memory.claim_evidence(claim_id uuid, line_id bigint REFERENCES memory.lines ON DELETE CASCADE,
             agent_id text, holder text, origin_key text);"
    ).await.unwrap();
    db.batch_execute(
        &include_str!("../../postgres/migrations/0415_memory_impact.sql")
            .replace(" lina_app", " CURRENT_USER"),
    )
    .await
    .unwrap();
    db.batch_execute(
        "CREATE TRIGGER forget_unsupported_claims AFTER DELETE ON memory.claim_evidence
             REFERENCING OLD TABLE AS lost FOR EACH STATEMENT EXECUTE FUNCTION memory.forget_unsupported_claims();
         COMMIT;"
    ).await.unwrap();
}

async fn setup(db: &Client) {
    migrate(db).await;
    db.batch_execute(
        "INSERT INTO memory.pages VALUES (1,'alpha','owner','project');
         INSERT INTO memory.lines VALUES (1,'alpha','owner'),(2,'alpha','owner');
         INSERT INTO memory.milestones VALUES ('00000000-0000-0000-0000-000000000001','alpha','owner',1,'ship','demo');"
    ).await.unwrap();
    correct(db, 1).await;
    db.query_one(
        "SELECT memory.depend('task',$1,'milestone',$2,NULL)",
        &[&TASK, &MILESTONE],
    )
    .await
    .unwrap();
    db.query_one(
        "SELECT memory.depend('reminder',$1,'task',$2,NULL)",
        &[&REMINDER, &TASK],
    )
    .await
    .unwrap();
}

async fn correct(db: &Client, line: i64) -> Uuid {
    db.query_one("SELECT claim FROM memory.correct_milestone($1,NULL,'2030-01-01'::date + $2::bigint::integer,
        NULL,$2,'evidence',$2::bigint::text)", &[&MILESTONE, &line]).await.unwrap().get(0)
}

// Terminate only this test's connection. Reopening it cannot recover state
// from that backend or issue a graceful shutdown on its behalf.
async fn crash_and_reconnect(db: Client) -> Client {
    let row = db
        .query_one("SELECT current_database()::text,pg_backend_pid()", &[])
        .await
        .unwrap();
    let mut cfg: Config = env::var("PSYCHE_RECOVERY_TEST_URL")
        .unwrap()
        .parse()
        .unwrap();
    let fresh = connect(cfg.dbname(row.get::<_, &str>(0))).await;
    let stopped: bool = fresh
        .query_one(
            "SELECT pg_terminate_backend($1,5000)",
            &[&row.get::<_, i32>(1)],
        )
        .await
        .unwrap()
        .get(0);
    assert!(stopped);
    fresh
}

#[tokio::test]
async fn exact_uses_and_durable_scope_quarantine() {
    databases(|mut db, _, _| async move {
        setup(&db).await;
        // The same input ID can feed two tasks and the same UUID can name a different kind.
        db.query_one(
            "SELECT memory.depend('task',$1,'milestone',$1,NULL)",
            &[&MILESTONE],
        )
        .await
        .unwrap();
        db.batch_execute(
            "INSERT INTO memory.graph_scopes(agent_id,holder)
            VALUES ('beta','owner'),('alpha','roster:2')",
        )
        .await
        .unwrap();
        let others = [
            Scope {
                agent: "beta",
                ..OWNER
            },
            Scope {
                holder: "roster:2",
                ..OWNER
            },
        ];
        for scope in others {
            scope.rebuild(&mut db).await.unwrap();
        }
        for damage in [
            "DELETE FROM psyche_links.edges WHERE consumer_kind='reminder'",
            "UPDATE psyche_links.edges SET consumer_id=CASE
                WHEN consumer_id='00000000-0000-0000-0000-000000000001'
                THEN '00000000-0000-0000-0000-000000000002'::uuid
                ELSE '00000000-0000-0000-0000-000000000001'::uuid END WHERE consumer_kind='task'",
            "UPDATE psyche_links.edges SET input_kind='task' WHERE consumer_kind='task'",
            "UPDATE psyche_links.edges SET field='due' WHERE consumer_kind='reminder'",
        ] {
            OWNER.rebuild(&mut db).await.unwrap();
            let trace = OWNER.trace(&mut db, "milestone", MILESTONE).await.unwrap();
            assert!(trace.projected);
            assert_eq!(trace.sequence, 4);
            let mut ids: Vec<_> = trace.dependencies.iter().map(|e| e.consumer_id).collect();
            ids.sort();
            assert_eq!(ids, [MILESTONE, TASK, REMINDER]);
            db.batch_execute(damage).await.unwrap();
            let fallback = OWNER.trace(&mut db, "milestone", MILESTONE).await.unwrap();
            assert!(!fallback.projected);
            assert_eq!(fallback.dependencies, trace.dependencies);
            db = crash_and_reconnect(db).await;
            assert!(!OWNER.trace(&mut db, "task", TASK).await.unwrap().projected);
            for scope in others {
                let trace = scope.trace(&mut db, "milestone", MILESTONE).await.unwrap();
                assert!(trace.projected && trace.dependencies.is_empty());
            }
        }
    })
    .await;
}

#[tokio::test]
async fn replay_correction_and_only_evidence_removal_across_audit() {
    databases(|mut db, _, _| async move {
        setup(&db).await;
        let build = OWNER.snapshot(&mut db).await.unwrap();
        let claim = correct(&db, 2).await;
        assert_eq!(build.audit(&mut db).await.unwrap(), 4);
        assert_eq!(build.audit(&mut db).await.unwrap(), 4);
        db.batch_execute("DELETE FROM memory.lines WHERE line_id=2")
            .await
            .unwrap();
        assert_eq!(build.publish(&mut db).await.unwrap(), 5);
        let gone = OWNER.trace(&mut db, "claim", claim).await.unwrap();
        assert!(gone.projected && gone.dependencies.is_empty());
        let kept = OWNER.trace(&mut db, "milestone", MILESTONE).await.unwrap();
        assert!(kept.projected);
        assert_eq!(kept.dependencies.len(), 2);
    })
    .await;
}

#[tokio::test]
async fn corrupt_event_or_unrelated_inventory_prevents_switch() {
    databases(|mut db, _, _| async move {
        setup(&db).await;
        OWNER.rebuild(&mut db).await.unwrap();
        let build = OWNER.snapshot(&mut db).await.unwrap();
        correct(&db, 2).await;
        db.batch_execute("UPDATE memory.graph_events SET changes=changes||changes WHERE seq=4")
            .await
            .unwrap();
        assert!(matches!(
            build.publish(&mut db).await,
            Err(GraphError::Mismatch)
        ));
        assert!(
            !OWNER
                .trace(&mut db, "milestone", MILESTONE)
                .await
                .unwrap()
                .projected
        );
        db.batch_execute("UPDATE memory.graph_events SET changes=changes-3-2 WHERE seq=4")
            .await
            .unwrap();
        OWNER.rebuild(&mut db).await.unwrap();
        let build = OWNER.snapshot(&mut db).await.unwrap();
        db.batch_execute("DELETE FROM psyche_links.edges WHERE input_kind='claim'")
            .await
            .unwrap();
        assert!(matches!(
            build.publish(&mut db).await,
            Err(GraphError::Mismatch)
        ));
        OWNER.rebuild(&mut db).await.unwrap();
        let before_gap = OWNER.trace(&mut db, "milestone", MILESTONE).await.unwrap();
        assert!(before_gap.projected);
        db.batch_execute("DELETE FROM memory.graph_events WHERE seq=2")
            .await
            .unwrap();
        assert!(matches!(
            OWNER.rebuild(&mut db).await,
            Err(GraphError::Mismatch)
        ));
        let after_gap = OWNER.trace(&mut db, "milestone", MILESTONE).await.unwrap();
        assert!(!after_gap.projected);
        assert_eq!(after_gap.dependencies, before_gap.dependencies);
    })
    .await;
}

#[tokio::test]
async fn restore_switch_and_cleanup_fence_stale_writers() {
    databases(|mut db, _, _| async move {
        setup(&db).await;
        OWNER.rebuild(&mut db).await.unwrap();
        let old: Uuid = db
            .query_one("SELECT epoch FROM memory.graph_scopes", &[])
            .await
            .unwrap()
            .get(0);
        let stale = OWNER.snapshot(&mut db).await.unwrap();
        stale.audit(&mut db).await.unwrap();
        // Simulate losing the connection just before publication. Corrupt
        // only the pending build so serving it instead of the old one fails.
        db.batch_execute(
            "DELETE FROM psyche_links.edges WHERE build IN (
            SELECT g.id FROM psyche_links.generations g JOIN memory.graph_scopes s
            USING(agent_id,holder,epoch) WHERE g.generation>s.generation)",
        )
        .await
        .unwrap();
        db = crash_and_reconnect(db).await;
        assert!(OWNER.trace(&mut db, "task", TASK).await.unwrap().projected);
        let tx = db.transaction().await.unwrap();
        restore_dependencies(&tx).await.unwrap();
        tx.commit().await.unwrap();
        db = crash_and_reconnect(db).await;
        let fresh: Uuid = db
            .query_one("SELECT epoch FROM memory.graph_scopes", &[])
            .await
            .unwrap()
            .get(0);
        assert_ne!(old, fresh);
        assert!(OWNER.trace(&mut db, "task", TASK).await.unwrap().projected);
        // The prior epoch contains a candidate at the exact same sequence
        // and generation. It must be fenced even before physical deletion.
        assert!(matches!(
            stale.publish(&mut db).await,
            Err(GraphError::Retired)
        ));
        db.batch_execute(
            "CREATE FUNCTION psyche_links.interrupt() RETURNS trigger LANGUAGE plpgsql AS
            $$ BEGIN RAISE EXCEPTION 'cleanup interrupted'; END $$;
            CREATE TRIGGER interrupt AFTER DELETE ON psyche_links.generations
            FOR EACH ROW EXECUTE FUNCTION psyche_links.interrupt()",
        )
        .await
        .unwrap();
        assert!(matches!(
            OWNER.cleanup(&mut db).await,
            Err(GraphError::Postgres(_))
        ));
        db = crash_and_reconnect(db).await;
        db.batch_execute("DROP TRIGGER interrupt ON psyche_links.generations")
            .await
            .unwrap();
        assert!(OWNER.trace(&mut db, "task", TASK).await.unwrap().projected);
        assert_eq!(OWNER.cleanup(&mut db).await.unwrap(), 2);
        assert_eq!(OWNER.cleanup(&mut db).await.unwrap(), 0);
        assert!(matches!(
            stale.publish(&mut db).await,
            Err(GraphError::Retired)
        ));
        assert_eq!(
            db.query_one("SELECT count(*) FROM psyche_links.generations", &[])
                .await
                .unwrap()
                .get::<_, i64>(0),
            1
        );
        assert!(
            OWNER
                .trace(&mut db, "milestone", MILESTONE)
                .await
                .unwrap()
                .projected
        );
    })
    .await;
}

#[tokio::test]
async fn initial_load_and_live_replay_preserve_distinct_uses_and_descriptions() {
    databases(|mut db, _, _| async move {
        setup(&db).await;
        let claim: Uuid = db
            .query_one("SELECT claim_id FROM memory.claims", &[])
            .await
            .unwrap()
            .get(0);
        let first = OWNER.trace(&mut db, "claim", claim).await.unwrap();
        assert!(first.projected);
        assert_eq!(first.dependencies.len(), 3);
        db.query_one(
            "SELECT memory.depend('task',$1,'milestone',NULL,
            jsonb_build_object('page_id',1,'deliverable','ship','kind','demo'))",
            &[&TASK],
        )
        .await
        .unwrap();
        let next = correct(&db, 2).await;
        let trace = OWNER.trace(&mut db, "claim", next).await.unwrap();
        assert!(trace.projected);
        assert_eq!(trace.sequence, 5);
        assert_eq!(trace.dependencies.len(), 4);
        assert_eq!(
            trace
                .dependencies
                .iter()
                .filter(|e| e.consumer_id == TASK)
                .count(),
            2
        );
        assert_eq!(
            trace
                .dependencies
                .iter()
                .filter(|e| e.input_id.is_none())
                .count(),
            1
        );
        let old = OWNER.trace(&mut db, "claim", claim).await.unwrap();
        assert!(old.projected && old.dependencies.is_empty());

        // Lose the disposable store. The caller still gets the original uses.
        db.batch_execute("DROP TABLE psyche_links.edges")
            .await
            .unwrap();
        let fallback = OWNER.trace(&mut db, "claim", next).await.unwrap();
        assert!(!fallback.projected);
        assert_eq!(fallback.dependencies, trace.dependencies);
        OWNER.rebuild(&mut db).await.unwrap();
        assert!(OWNER.trace(&mut db, "claim", next).await.unwrap().projected);
    })
    .await;
}

#[tokio::test]
async fn archive_restores_original_dependencies_under_a_new_epoch_without_projection_tables() {
    databases(|mut source, mut target, dir| async move {
        let (ledger, files, _) = seed(&mut source, &dir).await;
        setup(&source).await;
        migrate(&target).await;
        OWNER.rebuild(&mut source).await.unwrap();
        let old: Uuid = source
            .query_one("SELECT epoch FROM memory.graph_scopes", &[])
            .await
            .unwrap()
            .get(0);
        // A damaged disposable copy is not needed to recover this installation.
        source
            .batch_execute("DELETE FROM psyche_links.edges")
            .await
            .unwrap();
        let plan = Plan::new(&[
            ("app.chat", Role::Conversation),
            ("app.permissions", Role::Permission),
            ("app.work", Role::Unfinished),
            ("app.dates", Role::Schedule),
            ("memory.pages", Role::Original),
            ("memory.lines", Role::Original),
            ("memory.milestones", Role::Original),
            ("memory.claims", Role::Original),
            ("memory.claim_evidence", Role::Original),
            ("memory.graph_scopes", Role::Original),
            ("memory.dependencies", Role::Original),
            ("memory.graph_events", Role::Original),
            ("memory.impact_runs", Role::Original),
            ("memory.impact_captures", Role::Original),
        ])
        .unwrap();
        let set = dir.0.join("set");
        plan.capture(&mut source, &files, &set, &ledger)
            .await
            .unwrap();
        plan.restore(&mut target, &set, &dir.0.join("out"), &ledger)
            .await
            .unwrap();
        let restored = target
            .query_one(
                "SELECT epoch,quarantined_at IS NULL FROM memory.graph_scopes",
                &[],
            )
            .await
            .unwrap();
        assert_ne!(restored.get::<_, Uuid>(0), old);
        assert!(restored.get::<_, bool>(1));
        let trace = OWNER
            .trace(&mut target, "milestone", MILESTONE)
            .await
            .unwrap();
        assert!(trace.projected);
        assert_eq!(trace.sequence, 3);
        assert_eq!(trace.dependencies.len(), 2);
    })
    .await;
}
