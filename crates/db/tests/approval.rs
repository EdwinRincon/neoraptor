//! Gate A: the operator commands that prepare a start
//! (docs/m1-protocol.md#preparing-a-start).

mod common;

use common::{
    LIMITS, Phases, TestEnv, commit_acknowledgement_losing_control_pool, insert_limits,
    seed_deployment_identity, seed_execution_config, seed_operator, seed_run, start_env,
    until_waiting,
};
use neoraptor::domain::{
    ApprovalBindingError, AuthorizationDenial, FixtureKey, ResourceLimitsError, ResourceLimitsInput,
};
use neoraptor_db::StorageError;
use neoraptor_db::admission::{StartError, StartRequest, StartResult, start_run};
use neoraptor_db::approval::{
    ApproveError, ApproveRequest, Denial, ProposeError, ProposeRequest, approve_request,
    propose_request,
};
use neoraptor_db::policy::{CreatePolicy, CreatePolicyError, create_policy};
use neoraptor_db::stop::{AbortRun, RevocationReason, RevokePolicy, abort_run, revoke_policy};
use sqlx::PgPool;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

const HOUR: Duration = Duration::from_secs(3600);

struct Ctx {
    env: TestEnv,
    operator_id: Uuid,
    tenant: (Uuid, Uuid),
}

/// The three commands of one run.
#[derive(Clone)]
struct Plan {
    policy: CreatePolicy,
    request: ProposeRequest,
    approval: ApproveRequest,
}

fn key(value: &str) -> FixtureKey {
    FixtureKey::try_new(value).expect("fixture key")
}

/// The values of [`LIMITS`].
fn limits() -> ResourceLimitsInput {
    let value = |name| {
        let (_, value) = LIMITS.iter().find(|(n, _)| *n == name).expect("limit");
        value.unsigned_abs()
    };
    let small = |name| u32::try_from(value(name)).expect("small limit");
    ResourceLimitsInput {
        execution_runtime: Duration::from_millis(value("execution_runtime_ms")),
        connect_timeout: Duration::from_millis(value("connect_timeout_ms")),
        response_header_bytes: value("response_header_bytes"),
        artifact_capture_bytes: value("artifact_capture_bytes"),
        run_capture_bytes: value("run_capture_bytes"),
        worker_memory_bytes: value("worker_memory_bytes"),
        worker_cpu_cores: small("worker_cpu_cores"),
        worker_processes: small("worker_processes"),
        writable_temp_bytes: value("writable_temp_bytes"),
    }
}

impl Ctx {
    /// A deployment without a configuration.
    async fn unconfigured() -> Self {
        let env = start_env().await;
        let operator_id = seed_operator(&env).await;
        let tenant = seed_deployment_identity(&env).await;
        Self {
            env,
            operator_id,
            tenant,
        }
    }

    async fn new() -> Self {
        let ctx = Self::unconfigured().await;
        ctx.configure_fixture(1).await;
        ctx.configure_execution().await;
        ctx
    }

