//! Gate A: actor-kind binding and event-kind ownership on `run_events`, and
//! the connection-identity check every service connection must pass
//! (docs/m1-protocol.md#per-service-database-roles-and-table-privileges,
//! docs/domain-model.md#event-ownership, docs/testing.md).

mod common;

use common::{TestEnv, seed_deployment_identity, seed_operator, seed_run, sqlstate, start_env};
use uuid::Uuid;

const ACTORS: [&str; 4] = ["operator", "control_service", "broker", "worker_report"];

/// Event kinds with documented writers, and the actors allowed to record
/// each. Kinds absent here have no documented owner yet.
const OWNED_KINDS: [(&str, &[&str]); 22] = [
    ("run_created", &["operator"]),
    ("approval_recorded", &["operator"]),
    ("policy_revoked", &["operator"]),
    ("run_aborted", &["operator"]),
    ("attempt_prepared", &["control_service"]),
    ("dispatch_intent", &["control_service"]),
    ("start_busy", &["control_service"]),
    ("execution_claimed", &["broker"]),
    ("launch_authorized", &["broker"]),
    ("launch_denied", &["broker"]),
    ("worker_created", &["broker"]),
    ("worker_started", &["broker"]),
    ("worker_stopped", &["broker"]),
    ("launch_failed", &["broker"]),
    ("attempt_outcome_recorded", &["broker", "control_service"]),
    ("artifact_finalized", &["worker_report"]),
    ("observation_recorded", &["worker_report"]),
    ("capture_incomplete", &["worker_report"]),
    // Ingestion alone changes the accounting row and deletes staging data, so
    // it alone records those two facts. Execution reconciliation is never
    // ingestion's (docs/domain-model.md#event-ownership).
    ("accounting_reconciliation_recorded", &["worker_report"]),
    (
        "artifact_cleanup_reconciliation_recorded",
        &["worker_report"],
    ),
    (
        "execution_reconciliation_recorded",
        &["broker", "control_service", "operator"],
    ),
    (
        "cancellation_requested",
        &["operator", "control_service", "broker"],
    ),
];

/// Kinds with no documented owner: only the `worker_report` allowlist
/// constrains them.
const UNOWNED_KINDS: [&str; 3] = [
    "request_proposed",
    "policy_evaluated",
    "attempt_interrupted",
];

async fn seeded() -> (TestEnv, Uuid, Uuid) {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;
    (env, operator_id, run_id)
}

/// The pool of the role that may assert `actor`.
fn pool_for<'a>(env: &'a TestEnv, actor: &str) -> &'a sqlx::PgPool {
    match actor {
        "operator" | "control_service" => &env.control,
        "broker" => &env.broker,
        "worker_report" => &env.ingestion,
        other => panic!("unknown actor {other}"),
    }
}

async fn insert_event(
    pool: &sqlx::PgPool,
    run_id: Uuid,
    sequence: i64,
    kind: &str,
    actor: &str,
    actor_operator_id: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO neoraptor.run_events \
         (id, run_id, event_sequence, schema_version, kind, actor, actor_operator_id, \
          actor_reference, payload, recorded_at) \
         VALUES ($1, $2, $3, 1, $4::neoraptor.event_kind, $5::neoraptor.actor_kind, $6, 'test', \
                 '{}'::jsonb, now())",
    )
    .bind(Uuid::now_v7())
    .bind(run_id)
    .bind(sequence)
    .bind(kind)
    .bind(actor)
    .bind(actor_operator_id)
    .execute(pool)
    .await
    .map(|_| ())
}

/// Inserts `kind` as `actor` through that actor's own role, so only the
/// event-kind constraints can reject it.
async fn insert_as(
    env: &TestEnv,
    run_id: Uuid,
    sequence: i64,
    kind: &str,
    actor: &str,
    operator_id: Uuid,
) -> Result<(), sqlx::Error> {
    let actor_operator_id = (actor == "operator").then_some(operator_id);
    insert_event(
        pool_for(env, actor),
        run_id,
        sequence,
        kind,
        actor,
        actor_operator_id,
    )
    .await
}

/// Every actor/kind pair the ownership rules forbid.
fn forbidden_pairs() -> Vec<(&'static str, &'static str)> {
    let mut pairs = Vec::new();
    for (kind, owners) in OWNED_KINDS {
        for actor in ACTORS {
            if !owners.contains(&actor) {
                pairs.push((kind, actor));
            }
        }
    }
    for kind in UNOWNED_KINDS {
        pairs.push((kind, "worker_report"));
    }
    pairs
}

/// Negative: `neoraptor_ingestion` asserting `actor = 'operator'` is
/// rejected by the trigger with its own error (not a privilege denial —
/// ingestion does have INSERT on run_events, the trigger is what rejects
/// this).
#[tokio::test]
async fn ingestion_cannot_assert_operator_actor_kind() {
    let (env, operator_id, run_id) = seeded().await;

    let err = insert_event(
        &env.ingestion,
        run_id,
        1,
        "observation_recorded",
        "operator",
        Some(operator_id),
    )
    .await
    .expect_err("ingestion must not assert actor = operator");
    assert_eq!(
        sqlstate(&err),
        "22023",
        "expected the trigger's own error, got {err}"
    );
}

