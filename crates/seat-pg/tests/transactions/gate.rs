// SPDX-License-Identifier: AGPL-3.0-only
use crate::{ENGINE, PostgresSeat, client, config, name};
use psyche_outlets::commit::Commit;
use tokio::time::{Duration, timeout};
use tokio_postgres::Client;

pub struct Gate {
    pub seats: [PostgresSeat; 3],
    db: Client,
    id: i64,
    first: i32,
    second: i32,
}

impl Gate {
    pub async fn new() -> Self {
        let fixture = name("transactions");
        let reader = PostgresSeat::open(config(), &fixture).await.unwrap();
        reader.start(ENGINE).await.unwrap();
        let db = client().await;
        let id: i64 = db
            .query_one(
                "SELECT id FROM psyche_seat.seats WHERE name=$1",
                &[&fixture],
            )
            .await
            .unwrap()
            .get(0);
        let writer = async |suffix: &str| {
            let app = format!("seat_gate_{id}_{suffix}");
            let mut cfg = config();
            cfg.application_name(&app);
            let seat = PostgresSeat::open(cfg, &fixture).await.unwrap();
            let pid = db
                .query_one(
                    "SELECT pid FROM pg_stat_activity WHERE application_name=$1
                     AND datname=current_database() AND usename=current_user",
                    &[&app],
                )
                .await
                .unwrap()
                .get(0);
            (seat, pid)
        };
        let (a, first) = writer("a").await;
        let (b, second) = writer("b").await;
        // Stop only this fixture, after all writes but before COMMIT can reply.
        db.batch_execute(&format!(
            "CREATE FUNCTION psyche_seat.gate_{id}() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 PERFORM pg_advisory_xact_lock(72191, pg_backend_pid());
                 RETURN NULL;
             END; $$;
             CREATE CONSTRAINT TRIGGER gate_{id} AFTER UPDATE ON psyche_seat.seats
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
             WHEN (NEW.id={id} AND (OLD.last_record<>NEW.last_record OR OLD.last_fall<>NEW.last_fall))
             EXECUTE FUNCTION psyche_seat.gate_{id}()"
        ))
        .await
        .unwrap();
        Self {
            seats: [a, b, reader],
            db,
            id,
            first,
            second,
        }
    }

    pub async fn remove(self) {
        let id = self.id;
        self.db
            .batch_execute(&format!(
                "DROP TRIGGER gate_{id} ON psyche_seat.seats;
                 DROP FUNCTION psyche_seat.gate_{id}()"
            ))
            .await
            .unwrap();
    }

    async fn lock(&self, pid: i32) {
        self.db
            .query_one("SELECT pg_advisory_lock(72191, $1)", &[&pid])
            .await
            .unwrap();
    }

    async fn release(&self, pid: i32) {
        let released: bool = self
            .db
            .query_one("SELECT pg_advisory_unlock(72191, $1)", &[&pid])
            .await
            .unwrap()
            .get(0);
        assert!(released);
    }

    async fn blocked(&self, pid: i32, by: Option<i32>) {
        loop {
            let blocked: bool = self
                .db
                .query_one(
                    "SELECT COALESCE($2, pg_backend_pid()) = ANY(pg_blocking_pids($1))",
                    &[&pid, &by],
                )
                .await
                .unwrap()
                .get(0);
            if blocked {
                return;
            }
            tokio::task::yield_now().await;
        }
    }

    pub async fn interrupt<T>(&self, commit: impl Future<Output = T>) -> T {
        timeout(Duration::from_secs(15), async {
            self.lock(self.first).await;
            let (result, ()) = tokio::join!(commit, async {
                self.blocked(self.first, None).await;
                let terminated: bool = self
                    .db
                    .query_one(
                        "SELECT pg_terminate_backend(pid, 5000) FROM pg_stat_activity
                         WHERE pid=$1 AND application_name=$2 AND query LIKE 'COMMIT%'
                         AND datname=current_database() AND usename=current_user
                         AND pg_backend_pid() = ANY(pg_blocking_pids(pid))",
                        &[&self.first, &format!("seat_gate_{}_a", self.id)],
                    )
                    .await
                    .unwrap()
                    .get(0);
                assert!(terminated);
                self.release(self.first).await;
            });
            result
        })
        .await
        .expect("writer did not reach COMMIT")
    }

    // The second writer must queue behind the first, then reach its own
    // deferred trigger. A refused second write has no trigger or middle page.
    pub async fn race<A, B, C>(
        &self,
        first: impl Future<Output = A>,
        second: impl Future<Output = B>,
        before: impl Future<Output = ()>,
        between: Option<impl Future<Output = C>>,
    ) -> (A, B, Option<C>) {
        timeout(Duration::from_secs(15), async {
            self.lock(self.first).await;
            self.lock(self.second).await;
            let (a, (b, page)) = tokio::join!(first, async {
                self.blocked(self.first, None).await;
                tokio::join!(second, async {
                    self.blocked(self.second, Some(self.first)).await;
                    before.await;
                    self.release(self.first).await;
                    let page = if let Some(read) = between {
                        self.blocked(self.second, None).await;
                        Some(read.await)
                    } else {
                        None
                    };
                    self.release(self.second).await;
                    page
                })
            });
            (a, b, page)
        })
        .await
        .expect("writers did not reach the expected lock and commit boundaries")
    }
}
