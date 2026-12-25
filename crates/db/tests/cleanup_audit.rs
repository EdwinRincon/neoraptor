//! Gate A: cleanup auditing — every bounded `DELETE` on `evidence_artifacts`
//! or `artifact_chunks` is paired, in the same transaction, with its own
//! `artifact_cleanup_log` row (docs/m1-protocol.md's "one bounded DELETE"
//! section).

mod common;

use common::{
    TestEnv, seed_attempt_chain, seed_deployment_identity, seed_operator, seed_run, sqlstate,
    start_env,
};
use sqlx::Row;
use uuid::Uuid;

async fn seed_staging_artifact_with_chunk(env: &TestEnv, run_id: Uuid, attempt_id: Uuid) -> Uuid {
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

    sqlx::query(
        "INSERT INTO neoraptor.artifact_chunks (run_id, artifact_id, chunk_number, chunk_bytes, byte_count, created_at) \
         VALUES ($1, $2, 0, '\\x00', 1, now())",
    )
    .bind(run_id)
    .bind(artifact_id)
    .execute(&env.ingestion)
    .await
    .expect("seed chunk 0");

    artifact_id
}

/// `abandoned_staging`: removing the whole artifact deletes its chunk(s)
/// first, then the artifact row, each paired with its own
/// `artifact_cleanup_log` row in one transaction.
#[tokio::test]
async fn abandoned_staging_cleanup_pairs_two_deletes_with_two_log_rows() {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;
    let chain = seed_attempt_chain(&env, run_id, operator_id).await;
    let artifact_id = seed_staging_artifact_with_chunk(&env, run_id, chain.attempt_id).await;

    let mut tx = env
        .ingestion
        .begin()
        .await
        .expect("begin cleanup transaction");

    let chunks_deleted =
        sqlx::query("DELETE FROM neoraptor.artifact_chunks WHERE run_id = $1 AND artifact_id = $2")
            .bind(run_id)
            .bind(artifact_id)
            .execute(&mut *tx)
            .await
            .expect("delete chunks")
            .rows_affected();
    sqlx::query(
        "INSERT INTO neoraptor.artifact_cleanup_log \
         (id, run_id, artifact_id, table_name, deleted_row_count, reason_code, deleted_at) \
         VALUES ($1, $2, $3, 'artifact_chunks', $4, 'abandoned_staging', now())",
    )
    .bind(Uuid::new_v4())
    .bind(run_id)
    .bind(artifact_id)
    .bind(chunks_deleted as i32)
    .execute(&mut *tx)
    .await
    .expect("log chunk deletion");

    let artifacts_deleted = sqlx::query("DELETE FROM neoraptor.evidence_artifacts WHERE id = $1")
        .bind(artifact_id)
        .execute(&mut *tx)
        .await
        .expect("delete artifact")
        .rows_affected();
    sqlx::query(
        "INSERT INTO neoraptor.artifact_cleanup_log \
         (id, run_id, artifact_id, table_name, deleted_row_count, reason_code, deleted_at) \
         VALUES ($1, $2, $3, 'evidence_artifacts', $4, 'abandoned_staging', now())",
    )
    .bind(Uuid::new_v4())
    .bind(run_id)
    .bind(artifact_id)
    .bind(artifacts_deleted as i32)
    .execute(&mut *tx)
    .await
    .expect("log artifact deletion");

    tx.commit().await.expect("commit cleanup transaction");

    let log_rows = sqlx::query(
        "SELECT table_name, deleted_row_count, reason_code::text AS reason_code \
         FROM neoraptor.artifact_cleanup_log WHERE run_id = $1 AND artifact_id = $2 ORDER BY table_name",
    )
    .bind(run_id)
    .bind(artifact_id)
    .fetch_all(&env.control)
    .await
    .expect("read cleanup log as neoraptor_control");

    assert_eq!(
        log_rows.len(),
        2,
        "expected one log row per DELETE statement"
    );
    assert_eq!(
        log_rows[0].get::<String, _>("table_name"),
        "artifact_chunks"
    );
    assert_eq!(log_rows[0].get::<i32, _>("deleted_row_count"), 1);
    assert_eq!(
        log_rows[1].get::<String, _>("table_name"),
        "evidence_artifacts"
    );
    assert_eq!(log_rows[1].get::<i32, _>("deleted_row_count"), 1);
    for row in &log_rows {
        assert_eq!(row.get::<String, _>("reason_code"), "abandoned_staging");
    }
}

/// `orphaned_chunk`: a stray chunk is deleted on its own while its parent
/// artifact survives. This is the case the design's "one bounded DELETE"
/// section calls out explicitly: the artifact still exists after the
/// `DELETE`.
#[tokio::test]
async fn orphaned_chunk_cleanup_survives_the_parent_artifact() {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;
    let chain = seed_attempt_chain(&env, run_id, operator_id).await;
    let artifact_id = seed_staging_artifact_with_chunk(&env, run_id, chain.attempt_id).await;

    // A second, stray chunk beyond what recovery verification accepts.
    sqlx::query(
        "INSERT INTO neoraptor.artifact_chunks (run_id, artifact_id, chunk_number, chunk_bytes, byte_count, created_at) \
         VALUES ($1, $2, 1, '\\x00', 1, now())",
    )
    .bind(run_id)
    .bind(artifact_id)
    .execute(&env.ingestion)
    .await
    .expect("seed stray chunk 1");

    let mut tx = env
        .ingestion
        .begin()
        .await
        .expect("begin cleanup transaction");
    sqlx::query(
        "DELETE FROM neoraptor.artifact_chunks WHERE run_id = $1 AND artifact_id = $2 AND chunk_number = 1",
    )
    .bind(run_id)
    .bind(artifact_id)
    .execute(&mut *tx)
    .await
    .expect("delete stray chunk");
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
    .expect("log orphaned-chunk deletion");
    tx.commit().await.expect("commit cleanup transaction");

    let artifact_still_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM neoraptor.evidence_artifacts WHERE id = $1)",
    )
    .bind(artifact_id)
    .fetch_one(&env.control)
    .await
    .expect("check artifact survival");
    assert!(
        artifact_still_exists,
        "the parent artifact must survive an orphaned-chunk cleanup"
    );

    let remaining_chunks: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM neoraptor.artifact_chunks WHERE run_id = $1 AND artifact_id = $2",
    )
    .bind(run_id)
    .bind(artifact_id)
    .fetch_one(&env.control)
    .await
    .expect("count remaining chunks");
    assert_eq!(
        remaining_chunks, 1,
        "only the stray chunk should have been removed"
    );
}

