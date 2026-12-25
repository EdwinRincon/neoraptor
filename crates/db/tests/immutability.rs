//! Gate A: finalized-row immutability for `evidence_artifacts` and
//! `artifact_chunks` (docs/m1-protocol.md, crates/db/schema.dbml).

mod common;

use common::{
    TestEnv, record_finalization, seed_attempt_chain, seed_deployment_identity, seed_operator,
    seed_run, sqlstate, start_env,
};
use sqlx::PgConnection;
use uuid::Uuid;

async fn seed_finalized_artifact(env: &TestEnv, run_id: Uuid, attempt_id: Uuid) -> Uuid {
    let artifact_id = Uuid::now_v7();
    let mut tx = env.ingestion.begin().await.expect("begin");
    sqlx::query(
        "INSERT INTO neoraptor.evidence_artifacts \
         (id, run_id, attempt_id, lifecycle, capture_completeness, max_retained_bytes, \
          reserved_bytes, retained_bytes, content_type, http_status, retained_digest, \
          created_at, finalized_at) \
         VALUES ($1, $2, $3, 'finalized', 'complete', 10, 0, 0, 'text/plain', 200, 'deadbeef', now(), now())",
    )
    .bind(artifact_id)
    .bind(run_id)
    .bind(attempt_id)
    .execute(&mut *tx)
    .await
    .expect("seed finalized artifact as neoraptor_ingestion");
    record_finalization(&mut tx, artifact_id, 2)
        .await
        .expect("record the finalization");
    tx.commit().await.expect("commit finalized artifact");
    artifact_id
}

async fn seed_staging_artifact(env: &TestEnv, run_id: Uuid, attempt_id: Uuid) -> Uuid {
    let artifact_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO neoraptor.evidence_artifacts \
         (id, run_id, attempt_id, lifecycle, max_retained_bytes, reserved_bytes, \
          retained_bytes, content_type, http_status, created_at) \
         VALUES ($1, $2, $3, 'staging', 10, 10, 0, 'text/plain', 200, now())",
    )
    .bind(artifact_id)
    .bind(run_id)
    .bind(attempt_id)
    .execute(&env.ingestion)
    .await
    .expect("seed staging artifact");
    artifact_id
}

/// `neoraptor_ingestion` does hold UPDATE on `evidence_artifacts`, but the
/// trigger still rejects writing a finalized row. SQLSTATE here is the
/// trigger's own code, not a privilege denial.
#[tokio::test]
async fn update_on_a_finalized_artifact_is_rejected() {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;
    let chain = seed_attempt_chain(&env, run_id, operator_id).await;
    let artifact_id = seed_finalized_artifact(&env, run_id, chain.attempt_id).await;

    let err =
        sqlx::query("UPDATE neoraptor.evidence_artifacts SET content_type = 'x' WHERE id = $1")
            .bind(artifact_id)
            .execute(&env.ingestion)
            .await
            .expect_err("updating a finalized artifact must be rejected");
    assert_eq!(
        sqlstate(&err),
        "22023",
        "expected the trigger's own error, got {err}"
    );
}

/// The bounded cleanup grant never reaches a finalized artifact, even when
/// the delete carries its cleanup-log row.
#[tokio::test]
async fn delete_of_a_finalized_artifact_is_rejected() {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;
    let chain = seed_attempt_chain(&env, run_id, operator_id).await;
    let artifact_id = seed_finalized_artifact(&env, run_id, chain.attempt_id).await;

    let err = sqlx::query("DELETE FROM neoraptor.evidence_artifacts WHERE id = $1")
        .bind(artifact_id)
        .execute(&env.ingestion)
        .await
        .expect_err("deleting a finalized artifact must be rejected");
    assert_eq!(
        sqlstate(&err),
        "22023",
        "expected the trigger's own error, got {err}"
    );
}

/// A staging artifact, for the response-metadata checks.
async fn staging_artifact() -> (TestEnv, Uuid) {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;
    let chain = seed_attempt_chain(&env, run_id, operator_id).await;
    let artifact_id = seed_staging_artifact(&env, run_id, chain.attempt_id).await;
    (env, artifact_id)
}