    async fn configure_fixture(&self, revision: i32) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO neoraptor.fixture_config_revisions \
             (id, revision, fixture_key, endpoint_ipv4, endpoint_port, \
              created_by, created_at) \
             VALUES ($1, $2, 'fixture', '10.0.0.5', 8080, $3, now())",
        )
        .bind(id)
        .bind(revision)
        .bind(self.operator_id)
        .execute(&self.env.control)
        .await
        .expect("configure the fixture");
        id
    }

    async fn configure_execution(&self) -> Uuid {
        let ceiling = insert_limits(&self.env.control, &[]).await.expect("limits");
        seed_execution_config(&self.env, self.operator_id, ceiling).await
    }

    async fn plan(&self) -> Plan {
        let run_id = seed_run(&self.env, self.operator_id, self.tenant.0, self.tenant.1).await;
        self.plan_for(run_id)
    }

    fn plan_for(&self, run_id: Uuid) -> Plan {
        let operator_id = self.operator_id;
        let now = SystemTime::now();
        let policy = CreatePolicy {
            policy_revision_id: Uuid::now_v7(),
            run_id,
            operator_id,
            fixture_key: key("fixture"),
            valid_from: now - HOUR,
            valid_until: now + HOUR,
            limits: limits(),
        };
        let request = ProposeRequest {
            request_id: Uuid::now_v7(),
            run_id,
            operator_id,
            fixture_key: key("fixture"),
        };
        let approval = ApproveRequest {
            approval_id: Uuid::now_v7(),
            run_id,
            request_id: request.request_id,
            policy_revision_id: policy.policy_revision_id,
            operator_id,
        };
        Plan {
            policy,
            request,
            approval,
        }
    }

    /// A plan whose policy and request are stored.
    async fn proposed(&self) -> Plan {
        let plan = self.plan().await;
        self.create(&plan.policy).await.expect("create the policy");
        self.propose(&plan.request).await.expect("propose");
        plan
    }

    async fn create(&self, policy: &CreatePolicy) -> Result<(), CreatePolicyError> {
        create_policy(&self.env.control, policy).await
    }

    async fn propose(&self, request: &ProposeRequest) -> Result<(), ProposeError> {
        propose_request(&self.env.control, request).await
    }

    async fn approve(&self, approval: &ApproveRequest) -> Result<(), ApproveError> {
        approve_request(&self.env.control, approval, SystemTime::now).await
    }

    async fn start(&self, plan: &Plan) -> Result<StartResult, StartError> {
        let request = StartRequest {
            operator_id: self.operator_id,
            run_id: plan.approval.run_id,
            request_id: plan.approval.request_id,
            approval_id: plan.approval.approval_id,
            idempotency_key: "key",
        };
        start_run(&self.env.control, &request, SystemTime::now).await
    }

    async fn abort(&self, run_id: Uuid) {
        let request = AbortRun {
            run_id,
            operator_id: self.operator_id,
        };
        abort_run(&self.env.control, &request).await.expect("abort");
    }

    async fn revoke(&self, policy: &CreatePolicy) {
        let request = RevokePolicy {
            run_id: policy.run_id,
            policy_revision_id: policy.policy_revision_id,
            operator_id: self.operator_id,
            reason: RevocationReason::SecurityConcern,
        };
        revoke_policy(&self.env.control, &request)
            .await
            .expect("revoke");
    }

    async fn kinds(&self, run_id: Uuid) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT kind::text FROM neoraptor.run_events WHERE run_id = $1 ORDER BY event_sequence",
        )
        .bind(run_id)
        .fetch_all(&self.env.control)
        .await
        .expect("event kinds")
    }

    /// The run's policies by revision, with the reason each was revoked.
    async fn policies(&self, run_id: Uuid) -> Vec<(Uuid, i32, Option<String>)> {
        sqlx::query_as(
            "SELECT p.id, p.revision, r.reason_code::text FROM neoraptor.scope_policies p \
             LEFT JOIN neoraptor.policy_revocations r \
               ON r.run_id = p.run_id AND r.policy_revision_id = p.id \
             WHERE p.run_id = $1 ORDER BY p.revision",
        )
        .bind(run_id)
        .fetch_all(&self.env.control)
        .await
        .expect("policies")
    }

    /// Rows of every table these commands write.
    async fn rows(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM neoraptor.scope_policies) \
                  + (SELECT count(*) FROM neoraptor.resource_limits) \
                  + (SELECT count(*) FROM neoraptor.policy_revocations) \
                  + (SELECT count(*) FROM neoraptor.probe_requests) \
                  + (SELECT count(*) FROM neoraptor.approvals) \
                  + (SELECT count(*) FROM neoraptor.run_events)",
        )
        .fetch_one(&self.env.migrator)
        .await
        .expect("count rows")
    }
}

#[tokio::test]
async fn a_run_goes_from_a_policy_to_an_accepted_start() {
    let ctx = Ctx::new().await;
    let plan = ctx.proposed().await;
    ctx.approve(&plan.approval).await.expect("approve");
    let started = ctx.start(&plan).await.expect("start");
    assert!(matches!(started, StartResult::Accepted { .. }));
    assert_eq!(
        ctx.kinds(plan.policy.run_id).await,
        [
            "run_created",
            "request_proposed",
            "approval_recorded",
            "policy_evaluated",
            "attempt_prepared",
            "dispatch_intent"
        ]
    );
}

