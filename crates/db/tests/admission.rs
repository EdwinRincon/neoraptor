//! Gate A: admission, start idempotency, and their locks.

mod common;

use common::{
    Phases, TestEnv, commit_acknowledgement_losing_control_pool, seed_deployment_identity,
    seed_operator, seed_run, sqlstate, start_env,
};
use neoraptor::domain::{AdmissionRejection, ApprovalBindingError, AuthorizationDenial};
use neoraptor_db::admission::{StartError, StartRequest, StartResult, start_run};
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

const LIMITS: &str = r#"{"execution_runtime_ms":30000,"connect_timeout_ms":5000,
    "response_header_bytes":16384,"artifact_capture_bytes":1048576,"run_capture_bytes":4194304,
    "worker_memory_bytes":268435456,"worker_cpu_cores":1,"worker_processes":16,
    "writable_temp_bytes":1048576}"#;

/// Start of the fixed validity window used by clock-driven tests, in
/// microseconds since the Unix epoch.
const OPENS: i64 = 1_800_000_000_000_000;
const CLOSES: i64 = OPENS + 10_000_000;

/// Declares a clock that reads `$now`, so a test decides what time it is.
macro_rules! test_clock {
    ($clock:ident, $now:ident, $start:expr) => {
        static $now: AtomicI64 = AtomicI64::new($start);
        fn $clock() -> SystemTime {
            UNIX_EPOCH + Duration::from_micros($now.load(Ordering::SeqCst).unsigned_abs())
        }
    };
}

/// One stored `policy_evaluated` event.
#[derive(Debug, sqlx::FromRow)]
struct Decision {
    decision: String,
    reason: Option<String>,
    request_id: Uuid,
    policy_revision_id: Uuid,
    attempt_id: Option<Uuid>,
    approval_id: Uuid,
    requested_by: Uuid,
    evaluated_at: i64,
}

struct Ctx {
    env: TestEnv,
    operator_id: Uuid,
    tenant: (Uuid, Uuid),
}

/// A run with an approved request, ready to start.
#[derive(Clone, Copy)]
struct Prepared {
    run_id: Uuid,
    request_id: Uuid,
    approval_id: Uuid,
    policy_id: Uuid,
}

impl Ctx {
    async fn new() -> Self {
        let env = start_env().await;
        let operator_id = seed_operator(&env).await;
        let tenant = seed_deployment_identity(&env).await;
        Self {
            env,
            operator_id,
            tenant,
        }
    }

    async fn prepare(&self, revision: i32) -> Prepared {
        self.prepare_with(revision, LIMITS).await
    }