#[tokio::test]
async fn an_invalid_http_status_is_rejected() {
    let (env, artifact_id) = staging_artifact().await;
    let set_status = |status: i32| {
        sqlx::query(
            "UPDATE neoraptor.evidence_artifacts SET http_status = $1::integer WHERE id = $2",
        )
        .bind(status)
        .bind(artifact_id)
        .execute(&env.ingestion)
    };
    for status in [99, 600] {
        let err = set_status(status)
            .await
            .expect_err("a status outside 100-599 must be rejected");
        assert_eq!(sqlstate(&err), "23514", "{status}: {err}");
    }
    for status in [100, 599] {
        set_status(status).await.expect("100 and 599 are allowed");
    }
}

#[tokio::test]
async fn a_negative_content_length_is_rejected() {
    let (env, artifact_id) = staging_artifact().await;
    let err =
        sqlx::query("UPDATE neoraptor.evidence_artifacts SET content_length = -1 WHERE id = $1")
            .bind(artifact_id)
            .execute(&env.ingestion)
            .await
            .expect_err("a negative content length must be rejected");
    assert_eq!(sqlstate(&err), "23514", "{err}");
}

/// Positive control: updating a still-staging artifact succeeds.
#[tokio::test]
async fn update_on_a_staging_artifact_succeeds() {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;
    let chain = seed_attempt_chain(&env, run_id, operator_id).await;
    let artifact_id = seed_staging_artifact(&env, run_id, chain.attempt_id).await;

    sqlx::query("UPDATE neoraptor.evidence_artifacts SET content_type = 'text/html' WHERE id = $1")
        .bind(artifact_id)
        .execute(&env.ingestion)
        .await
        .expect("updating a staging artifact must succeed");
}

/// `artifact_chunks`: inserting a chunk for an already-finalized artifact is
/// rejected (no role ever holds UPDATE on this table, so only INSERT/DELETE
/// are meaningful to test).
#[tokio::test]
async fn insert_chunk_for_a_finalized_artifact_is_rejected() {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;
    let chain = seed_attempt_chain(&env, run_id, operator_id).await;
    let artifact_id = seed_finalized_artifact(&env, run_id, chain.attempt_id).await;

    let err = sqlx::query(
        "INSERT INTO neoraptor.artifact_chunks (run_id, artifact_id, chunk_number, chunk_bytes, byte_count, created_at) \
         VALUES ($1, $2, 0, '\\x00', 1, now())",
    )
    .bind(run_id)
    .bind(artifact_id)
    .execute(&env.ingestion)
    .await
    .expect_err("inserting a chunk for a finalized artifact must be rejected");
    assert_eq!(
        sqlstate(&err),
        "22023",
        "expected the trigger's own error, got {err}"
    );
}

/// Positive control: inserting a chunk for a still-staging artifact
/// succeeds, and deleting it (abandoned-staging cleanup) succeeds too.
#[tokio::test]
async fn insert_and_delete_chunk_for_a_staging_artifact_succeeds() {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;
    let chain = seed_attempt_chain(&env, run_id, operator_id).await;
    let artifact_id = seed_staging_artifact(&env, run_id, chain.attempt_id).await;

    sqlx::query(
        "INSERT INTO neoraptor.artifact_chunks (run_id, artifact_id, chunk_number, chunk_bytes, byte_count, created_at) \
         VALUES ($1, $2, 0, '\\x00', 1, now())",
    )
    .bind(run_id)
    .bind(artifact_id)
    .execute(&env.ingestion)
    .await
    .expect("inserting a chunk for a staging artifact must succeed");

    let mut tx = env.ingestion.begin().await.expect("begin cleanup");
    sqlx::query(
        "DELETE FROM neoraptor.artifact_chunks WHERE run_id = $1 AND artifact_id = $2 AND chunk_number = 0",
    )
    .bind(run_id)
    .bind(artifact_id)
    .execute(&mut *tx)
    .await
    .expect("deleting a staging artifact's chunk must succeed");
    sqlx::query(
        "INSERT INTO neoraptor.artifact_cleanup_log \
         (id, run_id, artifact_id, table_name, deleted_row_count, reason_code, deleted_at) \
         VALUES ($1, $2, $3, 'artifact_chunks', 1, 'orphaned_chunk', now())",
    )
    .bind(Uuid::now_v7())
    .bind(run_id)
    .bind(artifact_id)
    .execute(&mut *tx)
    .await
    .expect("log the chunk deletion");
    tx.commit().await.expect("commit cleanup");
}