#[tokio::test]
async fn an_approval_binds_what_its_policy_names() {
    let ctx = Ctx::unconfigured().await;
    ctx.configure_fixture(1).await;
    let fixture = ctx.configure_fixture(2).await;
    let execution = ctx.configure_execution().await;
    let mut plan = ctx.plan().await;
    plan.policy.limits.worker_processes = 3;
    ctx.create(&plan.policy).await.expect("create the policy");
    ctx.propose(&plan.request).await.expect("propose");
    ctx.approve(&plan.approval).await.expect("approve");

    let bound: (Uuid, Uuid, Uuid, i32) = sqlx::query_as(
        "SELECT a.operator_id, a.fixture_config_revision_id, a.execution_config_revision_id, \
                l.worker_processes \
         FROM neoraptor.approvals a \
         JOIN neoraptor.resource_limits l ON l.id = a.resource_limits_id WHERE a.id = $1",
    )
    .bind(plan.approval.approval_id)
    .fetch_one(&ctx.env.control)
    .await
    .expect("approval");
    assert_eq!(bound, (ctx.operator_id, fixture, execution, 3));

    let event: (Option<Uuid>, Option<Uuid>, Option<Uuid>, String) = sqlx::query_as(
        "SELECT actor_operator_id, request_id, policy_revision_id, payload ->> 'approval_id' \
         FROM neoraptor.run_events WHERE run_id = $1 AND kind = 'approval_recorded'",
    )
    .bind(plan.approval.run_id)
    .fetch_one(&ctx.env.control)
    .await
    .expect("event");
    assert_eq!(
        event,
        (
            Some(ctx.operator_id),
            Some(plan.approval.request_id),
            Some(plan.approval.policy_revision_id),
            plan.approval.approval_id.to_string(),
        )
    );
}

#[tokio::test]
async fn a_new_policy_revision_revokes_the_previous_one() {
    let ctx = Ctx::new().await;
    let first = ctx.proposed().await;
    ctx.approve(&first.approval).await.expect("approve");
    let run_id = first.policy.run_id;
    let second = ctx.plan_for(run_id);
    ctx.create(&second.policy).await.expect("second revision");

    let superseded = Some("superseded_by_new_revision".to_string());
    assert_eq!(
        ctx.policies(run_id).await,
        [
            (first.policy.policy_revision_id, 1, superseded.clone()),
            (second.policy.policy_revision_id, 2, None),
        ]
    );
    assert_eq!(
        ctx.kinds(run_id).await.last().expect("event"),
        "policy_revoked"
    );
    let err = ctx.start(&first).await.unwrap_err();
    assert!(matches!(err, StartError::Refused(Denial::Revoked)), "{err}");

    // A revision that an operator already revoked keeps its own reason.
    ctx.revoke(&second.policy).await;
    let third = ctx.plan_for(run_id);
    ctx.create(&third.policy).await.expect("third revision");
    let reasons: Vec<_> = ctx
        .policies(run_id)
        .await
        .into_iter()
        .map(|p| p.2)
        .collect();
    assert_eq!(
        reasons,
        [superseded, Some("security_concern".to_string()), None]
    );
}

#[tokio::test]
async fn a_policy_with_an_invalid_window_is_refused() {
    let ctx = Ctx::new().await;
    let plan = ctx.plan().await;
    let now = SystemTime::now();
    let before = ctx.rows().await;
    for (valid_from, valid_until) in [
        (now, now),
        (now + HOUR, now),
        (UNIX_EPOCH - HOUR, now),
        // Equal at the stored precision.
        (UNIX_EPOCH, UNIX_EPOCH + Duration::from_nanos(900)),
    ] {
        let policy = CreatePolicy {
            valid_from,
            valid_until,
            ..plan.policy.clone()
        };
        let err = ctx.create(&policy).await.unwrap_err();
        assert!(matches!(err, CreatePolicyError::InvalidWindow), "{err}");
    }
    assert_eq!(ctx.rows().await, before);
}

#[tokio::test]
async fn policy_limits_must_be_valid_and_within_the_deployments() {
    let ctx = Ctx::new().await;
    let plan = ctx.plan().await;
    let before = ctx.rows().await;
    let with = |limits| CreatePolicy {
        limits,
        ..plan.policy.clone()
    };

    // Zero at the stored precision.
    let too_short = with(ResourceLimitsInput {
        connect_timeout: Duration::from_micros(900),
        ..limits()
    });
    let err = ctx.create(&too_short).await.unwrap_err();
    assert!(
        matches!(
            err,
            CreatePolicyError::InvalidLimits(ResourceLimitsError::ZeroConnectTimeout)
        ),
        "{err}"
    );
    for worker_memory_bytes in [limits().worker_memory_bytes + 1, u64::MAX] {
        let too_large = with(ResourceLimitsInput {
            worker_memory_bytes,
            ..limits()
        });
        let err = ctx.create(&too_large).await.unwrap_err();
        assert!(
            matches!(err, CreatePolicyError::LimitsExceedDeployment),
            "{err}"
        );
    }
    assert_eq!(ctx.rows().await, before);
}