    async fn prepare_with(&self, revision: i32, approved_limits: &str) -> Prepared {
        let run_id = seed_run(&self.env, self.operator_id, self.tenant.0, self.tenant.1).await;
        let p = Prepared {
            run_id,
            request_id: Uuid::now_v7(),
            approval_id: Uuid::now_v7(),
            policy_id: Uuid::now_v7(),
        };
        let (fixture_id, config_id) = (Uuid::now_v7(), Uuid::now_v7());
        sqlx::query(
            "INSERT INTO neoraptor.fixture_config_revisions \
             (id, revision, fixture_key, endpoint_ipv4, endpoint_port, config_digest, created_by, created_at) \
             VALUES ($1, $2, 'fixture', '127.0.0.1', 8080, $3, $4, now())",
        )
        .bind(fixture_id)
        .bind(revision)
        .bind(fixture_id.to_string())
        .bind(self.operator_id)
        .execute(&self.env.control)
        .await
        .expect("seed fixture config");
        sqlx::query(
            "INSERT INTO neoraptor.execution_config_revisions \
             (id, revision, worker_image_digest, fixture_image_digest, firewall_profile, \
              resource_limits, config_digest, created_by, created_at) \
             VALUES ($1, $2, 'sha256:0', 'sha256:0', 'default', $3::jsonb, $4, $5, now())",
        )
        .bind(config_id)
        .bind(revision)
        .bind(LIMITS)
        .bind(config_id.to_string())
        .bind(self.operator_id)
        .execute(&self.env.control)
        .await
        .expect("seed execution config");
        sqlx::query(
            "INSERT INTO neoraptor.scope_policies \
             (id, run_id, revision, fixture_config_revision_id, execution_config_revision_id, \
              policy_document, valid_from, valid_until, created_by, created_at) \
             VALUES ($1, $2, 1, $3, $4, jsonb_build_object('resource_limits', $5::jsonb), \
                     now() - interval '1 minute', now() + interval '1 hour', $6, now())",
        )
        .bind(p.policy_id)
        .bind(run_id)
        .bind(fixture_id)
        .bind(config_id)
        .bind(LIMITS)
        .bind(self.operator_id)
        .execute(&self.env.control)
        .await
        .expect("seed policy");
        sqlx::query(
            "INSERT INTO neoraptor.probe_requests \
             (id, run_id, schema_version, fixture_key, normalized_request_data, created_by, created_at) \
             VALUES ($1, $2, 1, 'fixture', '{\"fixture_key\":\"fixture\"}'::jsonb, $3, now())",
        )
        .bind(p.request_id)
        .bind(run_id)
        .bind(self.operator_id)
        .execute(&self.env.control)
        .await
        .expect("seed request");
        sqlx::query(
            "INSERT INTO neoraptor.approvals \
             (id, run_id, request_id, policy_revision_id, fixture_config_revision_id, \
              execution_config_revision_id, operator_id, approved_at, resource_limits) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, now(), $8::jsonb)",
        )
        .bind(p.approval_id)
        .bind(run_id)
        .bind(p.request_id)
        .bind(p.policy_id)
        .bind(fixture_id)
        .bind(config_id)
        .bind(self.operator_id)
        .bind(approved_limits)
        .execute(&self.env.control)
        .await
        .expect("seed approval");
        sqlx::query(
            "INSERT INTO neoraptor.run_capture_accounting \
             (run_id, capture_limit, reserved_bytes, retained_bytes, updated_at) \
             VALUES ($1, 100, 0, 0, now())",
        )
        .bind(run_id)
        .execute(&self.env.control)
        .await
        .expect("seed accounting");
        p
    }

    async fn start(&self, p: Prepared, key: &str) -> Result<StartResult, StartError> {
        self.start_at(p, key, SystemTime::now).await
    }

    async fn start_at(
        &self,
        p: Prepared,
        key: &str,
        clock: fn() -> SystemTime,
    ) -> Result<StartResult, StartError> {
        start_run(&self.env.control, &self.request(p, key), clock).await
    }

    /// Makes the policy valid for `OPENS <= now < CLOSES`.
    async fn use_fixed_window(&self, p: Prepared) {
        self.exec(&format!(
            "UPDATE neoraptor.scope_policies \
             SET valid_from = to_timestamp(0) + {OPENS} * interval '1 microsecond', \
                 valid_until = to_timestamp(0) + {CLOSES} * interval '1 microsecond' \
             WHERE id = '{}'",
            p.policy_id
        ))
        .await;
    }

    async fn revoke(&self, p: Prepared) {
        sqlx::query(
            "INSERT INTO neoraptor.policy_revocations \
             (id, run_id, policy_revision_id, operator_id, reason_code, revoked_at) \
             VALUES ($1, $2, $3, $4, 'operator_requested', now())",
        )
        .bind(Uuid::now_v7())
        .bind(p.run_id)
        .bind(p.policy_id)
        .bind(self.operator_id)
        .execute(&self.env.control)
        .await
        .expect("revoke");
    }

    /// The run's recorded decisions, in event order.
    async fn decisions(&self, run_id: Uuid) -> Vec<Decision> {
        sqlx::query_as(
            "SELECT payload ->> 'decision' AS decision, payload ->> 'reason' AS reason, \
                    request_id, policy_revision_id, attempt_id, \
                    (payload ->> 'approval_id')::uuid AS approval_id, \
                    (payload ->> 'requested_by')::uuid AS requested_by, \
                    (payload ->> 'evaluated_at_unix_us')::bigint AS evaluated_at \
             FROM neoraptor.run_events \
             WHERE run_id = $1 AND kind = 'policy_evaluated' ORDER BY event_sequence",
        )
        .bind(run_id)
        .fetch_all(&self.env.control)
        .await
        .expect("read decisions")
    }