/// Positive control: `neoraptor_ingestion` asserting its own actor kind
/// (`worker_report`) for a kind it may record succeeds.
#[tokio::test]
async fn ingestion_can_assert_worker_report_actor_kind() {
    let (env, _operator_id, run_id) = seeded().await;

    insert_event(
        &env.ingestion,
        run_id,
        1,
        "observation_recorded",
        "worker_report",
        None,
    )
    .await
    .expect("ingestion recording an observation as worker_report must succeed");
}

/// Negative: `neoraptor_broker` asserting `actor = 'worker_report'` is
/// rejected.
#[tokio::test]
async fn broker_cannot_assert_worker_report_actor_kind() {
    let (env, _operator_id, run_id) = seeded().await;

    let err = insert_event(
        &env.broker,
        run_id,
        1,
        "observation_recorded",
        "worker_report",
        None,
    )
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
    let (env, _operator_id, run_id) = seeded().await;

    insert_event(&env.broker, run_id, 1, "launch_authorized", "broker", None)
        .await
        .expect("broker asserting broker must succeed");
}

/// Negative: untrusted worker output cannot forge a launch authorization.
#[tokio::test]
async fn ingestion_cannot_record_launch_authorized() {
    let (env, operator_id, run_id) = seeded().await;

    let err = insert_as(
        &env,
        run_id,
        1,
        "launch_authorized",
        "worker_report",
        operator_id,
    )
    .await
    .expect_err("worker_report must not record launch_authorized");
    assert_eq!(
        sqlstate(&err),
        "23514",
        "expected a check violation, got {err}"
    );
}

/// Negative: untrusted worker output cannot forge an attempt outcome.
#[tokio::test]
async fn ingestion_cannot_record_attempt_outcome() {
    let (env, operator_id, run_id) = seeded().await;

    let err = insert_as(
        &env,
        run_id,
        1,
        "attempt_outcome_recorded",
        "worker_report",
        operator_id,
    )
    .await
    .expect_err("worker_report must not record attempt_outcome_recorded");
    assert_eq!(
        sqlstate(&err),
        "23514",
        "expected a check violation, got {err}"
    );
}

/// Negative: the role that processes untrusted bytes cannot write a
/// reconciliation fact that looks like an execution fact.
#[tokio::test]
async fn ingestion_cannot_record_execution_reconciliation() {
    let (env, operator_id, run_id) = seeded().await;

    let err = insert_as(
        &env,
        run_id,
        1,
        "execution_reconciliation_recorded",
        "worker_report",
        operator_id,
    )
    .await
    .expect_err("worker_report must not record execution_reconciliation_recorded");
    assert_eq!(
        sqlstate(&err),
        "23514",
        "expected a check violation, got {err}"
    );
}

/// Negative: an operator-recorded execution reconciliation must be
/// attributed to an operator.
#[tokio::test]
async fn an_operator_execution_reconciliation_requires_attribution() {
    let (env, operator_id, run_id) = seeded().await;

    let err = insert_event(
        &env.control,
        run_id,
        1,
        "execution_reconciliation_recorded",
        "operator",
        None,
    )
    .await
    .expect_err("an unattributed operator reconciliation must be rejected");
    assert_eq!(
        sqlstate(&err),
        "23514",
        "expected a check violation, got {err}"
    );

    insert_event(
        &env.control,
        run_id,
        1,
        "execution_reconciliation_recorded",
        "operator",
        Some(operator_id),
    )
    .await
    .expect("an attributed operator reconciliation must succeed");
}

/// Negative: reconciliation has no undiscriminated kind, so a reconciliation
/// event cannot be recorded without saying which scope it is.
#[tokio::test]
async fn the_unscoped_reconciliation_kind_does_not_exist() {
    let (env, _operator_id, run_id) = seeded().await;

    let err = insert_event(
        &env.ingestion,
        run_id,
        1,
        "reconciliation_recorded",
        "worker_report",
        None,
    )
    .await
    .expect_err("an unscoped reconciliation kind must be rejected");
    assert_eq!(
        sqlstate(&err),
        "22P02",
        "expected an invalid enum value, got {err}"
    );
}

/// Negative: every pair the ownership rules forbid is rejected by a check
/// constraint, even when asserted through the actor's own role.
#[tokio::test]
async fn every_forbidden_actor_kind_pair_is_rejected() {
    let (env, operator_id, run_id) = seeded().await;
    let pairs = forbidden_pairs();
    assert_eq!(pairs.len(), 64, "forbidden-pair table changed");

    for (kind, actor) in pairs {
        let err = insert_as(&env, run_id, 1, kind, actor, operator_id)
            .await
            .expect_err(&format!("{actor} must not record {kind}"));
        assert_eq!(
            sqlstate(&err),
            "23514",
            "{actor} recording {kind}: expected a check violation, got {err}"
        );
    }
}

/// Positive control: every documented owner can record its kinds, including
/// each kind on the `worker_report` allowlist.
#[tokio::test]
async fn every_owner_can_record_its_event_kinds() {
    let (env, operator_id, run_id) = seeded().await;
    let mut sequence = 0_i64;

    for (kind, owners) in OWNED_KINDS {
        for actor in owners {
            sequence += 1;
            insert_as(&env, run_id, sequence, kind, actor, operator_id)
                .await
                .unwrap_or_else(|e| panic!("{actor} recording {kind} must succeed: {e}"));
        }
    }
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
