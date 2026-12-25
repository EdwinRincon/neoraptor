//! Gate A: after an operator closes a run's capture, the database refuses any
//! further capture for that run (docs/m1-protocol.md#closing-a-runs-capture).

mod common;

use common::{
    TestEnv, seed_attempt_chain, seed_deployment_identity, seed_operator, seed_run, sqlstate,
    start_env,
};
use sqlx::PgExecutor;
use uuid::Uuid;

struct Ctx {
    env: TestEnv,
    operator_id: Uuid,
    tenant: (Uuid, Uuid),
}

/// A run with an attempt, an accounting row, and one empty staging artifact.
#[derive(Clone, Copy)]
struct Capture {
    run_id: Uuid,
    attempt_id: Uuid,
    artifact_id: Uuid,
}

impl Ctx {
    async fn new() -> Self {
        let env = start_env().await;
        let operator_id = seed_operator(&env).await;
        let tenant = seed_deployment_identity(&env).await;
        Self {
            env,
            operator_id,
            tenant,
        }
    }

    async fn capture(&self) -> Capture {
        let run_id = seed_run(&self.env, self.operator_id, self.tenant.0, self.tenant.1).await;
        let attempt_id = seed_attempt_chain(&self.env, run_id, self.operator_id)
            .await
            .attempt_id;
        sqlx::query(
            "INSERT INTO neoraptor.run_capture_accounting \
             (run_id, capture_limit, reserved_bytes, retained_bytes, updated_at) \
             VALUES ($1, 100, 10, 0, now())",
        )
        .bind(run_id)
        .execute(&self.env.control)
        .await
        .expect("seed accounting");
        let capture = Capture {
            run_id,
            attempt_id,
            artifact_id: Uuid::now_v7(),
        };
        self.insert_artifact(capture)
            .await
            .expect("seed staging artifact");
        capture
    }

    async fn insert_artifact(&self, c: Capture) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO neoraptor.evidence_artifacts \
             (id, run_id, attempt_id, lifecycle, max_retained_bytes, reserved_bytes, \
              retained_bytes, content_type, http_status, created_at) \
             VALUES ($1, $2, $3, 'staging', 10, 10, 0, 'text/plain', 200, now())",
        )
        .bind(c.artifact_id)
        .bind(c.run_id)
        .bind(c.attempt_id)
        .execute(&self.env.ingestion)
        .await
        .map(|_| ())
    }

    async fn close(&self, c: Capture) {
        close(&self.env.control, c.run_id, self.operator_id, 1)
            .await
            .expect("close the run's capture");
    }

    async fn counters(&self, c: Capture) -> (i64, i64) {
        sqlx::query_as(
            "SELECT reserved_bytes, retained_bytes FROM neoraptor.run_capture_accounting \
             WHERE run_id = $1",
        )
        .bind(c.run_id)
        .fetch_one(&self.env.control)
        .await
        .expect("read counters")
    }
}

async fn close(
    executor: impl PgExecutor<'_>,
    run_id: Uuid,
    operator_id: Uuid,
    sequence: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO neoraptor.run_events \
         (id, run_id, event_sequence, schema_version, kind, actor, actor_operator_id, \
          actor_reference, payload, recorded_at) \
         VALUES ($1, $2, $3, 1, 'capture_closed_unverified', 'operator', $4, 'test', \
                 '{}'::jsonb, now())",
    )
    .bind(Uuid::now_v7())
    .bind(run_id)
    .bind(sequence)
    .bind(operator_id)
    .execute(executor)
    .await
    .map(|_| ())
}

async fn reserve(executor: impl PgExecutor<'_>, run_id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE neoraptor.run_capture_accounting \
         SET reserved_bytes = reserved_bytes + 10, updated_at = now() WHERE run_id = $1",
    )
    .bind(run_id)
    .execute(executor)
    .await
    .map(|_| ())
}

/// The closure trigger's own error, not another rule that shares its SQLSTATE.
fn assert_capture_closed(err: &sqlx::Error) {
    assert_eq!(sqlstate(err), "22023", "{err}");
    assert!(err.to_string().contains("capture is closed"), "{err}");
}

#[tokio::test]
async fn a_closed_run_rejects_a_reservation() {
    let ctx = Ctx::new().await;
    let c = ctx.capture().await;
    let before = ctx.counters(c).await;
    ctx.close(c).await;
    let err = reserve(&ctx.env.ingestion, c.run_id)
        .await
        .expect_err("a closed run must reject a reservation");
    assert_capture_closed(&err);
    assert_eq!(ctx.counters(c).await, before);
}

#[tokio::test]
async fn a_closed_run_rejects_a_new_artifact() {
    let ctx = Ctx::new().await;
    let c = ctx.capture().await;
    ctx.close(c).await;
    let another = Capture {
        artifact_id: Uuid::now_v7(),
        ..c
    };
    let err = ctx
        .insert_artifact(another)
        .await
        .expect_err("a closed run must reject an artifact");
    assert_capture_closed(&err);
}