    /// Asserts that the run's only event is one denial for `reason`, and that
    /// no key or attempt was stored. Returns the denial.
    async fn assert_only_denial(&self, p: Prepared, reason: &str) -> Decision {
        assert_eq!(self.footprint().await, (0, 0, 1));
        let decision = self.decisions(p.run_id).await.pop().expect("a decision");
        assert_eq!(decision.decision, "denied");
        assert_eq!(decision.reason.as_deref(), Some(reason));
        assert_eq!(decision.request_id, p.request_id);
        assert_eq!(decision.policy_revision_id, p.policy_id);
        assert_eq!(decision.approval_id, p.approval_id);
        assert_eq!(decision.requested_by, self.operator_id);
        assert_eq!(decision.attempt_id, None);
        decision
    }

    fn request<'a>(&self, p: Prepared, key: &'a str) -> StartRequest<'a> {
        StartRequest {
            operator_id: self.operator_id,
            run_id: p.run_id,
            request_id: p.request_id,
            approval_id: p.approval_id,
            idempotency_key: key,
        }
    }

    async fn count(&self, table: &str) -> i64 {
        sqlx::query_scalar(&format!("SELECT count(*) FROM neoraptor.{table}"))
            .fetch_one(&self.env.migrator)
            .await
            .expect("count")
    }

    /// (key records, attempts, events)
    async fn footprint(&self) -> (i64, i64, i64) {
        (
            self.count("start_idempotency").await,
            self.count("execution_attempts").await,
            self.count("run_events").await,
        )
    }

    async fn exec(&self, sql: &str) {
        sqlx::query(sql)
            .execute(&self.env.migrator)
            .await
            .expect("fixture statement");
    }
}

#[tokio::test]
async fn an_approved_start_is_accepted() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    let result = ctx.start(p, "k").await.expect("start");
    let StartResult::Accepted { attempt_id } = result else {
        panic!("expected Accepted, got {result:?}");
    };
    assert_eq!(ctx.footprint().await, (1, 1, 3));
    assert_eq!(ctx.count("execution_claims").await, 1);
    let active: Uuid =
        sqlx::query_scalar("SELECT active_attempt_id FROM neoraptor.deployment_execution_slot")
            .fetch_one(&ctx.env.control)
            .await
            .expect("slot");
    assert_eq!(active, attempt_id);
}

#[tokio::test]
async fn an_identical_retry_returns_the_original_result() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    let first = ctx.start(p, "k").await.expect("start");
    let second = ctx.start(p, "k").await.expect("retry");
    assert_eq!(first, second);
    assert_eq!(ctx.footprint().await, (1, 1, 3));
}

#[tokio::test]
async fn a_key_reused_for_another_request_conflicts() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    let other = ctx.prepare(2).await;
    ctx.start(p, "k").await.expect("start");
    let err = ctx.start(other, "k").await.unwrap_err();
    assert!(matches!(err, StartError::KeyConflict), "{err}");
    assert_eq!(ctx.footprint().await, (1, 1, 3));
}

#[tokio::test]
async fn an_accepted_start_records_the_allowed_decision() {
    test_clock!(clock, NOW, OPENS + 7);
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    ctx.use_fixed_window(p).await;
    let result = ctx.start_at(p, "k", clock).await.expect("start");
    let StartResult::Accepted { attempt_id } = result else {
        panic!("expected Accepted, got {result:?}");
    };

    let kinds: Vec<String> = sqlx::query_scalar(
        "SELECT kind::text FROM neoraptor.run_events WHERE run_id = $1 ORDER BY event_sequence",
    )
    .bind(p.run_id)
    .fetch_all(&ctx.env.control)
    .await
    .expect("event kinds");
    assert_eq!(
        kinds,
        ["policy_evaluated", "attempt_prepared", "dispatch_intent"]
    );
    let decisions = ctx.decisions(p.run_id).await;
    assert_eq!(decisions[0].decision, "allowed");
    assert_eq!(decisions[0].reason, None);
    assert_eq!(decisions[0].request_id, p.request_id);
    assert_eq!(decisions[0].policy_revision_id, p.policy_id);
    assert_eq!(decisions[0].approval_id, p.approval_id);
    assert_eq!(decisions[0].requested_by, ctx.operator_id);
    assert_eq!(decisions[0].attempt_id, Some(attempt_id));
    assert_eq!(decisions[0].evaluated_at, NOW.load(Ordering::SeqCst));
}

