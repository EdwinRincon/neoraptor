//! Gate A: actor-kind binding, event-kind ownership, and the recorded-decision
//! constraints on `run_events`, and the connection-identity check every service connection must pass
//! (docs/m1-protocol.md#per-service-database-roles-and-table-privileges,
//! docs/domain-model.md#event-ownership, docs/testing.md).

mod common;

use common::{
    TestEnv, seed_attempt_chain, seed_deployment_identity, seed_operator, seed_run, sqlstate,
    start_env,
};
use uuid::Uuid;

const ACTORS: [&str; 4] = ["operator", "control_service", "broker", "worker_report"];

/// Every event kind, and the actors allowed to record it.
const OWNED_KINDS: [(&str, &[&str]); 23] = [
    ("run_created", &["operator"]),
    ("approval_recorded", &["operator"]),
    ("policy_revoked", &["operator"]),
    ("run_aborted", &["operator"]),
    ("capture_closed_unverified", &["operator"]),
    ("request_proposed", &["control_service"]),
    ("attempt_prepared", &["control_service"]),
    ("dispatch_intent", &["control_service"]),
    ("start_busy", &["control_service"]),
    ("policy_evaluated", &["control_service"]),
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
    // Ingestion alone changes the accounting row. Execution reconciliation is
    // never ingestion's (docs/domain-model.md#event-ownership).
    ("accounting_reconciliation_recorded", &["worker_report"]),
    (
        "execution_reconciliation_recorded",
        &["broker", "control_service", "operator"],
    ),
    (
        "cancellation_requested",
        &["operator", "control_service", "broker"],
    ),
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
    if kind == "policy_evaluated" {
        // Its payload is constrained too, so it needs a valid one here.
        let decision = Decision::denied(env, run_id).await;
        return decision
            .insert(pool_for(env, actor), sequence, actor, actor_operator_id)
            .await;
    }
    if matches!(
        kind,
        "attempt_prepared" | "attempt_outcome_recorded" | "launch_denied"
    ) {
        // An outcome must state itself, a denial its reason, and the first two must name
        // the run's attempt.
        return sqlx::query(
            "INSERT INTO neoraptor.run_events \
             (id, run_id, event_sequence, schema_version, kind, actor, actor_operator_id, \
              actor_reference, attempt_id, payload, recorded_at) \
             SELECT $1, $2, $3, 1, $4::neoraptor.event_kind, $5::neoraptor.actor_kind, $6, \
                    'test', id, CASE $4 WHEN 'attempt_prepared' THEN '{}'::jsonb \
                                        WHEN 'launch_denied' \
                                          THEN '{\"reason\":\"policy_expired\"}'::jsonb \
                                        ELSE '{\"outcome\":\"unknown\"}'::jsonb END, now() \
             FROM neoraptor.execution_attempts WHERE run_id = $2",
        )
        .bind(Uuid::now_v7())
        .bind(run_id)
        .bind(sequence)
        .bind(kind)
        .bind(actor)
        .bind(actor_operator_id)
        .execute(pool_for(env, actor))
        .await
        .map(|done| assert_eq!(done.rows_affected(), 1, "the run needs an attempt"));
    }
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

/// A `policy_evaluated` event for the run's approval. The run needs
/// `seed_attempt_chain`.
struct Decision {
    run_id: Uuid,
    request_id: Uuid,
    policy_id: Uuid,
    attempt_id: Option<Uuid>,
    /// JSON text.
    payload: String,
}

impl Decision {
    async fn denied(env: &TestEnv, run_id: Uuid) -> Self {
        let (request_id, policy_id, payload): (Uuid, Uuid, String) = sqlx::query_as(
            "SELECT request_id, policy_revision_id, \
                    jsonb_build_object('decision', 'denied', 'reason', 'policy_expired', \
                        'approval_id', id, 'requested_by', operator_id, \
                        'fixture_config_revision_id', fixture_config_revision_id, \
                        'execution_config_revision_id', execution_config_revision_id, \
                        'evaluated_at_unix_us', 1)::text \
             FROM neoraptor.approvals WHERE run_id = $1",
        )
        .bind(run_id)
        .fetch_one(&env.migrator)
        .await
        .expect("read the approval");
        Self {
            run_id,
            request_id,
            policy_id,
            attempt_id: None,
            payload,
        }
    }

    async fn insert(
        &self,
        pool: &sqlx::PgPool,
        sequence: i64,
        actor: &str,
        actor_operator_id: Option<Uuid>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO neoraptor.run_events \
             (id, run_id, event_sequence, schema_version, kind, actor, actor_operator_id, \
              actor_reference, request_id, policy_revision_id, attempt_id, payload, recorded_at) \
             VALUES ($1, $2, $3, 1, 'policy_evaluated', $4::neoraptor.actor_kind, $5, 'test', \
                     $6, $7, $8, $9::jsonb, now())",
        )
        .bind(Uuid::now_v7())
        .bind(self.run_id)
        .bind(sequence)
        .bind(actor)
        .bind(actor_operator_id)
        .bind(self.request_id)
        .bind(self.policy_id)
        .bind(self.attempt_id)
        .bind(&self.payload)
        .execute(pool)
        .await
        .map(|_| ())
    }
}

