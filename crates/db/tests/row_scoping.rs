//! Gate C (documented early as a template, per docs/m1-protocol.md's
//! "residual risk: grants are table-wide, not row-scoped"): a correctly
//! scoped statement against the right table affects only the row it names,
//! never a different attempt's row. `neoraptor_broker`'s `UPDATE` on
//! `execution_claims` is table-wide — PostgreSQL does not stop it from
//! reaching every row — so this discipline has to come from the
//! application's own `WHERE` clause, not from a grant. This test is a
//! regression guard for that discipline, not proof that row-level
//! isolation exists: with UUID primary keys, an unscoped statement would
//! still be unlikely to collide by accident, which is exactly why this
//! needs its own review (docs/m1-protocol.md) rather than being treated as
//! solved.

mod common;

use common::{seed_attempt_chain, seed_deployment_identity, seed_operator, seed_run, start_env};
use uuid::Uuid;

#[tokio::test]
async fn an_update_scoped_to_one_attempt_does_not_affect_another() {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;

    let run_a = seed_run(&env, operator_id, tenant_id, engagement_id).await;
    let run_b = seed_run(&env, operator_id, tenant_id, engagement_id).await;
    let attempt_a = seed_attempt_chain(&env, run_a, operator_id)
        .await
        .attempt_id;
    let attempt_b = seed_attempt_chain(&env, run_b, operator_id)
        .await
        .attempt_id;

    for attempt_id in [attempt_a, attempt_b] {
        sqlx::query(
            "INSERT INTO neoraptor.execution_claims \
             (attempt_id, launch_progress, worker_presence, cancellation_status, \
              outcome_knowledge, worker_identity, reserved_at, updated_at) \
             VALUES ($1, 'reserved', 'not_created', 'not_requested', 'not_established', $2, now(), now())",
        )
        .bind(attempt_id)
        .bind(Uuid::new_v4())
        .execute(&env.control)
        .await
        .expect("seed execution_claims row");
    }

    let affected = sqlx::query(
        "UPDATE neoraptor.execution_claims SET launch_progress = 'claimed', updated_at = now() \
         WHERE attempt_id = $1",
    )
    .bind(attempt_a)
    .execute(&env.broker)
    .await
    .expect("scoped update")
    .rows_affected();
    assert_eq!(
        affected, 1,
        "a statement scoped to one attempt_id must affect exactly one row"
    );

    let other_progress: String = sqlx::query_scalar(
        "SELECT launch_progress::text FROM neoraptor.execution_claims WHERE attempt_id = $1",
    )
    .bind(attempt_b)
    .fetch_one(&env.control)
    .await
    .expect("read the other attempt's row");
    assert_eq!(
        other_progress, "reserved",
        "a scoped update must never touch a different attempt's row"
    );
}