#[tokio::test]
async fn an_expired_policy_is_denied_and_recorded() {
    test_clock!(clock, NOW, CLOSES + 5);
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    ctx.use_fixed_window(p).await;
    let err = ctx.start_at(p, "k", clock).await.unwrap_err();
    assert!(
        matches!(err, StartError::Denied(AuthorizationDenial::PolicyExpired)),
        "{err}"
    );
    let denial = ctx.assert_only_denial(p, "policy_expired").await;
    assert_eq!(denial.evaluated_at, NOW.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_policy_before_its_validity_is_denied_and_recorded() {
    test_clock!(clock, NOW, OPENS - 1);
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    ctx.use_fixed_window(p).await;
    let err = ctx.start_at(p, "k", clock).await.unwrap_err();
    assert!(
        matches!(
            err,
            StartError::Denied(AuthorizationDenial::PolicyNotYetValid)
        ),
        "{err}"
    );
    let denial = ctx.assert_only_denial(p, "policy_not_yet_valid").await;
    assert_eq!(denial.evaluated_at, NOW.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_policy_is_expired_exactly_at_valid_until() {
    test_clock!(clock, NOW, CLOSES);
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    ctx.use_fixed_window(p).await;
    let err = ctx.start_at(p, "k", clock).await.unwrap_err();
    assert!(
        matches!(err, StartError::Denied(AuthorizationDenial::PolicyExpired)),
        "{err}"
    );
    NOW.store(CLOSES - 1, Ordering::SeqCst);
    let result = ctx.start_at(p, "k", clock).await.expect("still valid");
    assert!(matches!(result, StartResult::Accepted { .. }), "{result:?}");
}

#[tokio::test]
async fn limits_above_the_policy_are_denied_and_recorded() {
    let ctx = Ctx::new().await;
    let excessive = LIMITS.replace("\"worker_processes\":16", "\"worker_processes\":17");
    let p = ctx.prepare_with(1, &excessive).await;
    let err = ctx.start(p, "k").await.unwrap_err();
    assert!(
        matches!(
            err,
            StartError::Denied(AuthorizationDenial::Binding(
                ApprovalBindingError::ResourceLimitsExceeded
            ))
        ),
        "{err}"
    );
    ctx.assert_only_denial(p, "resource_limits_exceeded").await;
}

#[tokio::test]
async fn a_repeated_denial_is_recorded_once() {
    test_clock!(clock, NOW, CLOSES);
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    ctx.use_fixed_window(p).await;
    for attempt in 0..10 {
        let err = ctx
            .start_at(p, &format!("k{attempt}"), clock)
            .await
            .unwrap_err();
        assert!(
            matches!(err, StartError::Denied(AuthorizationDenial::PolicyExpired)),
            "{err}"
        );
        NOW.fetch_add(1, Ordering::SeqCst);
    }
    let denial = ctx.assert_only_denial(p, "policy_expired").await;
    assert_eq!(denial.evaluated_at, CLOSES, "the first evaluation is kept");
}

#[tokio::test]
async fn concurrent_identical_denials_record_one_event() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    ctx.revoke(p).await;
    let (a, b) = tokio::join!(ctx.start(p, "k1"), ctx.start(p, "k2"));
    for result in [a, b] {
        assert!(matches!(result, Err(StartError::Revoked)), "{result:?}");
    }
    ctx.assert_only_denial(p, "policy_revoked").await;
}

#[tokio::test]
async fn a_different_denial_reason_is_recorded_separately() {
    test_clock!(clock, NOW, OPENS - 1);
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    ctx.use_fixed_window(p).await;
    ctx.start_at(p, "k", clock).await.unwrap_err();
    NOW.store(CLOSES, Ordering::SeqCst);
    ctx.start_at(p, "k", clock).await.unwrap_err();
    let reasons: Vec<_> = ctx
        .decisions(p.run_id)
        .await
        .into_iter()
        .map(|d| d.reason.expect("reason"))
        .collect();
    assert_eq!(reasons, ["policy_not_yet_valid", "policy_expired"]);
}

#[tokio::test]
async fn a_denial_does_not_consume_the_idempotency_key() {
    test_clock!(clock, NOW, OPENS - 1);
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    ctx.use_fixed_window(p).await;
    ctx.start_at(p, "k", clock).await.unwrap_err();
    assert_eq!(ctx.count("start_idempotency").await, 0);
    NOW.store(OPENS, Ordering::SeqCst);
    let result = ctx.start_at(p, "k", clock).await.expect("now valid");
    assert!(matches!(result, StartResult::Accepted { .. }), "{result:?}");
}

#[tokio::test]
async fn a_request_that_is_not_evaluated_records_no_decision() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    let other = ctx.prepare(2).await;
    let unreadable = ctx
        .prepare_with(3, &LIMITS.replace('}', ",\"extra\":1}"))
        .await;
    ctx.start(p, "k").await.expect("start");

    let err = ctx.start(other, "k").await.unwrap_err();
    assert!(matches!(err, StartError::KeyConflict), "{err}");
    let mixed = Prepared {
        approval_id: p.approval_id,
        ..other
    };
    let err = ctx.start(mixed, "k2").await.unwrap_err();
    assert!(matches!(err, StartError::NotFound), "{err}");
    let err = ctx.start(unreadable, "k3").await.unwrap_err();
    assert!(matches!(err, StartError::Inconsistent), "{err}");
    ctx.exec("UPDATE neoraptor.operators SET active = false")
        .await;
    let err = ctx.start(other, "k4").await.unwrap_err();
    assert!(matches!(err, StartError::OperatorNotActive), "{err}");

    assert!(ctx.decisions(other.run_id).await.is_empty());
    assert!(ctx.decisions(unreadable.run_id).await.is_empty());
}

#[tokio::test]
async fn busy_and_rejected_starts_record_no_allowed_decision() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    let other = ctx.prepare(2).await;
    ctx.start(p, "k1").await.expect("start");
    assert_eq!(
        ctx.start(p, "k2").await.expect("second start"),
        StartResult::Rejected(AdmissionRejection::RunNotEligible)
    );
    assert_eq!(
        ctx.start(other, "k3").await.expect("busy"),
        StartResult::Busy
    );
    assert_eq!(ctx.decisions(p.run_id).await.len(), 1);
    assert!(ctx.decisions(other.run_id).await.is_empty());
}

#[tokio::test]
async fn a_lost_commit_on_a_denial_is_indeterminate_and_a_retry_is_denied() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    ctx.revoke(p).await;
    let lossy = commit_acknowledgement_losing_control_pool(&ctx.env, Phases::start()).await;
    let err = start_run(&lossy, &ctx.request(p, "k"), SystemTime::now)
        .await
        .unwrap_err();
    assert!(matches!(err, StartError::Indeterminate(_)), "{err:?}");
    let err = ctx.start(p, "k").await.unwrap_err();
    assert!(matches!(err, StartError::Revoked), "{err}");
    ctx.assert_only_denial(p, "policy_revoked").await;
}

