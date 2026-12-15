//! Gate A: actor-kind binding on `run_events`, and the connection-identity
//! check every service connection must pass
//! (docs/m1-protocol.md#per-service-database-roles-and-table-privileges,
//! docs/testing.md).

mod common;

use common::{seed_deployment_identity, seed_operator, seed_run, sqlstate, start_env};
use uuid::Uuid;

async fn insert_event(
    pool: &sqlx::PgPool,
    run_id: Uuid,
    actor: &str,
    actor_operator_id: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO neoraptor.run_events \
         (id, run_id, event_sequence, schema_version, kind, actor, actor_operator_id, \
          actor_reference, payload, recorded_at) \
         VALUES ($1, $2, $3, 1, 'launch_authorized', $4::neoraptor.actor_kind, $5, 'test', '{}'::jsonb, now())",
    )
    .bind(Uuid::new_v4())
    .bind(run_id)
    .bind(1_i64)
    .bind(actor)
    .bind(actor_operator_id)
    .execute(pool)
    .await
    .map(|_| ())
}

/// Negative: `neoraptor_ingestion` asserting `actor = 'operator'` is
/// rejected by the trigger with its own error (not a privilege denial —
/// ingestion does have INSERT on run_events, the trigger is what rejects
/// this).
#[tokio::test]
async fn ingestion_cannot_assert_operator_actor_kind() {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;

    let err = insert_event(&env.ingestion, run_id, "operator", Some(operator_id))
        .await
        .expect_err("ingestion must not assert actor = operator");
    assert_eq!(
        sqlstate(&err),
        "22023",
        "expected the trigger's own error, got {err}"
    );
}

/// Positive control: `neoraptor_ingestion` asserting its own actor kind
/// (`worker_report`) succeeds.
#[tokio::test]
async fn ingestion_can_assert_worker_report_actor_kind() {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;

    insert_event(&env.ingestion, run_id, "worker_report", None)
        .await
        .expect("ingestion asserting worker_report must succeed");
}

/// Negative: `neoraptor_broker` asserting `actor = 'worker_report'` is
/// rejected.
#[tokio::test]
async fn broker_cannot_assert_worker_report_actor_kind() {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;

    let err = insert_event(&env.broker, run_id, "worker_report", None)
        .await
        .expect_err("broker must not assert actor = worker_report");
    assert_eq!(
        sqlstate(&err),
        "22023",
        "expected the trigger's own error, got {err}"
    );
}

/// Positive control: `neoraptor_broker` asserting its own actor kind
/// (`broker`) succeeds.
#[tokio::test]
async fn broker_can_assert_broker_actor_kind() {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;

    insert_event(&env.broker, run_id, "broker", None)
        .await
        .expect("broker asserting broker must succeed");
}

/// Connection-identity check (F6): on a plain per-role login connection
/// (no SET ROLE, no transaction-pooling layer in front of it),
/// `current_user` must equal `session_user` for every service role. This
/// is the exact condition docs/testing.md requires every service
/// connection to assert.
#[tokio::test]
async fn every_service_connection_has_current_user_equal_session_user() {
    let env = start_env().await;
    for (name, pool) in [
        ("control", &env.control),
        ("broker", &env.broker),
        ("ingestion", &env.ingestion),
    ] {
        let equal: bool = sqlx::query_scalar("SELECT current_user = session_user")
            .fetch_one(pool)
            .await
            .unwrap_or_else(|e| panic!("query identity for {name}: {e}"));
        assert!(
            equal,
            "{name}'s connection must have current_user = session_user"
        );
    }
}