#[tokio::test]
async fn a_policy_needs_a_configured_fixture_and_execution() {
    let ctx = Ctx::unconfigured().await;
    let plan = ctx.plan().await;
    let err = ctx.create(&plan.policy).await.unwrap_err();
    assert!(
        matches!(err, CreatePolicyError::FixtureNotConfigured),
        "{err}"
    );
    ctx.configure_fixture(1).await;
    let err = ctx.create(&plan.policy).await.unwrap_err();
    assert!(
        matches!(err, CreatePolicyError::ExecutionConfigMissing),
        "{err}"
    );
}

#[tokio::test]
async fn an_identical_retry_succeeds_and_writes_nothing() {
    let ctx = Ctx::new().await;
    let plan = ctx.proposed().await;
    ctx.approve(&plan.approval).await.expect("approve");
    // Neither later configuration nor the end of the run changes a past result.
    ctx.configure_fixture(2).await;
    ctx.abort(plan.policy.run_id).await;
    let before = ctx.rows().await;
    ctx.create(&plan.policy).await.expect("policy retry");
    ctx.propose(&plan.request).await.expect("request retry");
    ctx.approve(&plan.approval).await.expect("approval retry");
    assert_eq!(ctx.rows().await, before);
}

#[tokio::test]
async fn an_id_reused_for_different_content_conflicts() {
    let ctx = Ctx::new().await;
    let plan = ctx.proposed().await;
    ctx.approve(&plan.approval).await.expect("approve");
    let other = ctx.proposed().await;
    let operator_id = seed_operator(&ctx.env).await;
    let before = ctx.rows().await;

    let same = || plan.policy.clone();
    for policy in [
        CreatePolicy {
            run_id: other.policy.run_id,
            ..same()
        },
        CreatePolicy {
            operator_id,
            ..same()
        },
        CreatePolicy {
            fixture_key: key("other"),
            ..same()
        },
        CreatePolicy {
            valid_from: plan.policy.valid_from + HOUR / 2,
            ..same()
        },
        CreatePolicy {
            valid_until: plan.policy.valid_until + HOUR,
            ..same()
        },
        CreatePolicy {
            limits: ResourceLimitsInput {
                worker_processes: 3,
                ..limits()
            },
            ..same()
        },
    ] {
        let err = ctx.create(&policy).await.unwrap_err();
        assert!(matches!(err, CreatePolicyError::Conflict), "{err}");
    }

    let same = || plan.request.clone();
    for request in [
        ProposeRequest {
            run_id: other.request.run_id,
            ..same()
        },
        ProposeRequest {
            operator_id,
            ..same()
        },
        ProposeRequest {
            fixture_key: key("other"),
            ..same()
        },
    ] {
        let err = ctx.propose(&request).await.unwrap_err();
        assert!(matches!(err, ProposeError::Conflict), "{err}");
    }

    let same = plan.approval;
    for approval in [
        ApproveRequest {
            operator_id,
            ..same
        },
        ApproveRequest {
            request_id: other.approval.request_id,
            ..same
        },
        ApproveRequest {
            policy_revision_id: other.approval.policy_revision_id,
            ..same
        },
        ApproveRequest {
            run_id: other.approval.run_id,
            ..same
        },
    ] {
        let err = ctx.approve(&approval).await.unwrap_err();
        assert!(matches!(err, ApproveError::Conflict), "{err}");
    }
    assert_eq!(ctx.rows().await, before);
}

#[tokio::test]
async fn a_run_that_started_or_ended_accepts_no_preparation() {
    let ctx = Ctx::new().await;
    let started = ctx.proposed().await;
    ctx.approve(&started.approval).await.expect("approve");
    ctx.start(&started).await.expect("start");
    let aborted = ctx.proposed().await;
    ctx.abort(aborted.policy.run_id).await;

    for plan in [started, aborted] {
        let before = ctx.rows().await;
        let again = ctx.plan_for(plan.policy.run_id);
        let err = ctx.create(&again.policy).await.unwrap_err();
        assert!(matches!(err, CreatePolicyError::RunNotOpen), "{err}");
        let err = ctx.propose(&again.request).await.unwrap_err();
        assert!(matches!(err, ProposeError::RunNotOpen), "{err}");
        let approval = ApproveRequest {
            approval_id: Uuid::now_v7(),
            ..plan.approval
        };
        let err = ctx.approve(&approval).await.unwrap_err();
        assert!(matches!(err, ApproveError::RunNotOpen), "{err}");
        assert_eq!(ctx.rows().await, before);
    }
}