fn constraint(err: &sqlx::Error) -> Option<&str> {
    err.as_database_error().and_then(|e| e.constraint())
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
        2,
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
        2,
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
        2,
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

    insert_event(&env.broker, run_id, 2, "launch_authorized", "broker", None)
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
        2,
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
    seed_attempt_chain(&env, run_id, operator_id).await;

    let err = insert_as(
        &env,
        run_id,
        2,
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
        2,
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
        2,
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
        2,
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
        2,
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

/// Negative: closing a run's capture must name the operator who did it.
#[tokio::test]
async fn a_capture_closure_requires_attribution() {
    let (env, _operator_id, run_id) = seeded().await;
    let err = insert_event(
        &env.control,
        run_id,
        2,
        "capture_closed_unverified",
        "operator",
        None,
    )
    .await
    .expect_err("an unattributed closure must be rejected");
    assert_eq!(sqlstate(&err), "23514", "{err}");
}

/// Negative: `attempt_outcome_recorded` is the only record of an interruption.
#[tokio::test]
async fn the_attempt_interrupted_kind_does_not_exist() {
    let (env, _operator_id, run_id) = seeded().await;
    let err = insert_event(
        &env.control,
        run_id,
        2,
        "attempt_interrupted",
        "control_service",
        None,
    )
    .await
    .expect_err("the kind must not exist");
    assert_eq!(sqlstate(&err), "22P02", "{err}");
}

/// Negative: every pair the ownership rules forbid is rejected by a check
/// constraint, even when asserted through the actor's own role.
#[tokio::test]
async fn every_forbidden_actor_kind_pair_is_rejected() {
    let (env, operator_id, run_id) = seeded().await;
    seed_attempt_chain(&env, run_id, operator_id).await;
    let pairs = forbidden_pairs();
    assert_eq!(pairs.len(), 64, "forbidden-pair table changed");

    for (kind, actor) in pairs {
        // The only sequence its kind may take, so ownership is what refuses it.
        let sequence = if kind == "run_created" { 1 } else { 2 };
        let err = insert_as(&env, run_id, sequence, kind, actor, operator_id)
            .await
            .expect_err(&format!("{actor} must not record {kind}"));
        assert_eq!(
            sqlstate(&err),
            "23514",
            "{actor} recording {kind}: expected a check violation, got {err}"
        );
        if kind == "policy_evaluated" {
            assert_eq!(
                constraint(&err),
                Some("run_events_control_service_kinds"),
                "{actor} must be refused for ownership, not payload"
            );
        }
    }
}

async fn insert_outcome_in_another_run(
    env: &TestEnv,
    operator_id: Uuid,
    run_id: Uuid,
    actor: &str,
) {
    let (tenant_id, engagement_id): (Uuid, Uuid) =
        sqlx::query_as("SELECT tenant_id, engagement_id FROM neoraptor.runs WHERE id = $1")
            .bind(run_id)
            .fetch_one(&env.control)
            .await
            .expect("read the run");
    let other = seed_run(env, operator_id, tenant_id, engagement_id).await;
    seed_attempt_chain(env, other, operator_id).await;
    insert_as(
        env,
        other,
        2,
        "attempt_outcome_recorded",
        actor,
        operator_id,
    )
    .await
    .unwrap_or_else(|e| panic!("{actor} recording an outcome must succeed: {e}"));
}

/// Positive control: every documented owner can record its kinds, including
/// each kind on the `worker_report` allowlist.
#[tokio::test]
async fn every_owner_can_record_its_event_kinds() {
    let (env, operator_id, run_id) = seeded().await;
    seed_attempt_chain(&env, run_id, operator_id).await;
    // `seeded` recorded `run_created`, which a run holds exactly once.
    let mut sequence = 1_i64;

    for (kind, owners) in OWNED_KINDS
        .into_iter()
        .filter(|(kind, _)| *kind != "run_created")
    {
        for actor in owners {
            if kind == "attempt_outcome_recorded" && *actor != owners[0] {
                // An attempt has one outcome, so the other owner needs its own run.
                insert_outcome_in_another_run(&env, operator_id, run_id, actor).await;
                continue;
            }
            sequence += 1;
            insert_as(&env, run_id, sequence, kind, actor, operator_id)
                .await
                .unwrap_or_else(|e| panic!("{actor} recording {kind} must succeed: {e}"));
        }
    }
}

/// Negative: a recorded decision has exactly the documented fields, and only
/// an allowed one references an attempt.
#[tokio::test]
async fn a_malformed_decision_is_rejected() {
    let (env, operator_id, run_id) = seeded().await;
    let chain = seed_attempt_chain(&env, run_id, operator_id).await;
    let valid = Decision::denied(&env, run_id).await.payload;
    let without_reason = valid.replace("\"reason\": \"policy_expired\", ", "");
    assert_ne!(without_reason, valid);
    let allowed = without_reason.replace("\"denied\"", "\"allowed\"");
    let attempt = Some(chain.attempt_id);

    let cases = [
        ("an empty payload", "{}".to_string(), None),
        ("a non-object payload", "[]".to_string(), None),
        ("a denial without a reason", without_reason, None),
        (
            "an unknown reason",
            valid.replace("policy_expired", "because"),
            None,
        ),
        (
            "a reason only the broker has",
            valid.replace("policy_expired", "operator_not_active"),
            None,
        ),
        (
            "an unknown field",
            valid.replacen('{', "{\"note\": \"text\", ", 1),
            None,
        ),
        (
            "a time that is not a number",
            valid.replace("_unix_us\": 1", "_unix_us\": \"1\""),
            None,
        ),
        ("a denial with an attempt", valid.clone(), attempt),
        ("an allow without an attempt", allowed.clone(), None),
        (
            "an allow with a reason",
            valid.replace("\"denied\"", "\"allowed\""),
            attempt,
        ),
    ];
    for (name, payload, attempt_id) in cases {
        let decision = Decision {
            payload,
            attempt_id,
            ..Decision::denied(&env, run_id).await
        };
        let err = decision
            .insert(&env.control, 2, "control_service", None)
            .await
            .expect_err(name);
        let rule = match name {
            "a denial without a reason" | "an unknown reason" | "a reason only the broker has" => {
                "run_events_denial_reason"
            }
            _ => "run_events_policy_evaluated_payload",
        };
        assert_eq!(constraint(&err), Some(rule), "{name}: {err}");
    }

    Decision {
        payload: allowed,
        attempt_id: attempt,
        ..Decision::denied(&env, run_id).await
    }
    .insert(&env.control, 2, "control_service", None)
    .await
    .expect("a well-formed allow must succeed");
}

/// Admission happens at once, so only the broker can find an attempt too old.
#[tokio::test]
async fn admission_cannot_record_dispatch_expired() {
    let (env, operator_id, run_id) = seeded().await;
    seed_attempt_chain(&env, run_id, operator_id).await;
    let denied = Decision::denied(&env, run_id).await;
    let decision = Decision {
        payload: denied.payload.replace("policy_expired", "dispatch_expired"),
        ..denied
    };
    let err = decision
        .insert(&env.control, 2, "control_service", None)
        .await
        .expect_err("a reason of the broker");
    assert_eq!(constraint(&err), Some("run_events_denial_reason"), "{err}");
}

/// Negative: the database bounds denials even if the application does not.
#[tokio::test]
async fn a_duplicate_denial_is_rejected() {
    let (env, operator_id, run_id) = seeded().await;
    seed_attempt_chain(&env, run_id, operator_id).await;
    let decision = Decision::denied(&env, run_id).await;
    decision
        .insert(&env.control, 2, "control_service", None)
        .await
        .expect("first denial");
    let err = decision
        .insert(&env.control, 3, "control_service", None)
        .await
        .expect_err("the same denial again");
    assert_eq!(constraint(&err), Some("uniq_run_event_denial"), "{err}");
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