#[tokio::test]
async fn an_unknown_limit_field_fails_closed() {
    let ctx = Ctx::new().await;
    let extra = LIMITS.replace('}', ",\"extra\":1}");
    let p = ctx.prepare_with(1, &extra).await;
    let err = ctx.start(p, "k").await.unwrap_err();
    assert!(matches!(err, StartError::Inconsistent), "{err}");
    assert_eq!(ctx.footprint().await, (0, 0, 0));
}

#[tokio::test]
async fn a_revoked_policy_is_denied_and_recorded() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    ctx.revoke(p).await;
    let err = ctx.start(p, "k").await.unwrap_err();
    assert!(matches!(err, StartError::Revoked), "{err}");
    ctx.assert_only_denial(p, "policy_revoked").await;
}

#[tokio::test]
async fn a_lost_commit_acknowledgement_is_indeterminate_and_a_retry_returns_the_committed_result() {
    let t = Phases::start();
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    t.mark("environment prepared");
    let lossy = commit_acknowledgement_losing_control_pool(&ctx.env, t).await;
    t.mark("lossy pool built");
    let err = start_run(&lossy, &ctx.request(p, "k"), SystemTime::now)
        .await
        .unwrap_err();
    t.mark(format!(
        "lossy start returned {err:?} (pool size {}, idle {})",
        lossy.size(),
        lossy.num_idle()
    ));
    assert!(
        matches!(err, StartError::Indeterminate(_)),
        "lossy start: {err:?}"
    );
    let retry = ctx.start(p, "k").await.expect("retry with the same key");
    t.mark("retry returned");
    assert!(matches!(retry, StartResult::Accepted { .. }), "{retry:?}");
    assert_eq!(ctx.footprint().await, (1, 1, 3));
}