#[tokio::test]
async fn what_is_not_in_the_run_is_not_found() {
    let ctx = Ctx::new().await;
    let unknown = ctx.plan_for(Uuid::now_v7());
    let err = ctx.create(&unknown.policy).await.unwrap_err();
    assert!(matches!(err, CreatePolicyError::NotFound), "{err}");
    let err = ctx.propose(&unknown.request).await.unwrap_err();
    assert!(matches!(err, ProposeError::NotFound), "{err}");

    let (a, b) = (ctx.proposed().await, ctx.proposed().await);
    for approval in [
        unknown.approval,
        ApproveRequest {
            request_id: b.approval.request_id,
            ..a.approval
        },
        ApproveRequest {
            policy_revision_id: b.approval.policy_revision_id,
            ..a.approval
        },
    ] {
        let err = ctx.approve(&approval).await.unwrap_err();
        assert!(matches!(err, ApproveError::NotFound), "{err}");
    }
}

/// Approval applies the check that admission applies, so an operator never holds
/// an approval that could not start.
#[tokio::test]
async fn an_approval_that_could_never_start_is_refused_and_not_stored() {
    let ctx = Ctx::new().await;
    let revoked = ctx.proposed().await;
    ctx.revoke(&revoked.policy).await;

    let mut expired = ctx.plan().await;
    expired.policy.valid_until = SystemTime::now() - HOUR / 2;
    ctx.create(&expired.policy).await.expect("past policy");
    ctx.propose(&expired.request).await.expect("propose");

    let mut mismatched = ctx.plan().await;
    mismatched.request.fixture_key = key("other");
    ctx.create(&mismatched.policy).await.expect("policy");
    ctx.propose(&mismatched.request).await.expect("propose");

    let refuse = async |plan: &Plan, expected: Denial| {
        let before = ctx.rows().await;
        match ctx.approve(&plan.approval).await {
            Err(ApproveError::Refused(denial)) => assert_eq!(denial, expected),
            other => panic!("expected {expected:?}, got {other:?}"),
        }
        assert_eq!(ctx.rows().await, before);
    };
    refuse(&revoked, Denial::Revoked).await;
    let denial = Denial::Domain(AuthorizationDenial::PolicyExpired);
    refuse(&expired, denial).await;
    let denial = AuthorizationDenial::Binding(ApprovalBindingError::FixtureKeyMismatch);
    refuse(&mismatched, Denial::Domain(denial)).await;

    let stale = ctx.proposed().await;
    ctx.configure_fixture(2).await;
    refuse(&stale, Denial::FixtureConfigSuperseded).await;
}

#[tokio::test]
async fn a_policy_can_be_approved_before_it_becomes_valid() {
    let ctx = Ctx::new().await;
    let mut plan = ctx.plan().await;
    plan.policy.valid_from = SystemTime::now() + HOUR / 2;
    ctx.create(&plan.policy).await.expect("future policy");
    ctx.propose(&plan.request).await.expect("propose");
    ctx.approve(&plan.approval).await.expect("approve");
    let err = ctx.start(&plan).await.unwrap_err();
    assert!(
        matches!(
            err,
            StartError::Refused(Denial::Domain(AuthorizationDenial::PolicyNotYetValid))
        ),
        "{err}"
    );
}

#[tokio::test]
async fn a_deactivated_operator_can_prepare_nothing() {
    let ctx = Ctx::new().await;
    let plan = ctx.proposed().await;
    sqlx::query("UPDATE neoraptor.operators SET active = false WHERE id = $1")
        .bind(ctx.operator_id)
        .execute(&ctx.env.migrator)
        .await
        .expect("deactivate");
    let before = ctx.rows().await;
    let next = ctx.plan_for(plan.policy.run_id);
    let err = ctx.create(&next.policy).await.unwrap_err();
    assert!(matches!(err, CreatePolicyError::OperatorNotActive), "{err}");
    let err = ctx.propose(&next.request).await.unwrap_err();
    assert!(matches!(err, ProposeError::OperatorNotActive), "{err}");
    let err = ctx.approve(&plan.approval).await.unwrap_err();
    assert!(matches!(err, ApproveError::OperatorNotActive), "{err}");
    assert_eq!(ctx.rows().await, before);
}

