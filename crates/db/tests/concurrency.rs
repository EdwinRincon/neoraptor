//! Gate A: concurrency — the execution slot, `run_events` sequence append,
//! and `run_capture_accounting` reservations are all serialization claims
//! in docs/m1-protocol.md; this exercises two parallel transactions against
//! each.

mod common;

use common::{
    seed_attempt_chain, seed_deployment_identity, seed_operator, seed_run, sqlstate, start_env,
};
use uuid::Uuid;

/// Two concurrent attempts to occupy the singleton execution slot: exactly
/// one atomic conditional UPDATE must succeed (rows_affected = 1), the
/// other must affect zero rows, never both.
#[tokio::test]
async fn only_one_concurrent_claim_occupies_the_execution_slot() {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;
    let chain = seed_attempt_chain(&env, run_id, operator_id).await;

    let claim = |attempt_id: Uuid| {
        let pool = env.control.clone();
        async move {
            sqlx::query(
                "UPDATE neoraptor.deployment_execution_slot \
                 SET active_attempt_id = $1, updated_at = now() \
                 WHERE slot_id = 1 AND active_attempt_id IS NULL",
            )
            .bind(attempt_id)
            .execute(&pool)
            .await
            .expect("claim attempt")
            .rows_affected()
        }
    };

    let (a, b) = tokio::join!(claim(chain.attempt_id), claim(chain.attempt_id));
    assert_eq!(
        a + b,
        1,
        "exactly one concurrent claim must occupy the slot, got a={a} b={b}"
    );
}

/// Two concurrent `run_events` inserts at the same `(run_id, event_sequence)`
/// must not both succeed: the composite UNIQUE constraint is the
/// expected-revision check docs/m1-protocol.md requires.
#[tokio::test]
async fn concurrent_inserts_at_the_same_event_sequence_do_not_both_succeed() {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;

    let insert_at_sequence_one = || {
        let pool = env.control.clone();
        async move {
            sqlx::query(
                "INSERT INTO neoraptor.run_events \
                 (id, run_id, event_sequence, schema_version, kind, actor, actor_operator_id, \
                  actor_reference, payload, recorded_at) \
                 VALUES ($1, $2, 1, 1, 'run_created', 'operator', $3, 'test', '{}'::jsonb, now())",
            )
            .bind(Uuid::new_v4())
            .bind(run_id)
            .bind(operator_id)
            .execute(&pool)
            .await
        }
    };

    let (a, b) = tokio::join!(insert_at_sequence_one(), insert_at_sequence_one());
    let successes = [&a, &b].iter().filter(|r| r.is_ok()).count();
    assert_eq!(
        successes, 1,
        "exactly one insert at a given sequence must succeed"
    );

    let failure = if a.is_err() { a } else { b };
    assert_eq!(
        common::sqlstate(&failure.unwrap_err()),
        "23505",
        "the loser must fail with unique_violation"
    );
}

/// Two concurrent reservations against `run_capture_accounting` must never
/// let `reserved_bytes + retained_bytes` exceed `capture_limit`, even though
/// each check-then-update is expressed as one atomic UPDATE statement
/// (never a separate read followed by a write).
#[tokio::test]
async fn concurrent_reservations_never_exceed_the_capture_limit() {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;

    sqlx::query(
        "INSERT INTO neoraptor.run_capture_accounting (run_id, capture_limit, reserved_bytes, retained_bytes, updated_at) \
         VALUES ($1, 100, 0, 0, now())",
    )
    .bind(run_id)
    .execute(&env.control)
    .await
    .expect("seed run_capture_accounting");

    let reserve = |amount: i64| {
        // neoraptor_ingestion, not neoraptor_control, holds UPDATE on this
        // table per the privilege matrix.
        let pool = env.ingestion.clone();
        async move {
            sqlx::query(
                "UPDATE neoraptor.run_capture_accounting \
                 SET reserved_bytes = reserved_bytes + $2, updated_at = now() \
                 WHERE run_id = $1 AND reserved_bytes + retained_bytes + $2 <= capture_limit",
            )
            .bind(run_id)
            .bind(amount)
            .execute(&pool)
            .await
            .expect("reserve")
            .rows_affected()
        }
    };

    // Two concurrent reservations of 60 each against a limit of 100: both
    // succeeding would overshoot the cap, so at most one may win.
    let (a, b) = tokio::join!(reserve(60), reserve(60));
    assert!(
        a + b <= 1,
        "at most one 60-byte reservation may succeed against a 100-byte cap, got a={a} b={b}"
    );

    let reserved: i64 = sqlx::query_scalar(
        "SELECT reserved_bytes FROM neoraptor.run_capture_accounting WHERE run_id = $1",
    )
    .bind(run_id)
    .fetch_one(&env.control)
    .await
    .expect("read reserved_bytes");
    assert!(
        reserved <= 100,
        "reserved_bytes must never exceed capture_limit, got {reserved}"
    );
}

/// A chunk insert that races finalization must wait for it and then be
/// rejected, so a finalized artifact never gains an unaccounted chunk.
#[tokio::test]
async fn chunk_insert_during_finalization_waits_and_is_rejected() {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;
    let chain = seed_attempt_chain(&env, run_id, operator_id).await;
    let artifact_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO neoraptor.evidence_artifacts \
         (id, run_id, attempt_id, lifecycle, max_retained_bytes, reserved_bytes, \
          retained_bytes, content_type, response_metadata, created_at) \
         VALUES ($1, $2, $3, 'staging', 10, 10, 0, 'text/plain', '{}'::jsonb, now())",
    )
    .bind(artifact_id)
    .bind(run_id)
    .bind(chain.attempt_id)
    .execute(&env.ingestion)
    .await
    .expect("seed staging artifact");

    let mut finalization = env.ingestion.begin().await.expect("begin finalization");
    sqlx::query(
        "UPDATE neoraptor.evidence_artifacts \
         SET lifecycle = 'finalized', capture_completeness = 'complete', reserved_bytes = 0, \
             retained_digest = 'deadbeef', finalized_at = now() \
         WHERE id = $1",
    )
    .bind(artifact_id)
    .execute(&mut *finalization)
    .await
    .expect("finalize without committing");

    let pool = env.ingestion.clone();
    let insert = tokio::spawn(async move {
        sqlx::query(
            "INSERT INTO neoraptor.artifact_chunks \
             (run_id, artifact_id, chunk_number, chunk_bytes, byte_count, created_at) \
             VALUES ($1, $2, 0, '\\x00', 1, now())",
        )
        .bind(run_id)
        .bind(artifact_id)
        .execute(&pool)
        .await
    });

    // Commit only once the insert is either blocked on the row or already done.
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE usename = 'neoraptor_ingestion' AND wait_event_type = 'Lock'",
        )
        .fetch_one(&env.migrator)
        .await
        .expect("read pg_stat_activity");
        if waiting > 0 || insert.is_finished() {
            break;
        }
    }
    finalization.commit().await.expect("commit finalization");

    let err = insert
        .await
        .expect("insert task")
        .expect_err("a chunk must not be added to a finalizing artifact");
    assert_eq!(sqlstate(&err), "22023", "got {err}");
}