#[tokio::test]
async fn a_closed_run_rejects_a_chunk() {
    let ctx = Ctx::new().await;
    let c = ctx.capture().await;
    ctx.close(c).await;
    let err = sqlx::query(
        "INSERT INTO neoraptor.artifact_chunks \
         (run_id, artifact_id, chunk_number, chunk_bytes, byte_count, created_at) \
         VALUES ($1, $2, 0, '\\x00', 1, now())",
    )
    .bind(c.run_id)
    .bind(c.artifact_id)
    .execute(&ctx.env.ingestion)
    .await
    .expect_err("a closed run must reject a chunk");
    assert_capture_closed(&err);
}

#[tokio::test]
async fn a_closed_run_rejects_finalization() {
    let ctx = Ctx::new().await;
    let c = ctx.capture().await;
    ctx.close(c).await;
    let err = sqlx::query(
        "UPDATE neoraptor.evidence_artifacts \
         SET lifecycle = 'finalized', capture_completeness = 'complete', reserved_bytes = 0, \
             retained_digest = 'deadbeef', finalized_at = now() \
         WHERE id = $1",
    )
    .bind(c.artifact_id)
    .execute(&ctx.env.ingestion)
    .await
    .expect_err("a closed run must reject finalization");
    assert_capture_closed(&err);

    let lifecycle: String = sqlx::query_scalar(
        "SELECT lifecycle::text FROM neoraptor.evidence_artifacts WHERE id = $1",
    )
    .bind(c.artifact_id)
    .fetch_one(&ctx.env.control)
    .await
    .expect("read lifecycle");
    assert_eq!(lifecycle, "staging");
}

#[tokio::test]
async fn a_closed_run_accepts_an_unavailable_observation() {
    let ctx = Ctx::new().await;
    let c = ctx.capture().await;
    ctx.close(c).await;
    let event_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO neoraptor.run_events \
         (id, run_id, event_sequence, schema_version, kind, actor, actor_reference, attempt_id, \
          payload, recorded_at) \
         VALUES ($1, $2, 2, 1, 'observation_recorded', 'worker_report', 'test', $3, \
                 '{}'::jsonb, now())",
    )
    .bind(event_id)
    .bind(c.run_id)
    .bind(c.attempt_id)
    .execute(&ctx.env.ingestion)
    .await
    .expect("record the observation event");
    sqlx::query(
        "INSERT INTO neoraptor.attempt_observations \
         (id, run_id, attempt_id, availability, reason_code, event_id, recorded_at) \
         VALUES ($1, $2, $3, 'unavailable', 'integrity_failure', $4, now())",
    )
    .bind(Uuid::now_v7())
    .bind(c.run_id)
    .bind(c.attempt_id)
    .bind(event_id)
    .execute(&ctx.env.ingestion)
    .await
    .expect("a closed run still accepts an unavailable observation");
}

#[tokio::test]
async fn closing_one_run_does_not_affect_another() {
    let ctx = Ctx::new().await;
    let closed = ctx.capture().await;
    let open = ctx.capture().await;
    ctx.close(closed).await;
    reserve(&ctx.env.ingestion, open.run_id)
        .await
        .expect("another run can still reserve");
    assert_eq!(ctx.counters(open).await, (20, 0));
}

#[tokio::test]
async fn a_second_closure_is_rejected() {
    let ctx = Ctx::new().await;
    let c = ctx.capture().await;
    ctx.close(c).await;
    let err = close(&ctx.env.control, c.run_id, ctx.operator_id, 2)
        .await
        .expect_err("a run's capture closes once");
    assert_eq!(sqlstate(&err), "23505", "{err}");
}

#[tokio::test]
async fn a_reservation_racing_a_closure_waits_and_is_rejected() {
    let ctx = Ctx::new().await;
    let c = ctx.capture().await;
    let before = ctx.counters(c).await;

    let mut closing = ctx.env.control.begin().await.expect("begin closure");
    close(&mut *closing, c.run_id, ctx.operator_id, 1)
        .await
        .expect("close without committing");

    let pool = ctx.env.ingestion.clone();
    let reservation = tokio::spawn(async move { reserve(&pool, c.run_id).await });
    // Commit only once the reservation waits, or has wrongly finished.
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE usename = 'neoraptor_ingestion' AND wait_event_type = 'Lock'",
        )
        .fetch_one(&ctx.env.migrator)
        .await
        .expect("read pg_stat_activity");
        if waiting > 0 || reservation.is_finished() {
            break;
        }
    }
    assert!(!reservation.is_finished(), "the reservation did not wait");
    closing.commit().await.expect("commit closure");

    let err = reservation
        .await
        .expect("reservation task")
        .expect_err("a reservation must not follow a closure");
    assert_capture_closed(&err);
    assert_eq!(ctx.counters(c).await, before);
}