async fn add_chunk(
    env: &TestEnv,
    run_id: Uuid,
    artifact_id: Uuid,
    bytes: &[u8],
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO neoraptor.artifact_chunks (run_id, artifact_id, chunk_number, chunk_bytes, byte_count, created_at) \
         VALUES ($1, $2, 0, $3, $4, now())",
    )
    .bind(run_id)
    .bind(artifact_id)
    .bind(bytes)
    .bind(bytes.len() as i32)
    .execute(&env.ingestion)
    .await
    .map(|_| ())
}

/// Finalizes with a digest that does not match the stored bytes.
async fn finalize(env: &TestEnv, artifact_id: Uuid, retained: i64) -> Result<(), sqlx::Error> {
    let mut tx = env.ingestion.begin().await?;
    finalize_only(&mut tx, artifact_id, retained).await?;
    record_finalization(&mut tx, artifact_id, 2).await?;
    tx.commit().await
}

/// Only the artifact row, which cannot be committed as finalized on its own.
async fn finalize_only(
    conn: &mut PgConnection,
    artifact_id: Uuid,
    retained: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE neoraptor.evidence_artifacts \
         SET lifecycle = 'finalized', capture_completeness = 'complete', reserved_bytes = 0, \
             retained_bytes = $2, retained_digest = 'deadbeef', finalized_at = now() \
         WHERE id = $1",
    )
    .bind(artifact_id)
    .bind(retained)
    .execute(conn)
    .await
    .map(|_| ())
}

async fn staging_with_chunk(bytes: &[u8]) -> (TestEnv, Uuid, Uuid) {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;
    let chain = seed_attempt_chain(&env, run_id, operator_id).await;
    let artifact_id = seed_staging_artifact(&env, run_id, chain.attempt_id).await;
    add_chunk(&env, run_id, artifact_id, bytes)
        .await
        .expect("add chunk");
    (env, run_id, artifact_id)
}

/// A stray chunk must be cleaned up while the artifact is still staging.
#[tokio::test]
async fn finalizing_with_unaccounted_chunk_bytes_is_rejected() {
    let (env, _run, artifact_id) = staging_with_chunk(b"abc").await;
    let err = finalize(&env, artifact_id, 2)
        .await
        .expect_err("must be rejected");
    assert_eq!(sqlstate(&err), "22023", "got {err}");
}

#[tokio::test]
async fn finalizing_with_exactly_accounted_chunk_bytes_succeeds() {
    let (env, _run, artifact_id) = staging_with_chunk(b"abc").await;
    finalize(&env, artifact_id, 3).await.expect("finalize");
}

#[tokio::test]
async fn an_empty_chunk_is_rejected() {
    let (env, run_id, artifact_id) = staging_with_chunk(b"abc").await;
    let err = sqlx::query(
        "INSERT INTO neoraptor.artifact_chunks (run_id, artifact_id, chunk_number, chunk_bytes, byte_count, created_at) \
         VALUES ($1, $2, 1, $3, 0, now())",
    )
    .bind(run_id)
    .bind(artifact_id)
    .bind(Vec::<u8>::new())
    .execute(&env.ingestion)
    .await
    .expect_err("empty chunk must be rejected");
    assert_eq!(sqlstate(&err), "23514", "got {err}");
}

async fn chunk_at(
    env: &TestEnv,
    run_id: Uuid,
    artifact_id: Uuid,
    number: i32,
    bytes: Vec<u8>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO neoraptor.artifact_chunks (run_id, artifact_id, chunk_number, chunk_bytes, byte_count, created_at) \
         VALUES ($1, $2, $3, $4, octet_length($4), now())",
    )
    .bind(run_id)
    .bind(artifact_id)
    .bind(number)
    .bind(bytes)
    .execute(&env.ingestion)
    .await
    .map(|_| ())
}