async fn hold_run_lock(ctx: &Ctx, class: i32, run_id: Uuid) -> sqlx::PgTransaction<'static> {
    let mut tx = ctx.env.control.begin().await.expect("begin");
    sqlx::query("SELECT pg_advisory_xact_lock($1, hashtext($2::text))")
        .bind(class)
        .bind(run_id)
        .execute(&mut *tx)
        .await
        .expect("hold the lock");
    tx
}

#[tokio::test]
async fn an_approval_sees_the_revocation_it_waited_for() {
    let ctx = Ctx::new().await;
    let plan = ctx.proposed().await;
    let mut revocation = hold_run_lock(&ctx, 3, plan.policy.run_id).await;
    let (pool, request) = (ctx.env.control.clone(), plan.approval);
    let approval =
        tokio::spawn(async move { approve_request(&pool, &request, SystemTime::now).await });
    until_waiting(&ctx.env, 1, || approval.is_finished()).await;
    assert!(!approval.is_finished(), "the approval must wait");
    sqlx::query(
        "INSERT INTO neoraptor.policy_revocations \
         (id, run_id, policy_revision_id, operator_id, reason_code, revoked_at) \
         VALUES ($1, $2, $3, $4, 'operator_requested', now())",
    )
    .bind(Uuid::now_v7())
    .bind(plan.policy.run_id)
    .bind(plan.policy.policy_revision_id)
    .bind(ctx.operator_id)
    .execute(&mut *revocation)
    .await
    .expect("revoke");
    revocation.commit().await.expect("commit the revocation");

    let err = approval.await.expect("task").unwrap_err();
    assert!(
        matches!(err, ApproveError::Refused(Denial::Revoked)),
        "{err}"
    );
}

#[tokio::test]
async fn concurrent_policy_revisions_leave_exactly_one_in_force() {
    let ctx = Ctx::new().await;
    let run_id = ctx.plan().await.policy.run_id;
    let create = |pool: PgPool, policy: CreatePolicy| {
        tokio::spawn(async move { create_policy(&pool, &policy).await })
    };
    let hold = hold_run_lock(&ctx, 3, run_id).await;
    let tasks =
        [(); 3].map(|()| create(ctx.env.control.clone(), ctx.plan_for(run_id).policy.clone()));
    until_waiting(&ctx.env, 3, || tasks.iter().any(|t| t.is_finished())).await;
    hold.commit().await.expect("release");
    for task in tasks {
        task.await.expect("task").expect("create");
    }
    let policies = ctx.policies(run_id).await;
    let revisions: Vec<_> = policies.iter().map(|p| p.1).collect();
    let in_force: Vec<_> = policies.iter().filter(|p| p.2.is_none()).collect();
    assert_eq!(revisions, [1, 2, 3]);
    assert_eq!(in_force.len(), 1);
    assert_eq!(in_force[0].1, 3);
}

#[tokio::test]
async fn a_lost_commit_is_indeterminate_and_a_retry_is_safe() {
    let ctx = Ctx::new().await;
    let plan = ctx.plan().await;
    let lossy =
        async || commit_acknowledgement_losing_control_pool(&ctx.env, Phases::start()).await;

    let err = create_policy(&lossy().await, &plan.policy)
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            CreatePolicyError::Storage(StorageError::Indeterminate(_))
        ),
        "{err}"
    );
    ctx.create(&plan.policy).await.expect("policy retry");

    let err = propose_request(&lossy().await, &plan.request)
        .await
        .unwrap_err();
    assert!(
        matches!(err, ProposeError::Storage(StorageError::Indeterminate(_))),
        "{err}"
    );
    ctx.propose(&plan.request).await.expect("request retry");

    let err = approve_request(&lossy().await, &plan.approval, SystemTime::now)
        .await
        .unwrap_err();
    assert!(
        matches!(err, ApproveError::Storage(StorageError::Indeterminate(_))),
        "{err}"
    );
    ctx.approve(&plan.approval).await.expect("approval retry");

    assert_eq!(ctx.policies(plan.policy.run_id).await.len(), 1);
    assert_eq!(
        ctx.kinds(plan.policy.run_id).await,
        ["run_created", "request_proposed", "approval_recorded"]
    );
}
