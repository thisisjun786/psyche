// SPDX-License-Identifier: AGPL-3.0-only
#[path = "safety/conversation.rs"]
mod conversation;
#[path = "safety/midturn.rs"]
mod midturn;
#[path = "safety/postgres.rs"]
mod postgres;
#[path = "safety/recall.rs"]
mod recall;
mod support;

use conversation::Core;
use psys_storage::{large_files::LargeFiles, recovery::Ledger};

#[tokio::test]
#[ignore = "requires PSYCHE_RECOVERY_TEST_URL for disposable local PostgreSQL 18 with pgvector"]
async fn old_snapshot_cannot_revive_a_withdrawn_message() {
    postgres::databases(|mut source, mut target| async move {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let log = Ledger::create(root).unwrap();
        log.enroll(&mut source.db).await.unwrap();
        let plan = postgres::plan();
        plan.protect_copies(&mut source.db).await.unwrap();

        let live = Core::new(root.join("live"), &source.url, root, &log);
        let seq = live.record().await;
        live.delegate("before", true);
        live.delegate_remembered_text();
        live.add_card().await;
        let world = source.world().await;
        source.index(live.approved()).await;
        source.check(true, &world).await;

        // The conversation is in the archive. Pair it with the files beside it,
        // which include the binding of the seat.
        let restored = Core::new(root.join("restored"), &target.url, root, &log);
        live.snapshot_into(&restored);
        let before = live.entries("source");
        let archive = root.join("archive");
        let files = LargeFiles::built_in(root.join("files"));
        plan.capture(&mut source.db, &files, &archive, &log)
            .await
            .unwrap();

        live.reject_unlogged_forget(seq);
        source.check(true, &world).await;
        // A product trigger that silently skips one deletion must abort
        // the entire withdrawal, including erasure of the engine record.
        source
            .db
            .batch_execute(
                "CREATE FUNCTION app.keep_copy() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN RETURN NULL; END; $$;
             CREATE TRIGGER keep_copy BEFORE DELETE ON app.embeddings
             FOR EACH ROW EXECUTE FUNCTION app.keep_copy()",
            )
            .await
            .unwrap();
        live.reject_uncommitted_forget(seq);
        source.check(true, &world).await;
        source
            .db
            .batch_execute("DROP TRIGGER keep_copy ON app.embeddings")
            .await
            .unwrap();
        live.forget(seq);
        live.reopen(seq);
        source.check_conversations().await;
        source.check(false, &world).await;
        source.check_archive_rows().await;
        source.reject_late_copy().await;

        let log = Ledger::open(root, log.checkpoint().unwrap()).unwrap();
        let review = plan
            .restore(&mut target.db, &archive, &root.join("out"), &log)
            .await
            .unwrap();
        target.check(false, &world).await;
        target.check_archive_rows().await;
        plan.protect_copies(&mut target.db).await.unwrap();
        target.reject_late_copy().await;
        log.confirm(review).unwrap();
        // The conversation came back as it was. The ledger still knows what was
        // withdrawn, and the next opening applies it.
        assert_eq!(restored.entries("source"), before);
        restored.reopen(seq);
        target.check_conversations().await;
    })
    .await;
}