#[tokio::test]
async fn a_superseded_policy_is_denied_and_recorded() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    // A later revision of the same run, with no revocation of the first.
    sqlx::query(
        "INSERT INTO neoraptor.scope_policies \
         (id, run_id, revision, fixture_config_revision_id, execution_config_revision_id, \
          policy_document, valid_from, valid_until, created_by, created_at) \
         SELECT $1, run_id, revision + 1, fixture_config_revision_id, \
                execution_config_revision_id, policy_document, valid_from, valid_until, \
                created_by, now() \
         FROM neoraptor.scope_policies WHERE id = $2",
    )
    .bind(Uuid::now_v7())
    .bind(p.policy_id)
    .execute(&ctx.env.control)
    .await
    .expect("insert a later policy revision");
    let err = ctx.start(p, "k").await.unwrap_err();
    assert!(matches!(err, StartError::PolicySuperseded), "{err}");
    ctx.assert_only_denial(p, "policy_superseded").await;
}

#[tokio::test]
async fn an_approval_from_another_run_is_not_found() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    let other = ctx.prepare(2).await;
    let mixed = Prepared {
        approval_id: other.approval_id,
        ..p
    };
    let err = ctx.start(mixed, "k").await.unwrap_err();
    assert!(matches!(err, StartError::NotFound), "{err}");
}

#[tokio::test]
async fn a_second_start_of_a_run_is_rejected() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    ctx.start(p, "k1").await.expect("start");
    let result = ctx.start(p, "k2").await.expect("second start");
    assert_eq!(
        result,
        StartResult::Rejected(AdmissionRejection::RunNotEligible)
    );
    assert_eq!(ctx.footprint().await, (2, 1, 3));
    assert_eq!(ctx.start(p, "k2").await.expect("retry"), result);
}

#[tokio::test]
async fn an_aborted_run_is_rejected() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    sqlx::query(
        "INSERT INTO neoraptor.run_events \
         (id, run_id, event_sequence, schema_version, kind, actor, actor_operator_id, \
          actor_reference, payload, recorded_at) \
         VALUES ($1, $2, 1, 1, 'run_aborted', 'operator', $3, 'test', '{}'::jsonb, now())",
    )
    .bind(Uuid::now_v7())
    .bind(p.run_id)
    .bind(ctx.operator_id)
    .execute(&ctx.env.control)
    .await
    .expect("abort");
    assert_eq!(
        ctx.start(p, "k").await.expect("start"),
        StartResult::Rejected(AdmissionRejection::RunNotEligible)
    );
}

#[tokio::test]
async fn an_occupied_slot_is_busy() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    let other = ctx.prepare(2).await;
    ctx.start(p, "k1").await.expect("start");
    assert_eq!(
        ctx.start(other, "k2").await.expect("busy"),
        StartResult::Busy
    );
    assert_eq!(ctx.footprint().await, (2, 1, 4));
    let kind: String =
        sqlx::query_scalar("SELECT kind::text FROM neoraptor.run_events WHERE run_id = $1")
            .bind(other.run_id)
            .fetch_one(&ctx.env.control)
            .await
            .expect("event");
    assert_eq!(kind, "start_busy");
}