/// Atomicity: forcing the `artifact_cleanup_log` insert to fail (an invalid
/// `table_name`, rejected by its CHECK constraint) inside the same
/// transaction as the `DELETE` must roll back both. The row must still
/// exist afterward.
#[tokio::test]
async fn a_failed_log_insert_rolls_back_its_paired_delete() {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;
    let chain = seed_attempt_chain(&env, run_id, operator_id).await;
    let artifact_id = seed_staging_artifact_with_chunk(&env, run_id, chain.attempt_id).await;

    let mut tx = env
        .ingestion
        .begin()
        .await
        .expect("begin cleanup transaction");
    sqlx::query(
        "DELETE FROM neoraptor.artifact_chunks WHERE run_id = $1 AND artifact_id = $2 AND chunk_number = 0",
    )
    .bind(run_id)
    .bind(artifact_id)
    .execute(&mut *tx)
    .await
    .expect("delete chunk 0");

    // Forced failure: table_name outside the CHECK-bounded set.
    let insert_result = sqlx::query(
        "INSERT INTO neoraptor.artifact_cleanup_log \
         (id, run_id, artifact_id, table_name, deleted_row_count, reason_code, deleted_at) \
         VALUES ($1, $2, $3, 'not_a_real_table', 1, 'orphaned_chunk', now())",
    )
    .bind(Uuid::new_v4())
    .bind(run_id)
    .bind(artifact_id)
    .execute(&mut *tx)
    .await;
    assert!(
        insert_result.is_err(),
        "the invalid table_name must be rejected by its CHECK constraint"
    );

    // The transaction is now aborted server-side; roll it back explicitly
    // (mirrors what a real caller must do on any statement failure).
    tx.rollback()
        .await
        .expect("roll back the aborted transaction");

    let remaining_chunks: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM neoraptor.artifact_chunks WHERE run_id = $1 AND artifact_id = $2",
    )
    .bind(run_id)
    .bind(artifact_id)
    .fetch_one(&env.control)
    .await
    .expect("count remaining chunks after rollback");
    assert_eq!(
        remaining_chunks, 1,
        "the DELETE must have rolled back with the failed log insert"
    );
}

async fn seed_cleanup_case(env: &TestEnv) -> (Uuid, Uuid) {
    let operator_id = seed_operator(env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(env).await;
    let run_id = seed_run(env, operator_id, tenant_id, engagement_id).await;
    let chain = seed_attempt_chain(env, run_id, operator_id).await;
    let artifact_id = seed_staging_artifact_with_chunk(env, run_id, chain.attempt_id).await;
    (run_id, artifact_id)
}

#[tokio::test]
async fn chunk_delete_without_a_cleanup_log_row_is_rejected_at_commit() {
    let env = start_env().await;
    let (run_id, artifact_id) = seed_cleanup_case(&env).await;

    let mut tx = env.ingestion.begin().await.expect("begin");
    sqlx::query("DELETE FROM neoraptor.artifact_chunks WHERE run_id = $1 AND artifact_id = $2")
        .bind(run_id)
        .bind(artifact_id)
        .execute(&mut *tx)
        .await
        .expect("delete chunks");
    let err = tx
        .commit()
        .await
        .expect_err("unlogged delete must not commit");
    assert_eq!(sqlstate(&err), "22023", "got {err}");
}

#[tokio::test]
async fn artifact_delete_without_a_cleanup_log_row_is_rejected_at_commit() {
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

    let err = sqlx::query("DELETE FROM neoraptor.evidence_artifacts WHERE id = $1")
        .bind(artifact_id)
        .execute(&env.ingestion)
        .await
        .expect_err("unlogged delete must not commit");
    assert_eq!(sqlstate(&err), "22023", "got {err}");
}

#[tokio::test]
async fn cleanup_log_row_from_an_earlier_transaction_does_not_cover_a_delete() {
    let env = start_env().await;
    let (run_id, artifact_id) = seed_cleanup_case(&env).await;

    sqlx::query(
        "INSERT INTO neoraptor.artifact_cleanup_log \
         (id, run_id, artifact_id, table_name, deleted_row_count, reason_code, deleted_at) \
         VALUES ($1, $2, $3, 'artifact_chunks', 1, 'orphaned_chunk', now())",
    )
    .bind(Uuid::new_v4())
    .bind(run_id)
    .bind(artifact_id)
    .execute(&env.ingestion)
    .await
    .expect("insert log row in its own transaction");

    let err =
        sqlx::query("DELETE FROM neoraptor.artifact_chunks WHERE run_id = $1 AND artifact_id = $2")
            .bind(run_id)
            .bind(artifact_id)
            .execute(&env.ingestion)
            .await
            .expect_err("a stale log row must not cover a later delete");
    assert_eq!(sqlstate(&err), "22023", "got {err}");
}
