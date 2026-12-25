//! Gate A: the database refuses invalid resource limits when they are written
//! (docs/adr/ADR-028-data-formats.md#schema-changes).

mod common;

use common::{
    LIMITS, insert_limits, seed_attempt_chain, seed_deployment_identity, seed_operator, seed_run,
    sqlstate, start_env,
};
use uuid::Uuid;

const BYTE_LIMITS_THAT_MAY_BE_ZERO: [&str; 2] = ["response_header_bytes", "writable_temp_bytes"];
const CAPTURE_LIMITS: [&str; 2] = ["artifact_capture_bytes", "run_capture_bytes"];

#[tokio::test]
async fn each_limit_that_must_be_positive_rejects_zero() {
    let env = start_env().await;
    for column in [
        "execution_runtime_ms",
        "connect_timeout_ms",
        "worker_memory_bytes",
        "worker_cpu_cores",
        "worker_processes",
    ]
    .into_iter()
    .chain(CAPTURE_LIMITS)
    {
        let err = insert_limits(&env.control, &[(column, Some(0))])
            .await
            .expect_err(&format!("{column} = 0 must be rejected"));
        assert_eq!(sqlstate(&err), "23514", "{column}: {err}");
    }
}

#[tokio::test]
async fn a_connect_timeout_above_the_runtime_is_rejected() {
    let env = start_env().await;
    let limits = |connect| {
        [
            ("execution_runtime_ms", Some(1000)),
            ("connect_timeout_ms", Some(connect)),
        ]
    };
    let err = insert_limits(&env.control, &limits(1001))
        .await
        .expect_err("a connect timeout above the runtime must be rejected");
    assert_eq!(sqlstate(&err), "23514", "{err}");
    insert_limits(&env.control, &limits(1000))
        .await
        .expect("a connect timeout equal to the runtime is allowed");
}

#[tokio::test]
async fn a_negative_byte_limit_is_rejected() {
    let env = start_env().await;
    for column in BYTE_LIMITS_THAT_MAY_BE_ZERO
        .into_iter()
        .chain(CAPTURE_LIMITS)
    {
        let err = insert_limits(&env.control, &[(column, Some(-1))])
            .await
            .expect_err(&format!("{column} = -1 must be rejected"));
        assert_eq!(sqlstate(&err), "23514", "{column}: {err}");
    }
}

#[tokio::test]
async fn zero_header_and_temp_limits_are_accepted() {
    let env = start_env().await;
    let zeros = BYTE_LIMITS_THAT_MAY_BE_ZERO.map(|column| (column, Some(0)));
    insert_limits(&env.control, &zeros)
        .await
        .expect("header and temporary byte limits may be zero");
}

#[tokio::test]
async fn a_missing_limit_is_rejected() {
    let env = start_env().await;
    for (column, _) in LIMITS {
        let err = insert_limits(&env.control, &[(column, None)])
            .await
            .expect_err(&format!("a missing {column} must be rejected"));
        assert_eq!(sqlstate(&err), "23502", "{column}: {err}");
    }
}

#[tokio::test]
async fn a_policy_requires_existing_limits() {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;
    seed_attempt_chain(&env, run_id, operator_id).await;

    let err = sqlx::query(
        "INSERT INTO neoraptor.scope_policies \
         (id, run_id, revision, fixture_config_revision_id, execution_config_revision_id, \
          resource_limits_id, valid_from, valid_until, created_by, created_at) \
         SELECT $1, run_id, revision + 1, fixture_config_revision_id, \
                execution_config_revision_id, $2, valid_from, valid_until, created_by, now() \
         FROM neoraptor.scope_policies WHERE run_id = $3",
    )
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7())
    .bind(run_id)
    .execute(&env.control)
    .await
    .expect_err("a policy must reference stored limits");
    assert_eq!(sqlstate(&err), "23503", "{err}");
}

#[tokio::test]
async fn an_artifact_limit_over_64_mib_is_rejected() {
    let env = start_env().await;
    let limit = |bytes| [("artifact_capture_bytes", Some(bytes))];
    insert_limits(&env.control, &limit(67_108_864))
        .await
        .expect("64 MiB is allowed");
    let err = insert_limits(&env.control, &limit(67_108_865))
        .await
        .expect_err("one byte more must be rejected");
    assert_eq!(sqlstate(&err), "23514", "{err}");
}