#[tokio::test]
async fn a_disabled_slot_is_busy() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    ctx.exec("UPDATE neoraptor.deployment_execution_slot SET state = 'recovery_disabled'")
        .await;
    assert_eq!(ctx.start(p, "k").await.expect("busy"), StartResult::Busy);
}

#[tokio::test]
async fn an_exhausted_budget_is_rejected() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    ctx.exec("UPDATE neoraptor.run_capture_accounting SET retained_bytes = capture_limit")
        .await;
    assert_eq!(
        ctx.start(p, "k").await.expect("start"),
        StartResult::Rejected(AdmissionRejection::CaptureBudgetExhausted)
    );
}

#[tokio::test]
async fn missing_capture_accounting_fails_closed() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    ctx.exec("DELETE FROM neoraptor.run_capture_accounting")
        .await;
    let err = ctx.start(p, "k").await.unwrap_err();
    assert!(matches!(err, StartError::Inconsistent), "{err}");
    assert_eq!(ctx.footprint().await, (0, 0, 0));
}

#[tokio::test]
async fn concurrent_starts_with_one_key_give_one_result() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    let (a, b) = tokio::join!(ctx.start(p, "k"), ctx.start(p, "k"));
    assert_eq!(a.expect("first"), b.expect("second"));
    assert_eq!(ctx.footprint().await, (1, 1, 3));
}

#[tokio::test]
async fn concurrent_starts_of_two_runs_admit_one() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    let other = ctx.prepare(2).await;
    let (a, b) = tokio::join!(ctx.start(p, "k1"), ctx.start(other, "k2"));
    let results = [a.expect("first"), b.expect("second")];
    let busy = results.iter().filter(|r| **r == StartResult::Busy).count();
    assert_eq!(busy, 1, "{results:?}");
    assert_eq!(ctx.count("execution_attempts").await, 1);
}

#[tokio::test]
async fn an_empty_or_oversized_key_is_rejected() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    for key in [String::new(), "k".repeat(129)] {
        let err = ctx.start(p, &key).await.unwrap_err();
        assert!(matches!(err, StartError::InvalidKey), "{err}");
    }
    ctx.start(p, &"k".repeat(128))
        .await
        .expect("128 bytes is allowed");
}

#[tokio::test]
async fn the_database_rejects_an_oversized_key() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    let err = sqlx::query(
        "INSERT INTO neoraptor.start_idempotency \
         (id, operator_id, idempotency_key, normalized_request_data, outcome, run_id, request_id, created_at) \
         VALUES ($1, $2, repeat('k', 129), '{}'::jsonb, 'busy', $3, $4, now())",
    )
    .bind(Uuid::now_v7())
    .bind(ctx.operator_id)
    .bind(p.run_id)
    .bind(p.request_id)
    .execute(&ctx.env.control)
    .await
    .expect_err("oversized key");
    assert_eq!(sqlstate(&err), "23514", "{err}");
}

#[tokio::test]
async fn an_inactive_operator_is_refused_and_stores_nothing() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    ctx.exec("UPDATE neoraptor.operators SET active = false")
        .await;
    let err = ctx.start(p, "k").await.unwrap_err();
    assert!(matches!(err, StartError::OperatorNotActive), "{err}");
    assert_eq!(ctx.footprint().await, (0, 0, 0));
}

/// Deactivation also closes the replay of an earlier result.
#[tokio::test]
async fn an_inactive_operator_cannot_replay_a_result() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    ctx.start(p, "k").await.expect("start");
    ctx.exec("UPDATE neoraptor.operators SET active = false")
        .await;
    let err = ctx.start(p, "k").await.unwrap_err();
    assert!(matches!(err, StartError::OperatorNotActive), "{err}");
}

/// Returns once `count` backends wait on a lock, or `done` already holds.
async fn until_waiting(env: &TestEnv, count: i64, done: impl Fn() -> bool) {
    while !done() {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock'",
        )
        .fetch_one(&env.migrator)
        .await
        .expect("read pg_stat_activity");
        if waiting >= count {
            return;
        }
    }
}

