//! Gate A: finalized-row immutability for `evidence_artifacts` and
//! `artifact_chunks` (docs/m1-protocol.md, crates/db/schema.dbml).

mod common;

use common::{
    TestEnv, seed_attempt_chain, seed_deployment_identity, seed_operator, seed_run, sqlstate,
    start_env,
};
use uuid::Uuid;

async fn seed_finalized_artifact(env: &TestEnv, run_id: Uuid, attempt_id: Uuid) -> Uuid {
    let artifact_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO neoraptor.evidence_artifacts \
         (id, run_id, attempt_id, lifecycle, capture_completeness, max_retained_bytes, \
          reserved_bytes, retained_bytes, content_type, response_metadata, retained_digest, \
          created_at, finalized_at) \
         VALUES ($1, $2, $3, 'finalized', 'complete', 10, 0, 0, 'text/plain', '{}'::jsonb, 'deadbeef', now(), now())",
    )
    .bind(artifact_id)
    .bind(run_id)
    .bind(attempt_id)
    .execute(&env.ingestion)
    .await
    .expect("seed finalized artifact as neoraptor_ingestion");
    artifact_id
}

async fn seed_staging_artifact(env: &TestEnv, run_id: Uuid, attempt_id: Uuid) -> Uuid {
    let artifact_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO neoraptor.evidence_artifacts \
         (id, run_id, attempt_id, lifecycle, max_retained_bytes, reserved_bytes, \
          retained_bytes, content_type, response_metadata, created_at) \
         VALUES ($1, $2, $3, 'staging', 10, 10, 0, 'text/plain', '{}'::jsonb, now())",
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
    .bind(Uuid::new_v4())
    .bind(run_id)
    .bind(artifact_id)
    .execute(&mut *tx)
    .await
    .expect("log the chunk deletion");
    tx.commit().await.expect("commit cleanup");
}