#[tokio::test]
async fn a_supplied_digest_is_replaced() {
    let (env, _run, artifact_id) = staging_with_chunk(b"abc").await;
    finalize(&env, artifact_id, 3).await.expect("finalize");
    let digest: String = sqlx::query_scalar(
        "SELECT retained_digest FROM neoraptor.evidence_artifacts WHERE id = $1",
    )
    .bind(artifact_id)
    .fetch_one(&env.control)
    .await
    .expect("read digest");
    assert_eq!(
        digest,
        "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[tokio::test]
async fn staging_bytes_past_the_reservation_are_rejected() {
    let (env, run_id, artifact_id) = staging_with_chunk(b"abc").await;
    chunk_at(&env, run_id, artifact_id, 1, vec![0; 7])
        .await
        .expect("exactly at the limit of 10");
    let err = chunk_at(&env, run_id, artifact_id, 2, vec![0])
        .await
        .expect_err("one byte past the limit");
    assert_eq!(sqlstate(&err), "23514", "got {err}");
}

#[tokio::test]
async fn a_chunk_over_16_kib_is_rejected() {
    let (env, run_id, artifact_id) = staging_with_chunk(b"abc").await;
    let err = chunk_at(&env, run_id, artifact_id, 1, vec![0; 16_385])
        .await
        .expect_err("oversized chunk");
    assert_eq!(sqlstate(&err), "23514", "got {err}");
    assert!(err.to_string().contains("artifact_chunks_size"), "{err}");
}

#[tokio::test]
async fn finalizing_with_a_missing_chunk_is_rejected() {
    let (env, run_id, artifact_id) = staging_with_chunk(b"abc").await;
    chunk_at(&env, run_id, artifact_id, 2, b"d".to_vec())
        .await
        .expect("a gap in staging");
    let err = finalize(&env, artifact_id, 4)
        .await
        .expect_err("must be rejected");
    assert_eq!(sqlstate(&err), "22023", "got {err}");
}

#[tokio::test]
async fn a_finalized_artifact_without_its_observation_is_refused() {
    let (env, _run, artifact_id) = staging_with_chunk(b"abc").await;
    let mut tx = env.ingestion.begin().await.expect("begin");
    finalize_only(&mut tx, artifact_id, 3)
        .await
        .expect("finalize the row");
    let err = tx.commit().await.expect_err("must be refused");
    assert_eq!(sqlstate(&err), "22023", "got {err}");
}

/// The event and the observation row each have to agree with the artifact.
#[tokio::test]
async fn a_finalization_that_disagrees_with_its_records_is_refused() {
    let (env, _run, artifact_id) = staging_with_chunk(b"abc").await;
    for change in [
        "UPDATE neoraptor.run_events SET payload = payload || '{\"retained_bytes\": 4}' \
         WHERE kind = 'artifact_finalized'",
        "UPDATE neoraptor.run_events SET payload = payload || '{\"availability\": \"incomplete\"}' \
         WHERE kind = 'observation_recorded'",
        "UPDATE neoraptor.attempt_observations \
         SET availability = 'incomplete', reason_code = 'source_error'",
    ] {
        // The owner connection, because no service role can change these rows.
        let mut tx = env.migrator.begin().await.expect("begin");
        finalize_only(&mut tx, artifact_id, 3)
            .await
            .expect("finalize the row");
        record_finalization(&mut tx, artifact_id, 2)
            .await
            .expect("record");
        sqlx::query(change)
            .execute(&mut *tx)
            .await
            .expect("make a record disagree");
        let err = tx.commit().await.expect_err(change);
        assert_eq!(sqlstate(&err), "22023", "got {err}");
    }
}

#[tokio::test]
async fn an_observation_of_a_staging_artifact_is_refused() {
    let (env, _run, artifact_id) = staging_with_chunk(b"abc").await;
    let mut tx = env.ingestion.begin().await.expect("begin");
    let event_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO neoraptor.run_events \
         (id, run_id, event_sequence, schema_version, kind, actor, actor_reference, attempt_id, \
          payload, recorded_at) \
         SELECT $1, run_id, 2, 1, 'observation_recorded', 'worker_report', 'test', attempt_id, \
                jsonb_build_object('availability', 'complete', 'artifact_id', id), now() \
         FROM neoraptor.evidence_artifacts WHERE id = $2",
    )
    .bind(event_id)
    .bind(artifact_id)
    .execute(&mut *tx)
    .await
    .expect("observation event");
    sqlx::query(
        "INSERT INTO neoraptor.attempt_observations \
         (id, run_id, attempt_id, availability, artifact_id, event_id, recorded_at) \
         SELECT $1, run_id, attempt_id, 'complete', id, $1, now() \
         FROM neoraptor.evidence_artifacts WHERE id = $2",
    )
    .bind(event_id)
    .bind(artifact_id)
    .execute(&mut *tx)
    .await
    .expect("observation row");
    let err = tx.commit().await.expect_err("must be refused");
    assert_eq!(sqlstate(&err), "22023", "got {err}");
}