fn spawn_start(
    ctx: &Ctx,
    p: Prepared,
    clock: fn() -> SystemTime,
) -> tokio::task::JoinHandle<Result<StartResult, StartError>> {
    let pool = ctx.env.control.clone();
    let operator_id = ctx.operator_id;
    tokio::spawn(async move {
        let request = StartRequest {
            operator_id,
            run_id: p.run_id,
            request_id: p.request_id,
            approval_id: p.approval_id,
            idempotency_key: "k",
        };
        start_run(&pool, &request, clock).await
    })
}

#[tokio::test]
async fn admission_waits_for_an_in_flight_deactivation() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    let mut deactivation = ctx.env.migrator.begin().await.expect("begin");
    sqlx::query("UPDATE neoraptor.operators SET active = false")
        .execute(&mut *deactivation)
        .await
        .expect("deactivate without committing");

    let start = spawn_start(&ctx, p, SystemTime::now);
    until_waiting(&ctx.env, 1, || start.is_finished()).await;
    deactivation.commit().await.expect("commit");

    let err = start.await.expect("task").expect_err("must be refused");
    assert!(matches!(err, StartError::OperatorNotActive), "{err}");
    assert_eq!(ctx.footprint().await, (0, 0, 0));
}

#[tokio::test]
async fn deactivation_waits_for_an_in_flight_admission() {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    // Holding the slot lock pauses an admission part way through.
    let mut pause = ctx.env.migrator.begin().await.expect("begin");
    sqlx::query("SELECT pg_advisory_xact_lock(1, 0)")
        .execute(&mut *pause)
        .await
        .expect("hold slot lock");
    let start = spawn_start(&ctx, p, SystemTime::now);
    until_waiting(&ctx.env, 1, || start.is_finished()).await;

    let pool = ctx.env.migrator.clone();
    let deactivation = tokio::spawn(async move {
        sqlx::query("UPDATE neoraptor.operators SET active = false")
            .execute(&pool)
            .await
    });
    until_waiting(&ctx.env, 2, || deactivation.is_finished()).await;
    assert!(
        !deactivation.is_finished(),
        "deactivation must wait for the admission"
    );
    pause.commit().await.expect("release");

    start.await.expect("task").expect("admission came first");
    deactivation
        .await
        .expect("task")
        .expect("then deactivation");
}

/// Holds the run lock of `class`, lets the policy expire while an admission
/// waits for it, and returns after checking the denial.
async fn assert_expiry_during_lock_wait(class: i32, clock: fn() -> SystemTime, now: &AtomicI64) {
    let ctx = Ctx::new().await;
    let p = ctx.prepare(1).await;
    ctx.use_fixed_window(p).await;
    let mut hold = ctx.env.migrator.begin().await.expect("begin");
    sqlx::query("SELECT pg_advisory_xact_lock($1, hashtext($2::text))")
        .bind(class)
        .bind(p.run_id)
        .execute(&mut *hold)
        .await
        .expect("hold run lock");
    let start = spawn_start(&ctx, p, clock);
    until_waiting(&ctx.env, 1, || start.is_finished()).await;
    assert!(!start.is_finished(), "admission must wait for the lock");
    now.store(CLOSES, Ordering::SeqCst);
    hold.commit().await.expect("release");

    let err = start.await.expect("task").expect_err("must be denied");
    assert!(
        matches!(err, StartError::Denied(AuthorizationDenial::PolicyExpired)),
        "{err}"
    );
    let denial = ctx.assert_only_denial(p, "policy_expired").await;
    assert_eq!(denial.evaluated_at, CLOSES);
}

#[tokio::test]
async fn a_policy_that_expires_while_waiting_for_the_authorization_lock_is_denied() {
    test_clock!(clock, NOW, CLOSES - 1);
    assert_expiry_during_lock_wait(3, clock, &NOW).await;
}

#[tokio::test]
async fn a_policy_that_expires_while_waiting_for_the_append_lock_is_denied() {
    test_clock!(clock, NOW, CLOSES - 1);
    assert_expiry_during_lock_wait(7, clock, &NOW).await;
}
