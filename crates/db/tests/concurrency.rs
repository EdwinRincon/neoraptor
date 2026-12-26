//! Gate A: concurrency — the execution slot, `run_events` sequence append,
//! and `run_capture_accounting` reservations are all serialization claims
//! in docs/m1-protocol.md; this exercises two parallel transactions against
//! each.

mod common;

use common::{
    hold_table, overlapping, record_finalization, reserve_claim, seed_attempt_chain,
    seed_deployment_identity, seed_operator, seed_run, sqlstate, start_raw_sql_env,
};
use uuid::Uuid;

/// Two concurrent attempts to occupy the singleton execution slot: exactly
/// one atomic conditional UPDATE must succeed (rows_affected = 1), the
/// other must affect zero rows, never both.
#[tokio::test]
async fn only_one_concurrent_claim_occupies_the_execution_slot() {
    let env = start_raw_sql_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;
    let chain = seed_attempt_chain(&env, run_id, operator_id).await;
    reserve_claim(&env, chain.attempt_id).await;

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

    let hold = hold_table(&env, "deployment_execution_slot").await;
    let (a, b) = overlapping(&env, hold, claim(chain.attempt_id), claim(chain.attempt_id)).await;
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
    let env = start_raw_sql_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;

    let insert_at_sequence_two = || {
        let pool = env.control.clone();
        async move {
            sqlx::query(
                "INSERT INTO neoraptor.run_events \
                 (id, run_id, event_sequence, schema_version, kind, actor, actor_reference, \
                  payload, recorded_at) \
                 VALUES ($1, $2, 2, 1, 'start_busy', 'control_service', 'test', '{}'::jsonb, now())",
            )
            .bind(Uuid::now_v7())
            .bind(run_id)
            .execute(&pool)
            .await
        }
    };

    let hold = hold_table(&env, "run_events").await;
    let (a, b) = overlapping(
        &env,
        hold,
        insert_at_sequence_two(),
        insert_at_sequence_two(),
    )
    .await;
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
    let env = start_raw_sql_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;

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
    let hold = hold_table(&env, "run_capture_accounting").await;
    let (a, b) = overlapping(&env, hold, reserve(60), reserve(60)).await;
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
    let env = start_raw_sql_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;
    let chain = seed_attempt_chain(&env, run_id, operator_id).await;
    let artifact_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO neoraptor.evidence_artifacts \
         (id, run_id, attempt_id, lifecycle, max_retained_bytes, reserved_bytes, \
          retained_bytes, content_type, http_status, created_at) \
         VALUES ($1, $2, $3, 'staging', 10, 10, 0, 'text/plain', 200, now())",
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
    record_finalization(&mut finalization, artifact_id, 2)
        .await
        .expect("record the finalization");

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
