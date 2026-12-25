//! Gate A: the operator commands that end work
//! (docs/m1-protocol.md#stopping-work).

mod common;

use common::{
    ApprovedRequest, Phases, TestEnv, commit_acknowledgement_losing_control_pool,
    seed_approved_request, seed_attempt_chain, seed_deployment_identity, seed_operator, seed_run,
    start_env, until_waiting,
};
use neoraptor::domain::{AdmissionRejection, RunLifecycle};
use neoraptor_db::admission::{StartError, StartRequest, StartResult, start_run};
use neoraptor_db::replay::{LoadRun, LoadRunError, load_run};
use neoraptor_db::stop::{
    AbortError, AbortRun, RevocationReason, RevokeError, RevokePolicy, Stopped, abort_run,
    revoke_policy,
};
use sqlx::PgPool;
use std::time::SystemTime;
use uuid::Uuid;

struct Ctx {
    env: TestEnv,
    operator_id: Uuid,
    tenant: (Uuid, Uuid),
}

/// A run with an approved request, ready to start.
#[derive(Clone, Copy)]
struct Approved {
    run_id: Uuid,
    request_id: Uuid,
    approval_id: Uuid,
    policy_id: Uuid,
}

type Event = (String, Option<Uuid>, Option<Uuid>, Option<Uuid>, String);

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

    async fn run(&self) -> Uuid {
        seed_run(&self.env, self.operator_id, self.tenant.0, self.tenant.1).await
    }

    async fn approved(&self) -> Approved {
        let run_id = self.run().await;
        let ApprovedRequest {
            request_id,
            approval_id,
        } = seed_approved_request(&self.env, run_id, self.operator_id).await;
        self.with_policy(run_id, request_id, approval_id).await
    }

    async fn with_policy(&self, run_id: Uuid, request_id: Uuid, approval_id: Uuid) -> Approved {
        let policy_id =
            sqlx::query_scalar("SELECT policy_revision_id FROM neoraptor.approvals WHERE id = $1")
                .bind(approval_id)
                .fetch_one(&self.env.control)
                .await
                .expect("approved policy");
        Approved {
            run_id,
            request_id,
            approval_id,
            policy_id,
        }
    }

    /// A run whose attempt was prepared without occupying the slot.
    async fn prepared(&self) -> (Approved, Uuid) {
        let run_id = self.run().await;
        let chain = seed_attempt_chain(&self.env, run_id, self.operator_id).await;
        self.event(run_id, "attempt_prepared", chain.attempt_id, "{}")
            .await;
        let a = self
            .with_policy(run_id, chain.request_id, chain.approval_id)
            .await;
        (a, chain.attempt_id)
    }

    async fn start(&self, a: Approved) -> Result<StartResult, StartError> {
        let key = Uuid::now_v7().to_string();
        start(&self.env.control, self.operator_id, a, &key).await
    }

    async fn started(&self) -> (Approved, Uuid) {
        let a = self.approved().await;
        match self.start(a).await {
            Ok(StartResult::Accepted { attempt_id }) => (a, attempt_id),
            other => panic!("start: {other:?}"),
        }
    }

    /// Records the next event as the actor that owns `kind`.
    async fn event(&self, run_id: Uuid, kind: &str, attempt_id: Uuid, payload: &str) {
        let (pool, actor) = match kind {
            "attempt_prepared" => (&self.env.control, "control_service"),
            _ => (&self.env.broker, "broker"),
        };
        next_event(pool, run_id, kind, actor, attempt_id, payload).await;
    }

    async fn free_slot(&self) {
        sqlx::query("UPDATE neoraptor.deployment_execution_slot SET active_attempt_id = NULL")
            .execute(&self.env.control)
            .await
            .expect("free the slot");
    }

    fn revocation(&self, a: Approved) -> RevokePolicy {
        RevokePolicy {
            run_id: a.run_id,
            policy_revision_id: a.policy_id,
            operator_id: self.operator_id,
            reason: RevocationReason::OperatorRequested,
        }
    }

    async fn revoke(&self, a: Approved) -> Result<Stopped, RevokeError> {
        revoke_policy(&self.env.control, &self.revocation(a)).await
    }

    fn abort_request(&self, run_id: Uuid) -> AbortRun {
        AbortRun {
            run_id,
            operator_id: self.operator_id,
        }
    }

    async fn abort(&self, run_id: Uuid) -> Result<Stopped, AbortError> {
        abort_run(&self.env.control, &self.abort_request(run_id)).await
    }

    async fn lifecycle(&self, run_id: Uuid) -> RunLifecycle {
        let request = LoadRun {
            run_id,
            tenant_id: self.tenant.0,
            engagement_id: self.tenant.1,
        };
        load_run(&self.env.control, &request)
            .await
            .expect("load")
            .run
            .lifecycle()
    }

    /// The run's events of `kind`: actor, operator, policy, attempt, payload.
    async fn events(&self, run_id: Uuid, kind: &str) -> Vec<Event> {
        sqlx::query_as(
            "SELECT actor::text, actor_operator_id, policy_revision_id, attempt_id, payload::text \
             FROM neoraptor.run_events \
             WHERE run_id = $1 AND kind = $2::neoraptor.event_kind ORDER BY event_sequence",
        )
        .bind(run_id)
        .bind(kind)
        .fetch_all(&self.env.control)
        .await
        .expect("read events")
    }

    async fn revocations(&self, run_id: Uuid) -> Vec<(Uuid, Uuid, String)> {
        sqlx::query_as(
            "SELECT policy_revision_id, operator_id, reason_code::text \
             FROM neoraptor.policy_revocations WHERE run_id = $1",
        )
        .bind(run_id)
        .fetch_all(&self.env.control)
        .await
        .expect("read revocations")
    }
}

async fn start(
    pool: &PgPool,
    operator_id: Uuid,
    a: Approved,
    key: &str,
) -> Result<StartResult, StartError> {
    let request = StartRequest {
        operator_id,
        run_id: a.run_id,
        request_id: a.request_id,
        approval_id: a.approval_id,
        idempotency_key: key,
    };
    start_run(pool, &request, SystemTime::now).await
}

async fn next_event<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    run_id: Uuid,
    kind: &str,
    actor: &str,
    attempt_id: Uuid,
    payload: &str,
) {
    sqlx::query(
        "INSERT INTO neoraptor.run_events \
         (id, run_id, event_sequence, schema_version, kind, actor, actor_reference, \
          attempt_id, payload, recorded_at) \
         SELECT $1, $2, max(event_sequence) + 1, 1, $3::neoraptor.event_kind, \
                $4::neoraptor.actor_kind, 'test', $5, $6::jsonb, now() \
         FROM neoraptor.run_events WHERE run_id = $2",
    )
    .bind(Uuid::now_v7())
    .bind(run_id)
    .bind(kind)
    .bind(actor)
    .bind(attempt_id)
    .bind(payload)
    .execute(executor)
    .await
    .unwrap_or_else(|e| panic!("record {kind}: {e}"));
}

async fn hold_run_lock(conn: &mut sqlx::PgConnection, class: i32, run_id: Uuid) {
    sqlx::query("SELECT pg_advisory_xact_lock($1, hashtext($2::text))")
        .bind(class)
        .bind(run_id)
        .execute(conn)
        .await
        .expect("hold the lock");
}

const NOT_STARTED: &str = r#"{"outcome":"not_started","reason":"cancelled"}"#;

#[tokio::test]
async fn a_revocation_is_recorded_and_prevents_a_start() {
    let ctx = Ctx::new().await;
    for (reason, code) in [
        (RevocationReason::OperatorRequested, "operator_requested"),
        (RevocationReason::SecurityConcern, "security_concern"),
    ] {
        let a = ctx.approved().await;
        let request = RevokePolicy {
            reason,
            ..ctx.revocation(a)
        };
        let result = revoke_policy(&ctx.env.control, &request).await;
        assert_eq!(result.expect("revoke"), Stopped::Now);

        assert_eq!(
            ctx.revocations(a.run_id).await,
            [(a.policy_id, ctx.operator_id, code.to_string())]
        );
        assert_eq!(
            ctx.events(a.run_id, "policy_revoked").await,
            [(
                "operator".to_string(),
                Some(ctx.operator_id),
                Some(a.policy_id),
                None,
                format!(r#"{{"reason": "{code}"}}"#),
            )]
        );
        let err = ctx.start(a).await.unwrap_err();
        assert!(matches!(err, StartError::Revoked), "{err}");
    }
}

#[tokio::test]
async fn a_repeated_revocation_names_the_first_operator_and_changes_nothing() {
    let ctx = Ctx::new().await;
    let a = ctx.approved().await;
    ctx.revoke(a).await.expect("revoke");
    let before = ctx.revocations(a.run_id).await;

    let second = RevokePolicy {
        operator_id: seed_operator(&ctx.env).await,
        reason: RevocationReason::SecurityConcern,
        ..ctx.revocation(a)
    };
    for request in [ctx.revocation(a), second] {
        let result = revoke_policy(&ctx.env.control, &request).await;
        assert_eq!(
            result.expect("repeat"),
            Stopped::Already {
                by: ctx.operator_id
            }
        );
    }
    assert_eq!(ctx.revocations(a.run_id).await, before);
    assert_eq!(ctx.events(a.run_id, "policy_revoked").await.len(), 1);
}

#[tokio::test]
async fn a_policy_that_is_not_the_runs_is_not_found() {
    let ctx = Ctx::new().await;
    let (a, other) = (ctx.approved().await, ctx.approved().await);
    for (run_id, policy_id) in [
        (a.run_id, other.policy_id),
        (a.run_id, Uuid::now_v7()),
        (Uuid::now_v7(), a.policy_id),
    ] {
        let mixed = Approved {
            run_id,
            policy_id,
            ..a
        };
        let err = ctx.revoke(mixed).await.unwrap_err();
        assert!(matches!(err, RevokeError::NotFound), "{err}");
    }
    assert_eq!(ctx.revocations(other.run_id).await, []);
}

#[tokio::test]
async fn a_deactivated_operator_can_stop_nothing() {
    let ctx = Ctx::new().await;
    let a = ctx.approved().await;
    sqlx::query("UPDATE neoraptor.operators SET active = false WHERE id = $1")
        .bind(ctx.operator_id)
        .execute(&ctx.env.migrator)
        .await
        .expect("deactivate");

    let err = ctx.revoke(a).await.unwrap_err();
    assert!(matches!(err, RevokeError::OperatorNotActive), "{err}");
    let err = ctx.abort(a.run_id).await.unwrap_err();
    assert!(matches!(err, AbortError::OperatorNotActive), "{err}");
    assert_eq!(ctx.revocations(a.run_id).await, []);
    assert_eq!(ctx.events(a.run_id, "run_aborted").await, []);
}

/// Only work the broker was allowed to launch, and has not confirmed stopped,
/// needs cancelling.
#[tokio::test]
async fn a_revocation_cancels_only_work_that_may_be_running() {
    let ctx = Ctx::new().await;
    for (broker_events, cancelled) in [
        (&[][..], false),
        (&["launch_authorized"][..], true),
        (&["launch_authorized", "worker_stopped"][..], false),
    ] {
        let (a, attempt_id) = ctx.prepared().await;
        for kind in broker_events {
            ctx.event(a.run_id, kind, attempt_id, "{}").await;
        }
        ctx.revoke(a).await.expect("revoke");
        ctx.revoke(a).await.expect("repeat");

        let expected = cancelled.then(|| {
            (
                "operator".to_string(),
                Some(ctx.operator_id),
                Some(a.policy_id),
                Some(attempt_id),
                "{}".to_string(),
            )
        });
        assert_eq!(
            ctx.events(a.run_id, "cancellation_requested").await,
            Vec::from_iter(expected),
            "{broker_events:?}"
        );
    }
}

#[tokio::test]
async fn revoking_a_policy_the_attempt_does_not_use_cancels_nothing() {
    let ctx = Ctx::new().await;
    let (a, attempt_id) = ctx.prepared().await;
    ctx.event(a.run_id, "launch_authorized", attempt_id, "{}")
        .await;
    let next = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO neoraptor.scope_policies \
         (id, run_id, revision, fixture_config_revision_id, execution_config_revision_id, \
          resource_limits_id, valid_from, valid_until, created_by, created_at) \
         SELECT $1, run_id, revision + 1, fixture_config_revision_id, \
                execution_config_revision_id, resource_limits_id, valid_from, valid_until, \
                created_by, now() \
         FROM neoraptor.scope_policies WHERE id = $2",
    )
    .bind(next)
    .bind(a.policy_id)
    .execute(&ctx.env.control)
    .await
    .expect("next policy revision");

    let unused = Approved {
        policy_id: next,
        ..a
    };
    assert_eq!(ctx.revoke(unused).await.expect("revoke"), Stopped::Now);
    assert_eq!(ctx.events(a.run_id, "cancellation_requested").await, []);
}

/// The broker authorizes a launch under the run authorization lock, so a
/// revocation that waited for it must see the launch and cancel it.
#[tokio::test]
async fn a_revocation_cancels_a_launch_it_waited_for() {
    let ctx = Ctx::new().await;
    let (a, attempt_id) = ctx.prepared().await;
    let mut launch = ctx.env.broker.begin().await.expect("begin");
    hold_run_lock(&mut launch, 3, a.run_id).await;

    let (pool, request) = (ctx.env.control.clone(), ctx.revocation(a));
    let revocation = tokio::spawn(async move { revoke_policy(&pool, &request).await });
    until_waiting(&ctx.env, 1, || revocation.is_finished()).await;
    assert!(!revocation.is_finished(), "the revocation must wait");
    next_event(
        &mut *launch,
        a.run_id,
        "launch_authorized",
        "broker",
        attempt_id,
        "{}",
    )
    .await;
    launch.commit().await.expect("authorize the launch");

    revocation.await.expect("task").expect("revoke");
    let cancellations = ctx.events(a.run_id, "cancellation_requested").await;
    assert_eq!(cancellations.len(), 1);
}

#[tokio::test]
async fn an_aborted_run_cannot_start_and_its_policy_can_still_be_revoked() {
    let ctx = Ctx::new().await;
    let a = ctx.approved().await;
    assert_eq!(ctx.abort(a.run_id).await.expect("abort"), Stopped::Now);
    assert_eq!(ctx.lifecycle(a.run_id).await, RunLifecycle::Aborted);
    assert_eq!(
        ctx.start(a).await.expect("start"),
        StartResult::Rejected(AdmissionRejection::RunNotEligible)
    );
    assert_eq!(ctx.revoke(a).await.expect("revoke"), Stopped::Now);
    assert_eq!(ctx.lifecycle(a.run_id).await, RunLifecycle::Aborted);
}

#[tokio::test]
async fn a_repeated_abort_names_the_first_operator_and_changes_nothing() {
    let ctx = Ctx::new().await;
    let run_id = ctx.run().await;
    ctx.abort(run_id).await.expect("abort");
    let second = AbortRun {
        run_id,
        operator_id: seed_operator(&ctx.env).await,
    };
    for request in [ctx.abort_request(run_id), second] {
        let result = abort_run(&ctx.env.control, &request).await;
        assert_eq!(
            result.expect("repeat"),
            Stopped::Already {
                by: ctx.operator_id
            }
        );
    }
    assert_eq!(ctx.events(run_id, "run_aborted").await.len(), 1);
}

#[tokio::test]
async fn an_unknown_run_cannot_be_aborted() {
    let ctx = Ctx::new().await;
    let err = ctx.abort(Uuid::now_v7()).await.unwrap_err();
    assert!(matches!(err, AbortError::NotFound), "{err}");
}

#[tokio::test]
async fn a_started_run_can_be_aborted_only_after_its_outcome_and_slot_release() {
    let ctx = Ctx::new().await;
    let (a, attempt_id) = ctx.started().await;
    let err = ctx.abort(a.run_id).await.unwrap_err();
    assert!(matches!(err, AbortError::OutcomeMissing), "{err}");

    ctx.event(
        a.run_id,
        "attempt_outcome_recorded",
        attempt_id,
        NOT_STARTED,
    )
    .await;
    let err = ctx.abort(a.run_id).await.unwrap_err();
    assert!(matches!(err, AbortError::SlotHeld), "{err}");

    ctx.free_slot().await;
    assert_eq!(ctx.abort(a.run_id).await.expect("abort"), Stopped::Now);
    assert_eq!(ctx.lifecycle(a.run_id).await, RunLifecycle::Aborted);
}

#[tokio::test]
async fn another_runs_slot_does_not_prevent_an_abort() {
    let ctx = Ctx::new().await;
    ctx.started().await;
    let run_id = ctx.run().await;
    assert_eq!(ctx.abort(run_id).await.expect("abort"), Stopped::Now);
}

#[tokio::test]
async fn a_run_that_already_ended_cannot_be_aborted() {
    let ctx = Ctx::new().await;
    for (outcome, lifecycle) in [
        ("completed", RunLifecycle::Completed),
        ("interrupted", RunLifecycle::NeedsReconciliation),
        ("unknown", RunLifecycle::NeedsReconciliation),
    ] {
        let (a, attempt_id) = ctx.prepared().await;
        let payload = format!(r#"{{"outcome":"{outcome}"}}"#);
        ctx.event(a.run_id, "attempt_outcome_recorded", attempt_id, &payload)
            .await;
        let err = ctx.abort(a.run_id).await.unwrap_err();
        assert!(matches!(err, AbortError::AlreadyEnded), "{outcome}: {err}");
        assert_eq!(ctx.lifecycle(a.run_id).await, lifecycle);
    }
}

#[tokio::test]
async fn a_run_whose_history_cannot_be_trusted_is_not_aborted() {
    let ctx = Ctx::new().await;
    let run_id = ctx.run().await;
    // An attempt that the history does not mention.
    seed_attempt_chain(&ctx.env, run_id, ctx.operator_id).await;
    let err = ctx.abort(run_id).await.unwrap_err();
    assert!(
        matches!(err, AbortError::Unreadable(LoadRunError::Inconsistent)),
        "{err}"
    );
    assert_eq!(ctx.events(run_id, "run_aborted").await, []);
}

#[tokio::test]
async fn an_abort_sees_the_admission_it_waited_for() {
    let ctx = Ctx::new().await;
    let a = ctx.approved().await;
    // Pauses both commands at the append lock, the admission first.
    let mut pause = ctx.env.migrator.begin().await.expect("begin");
    hold_run_lock(&mut pause, 7, a.run_id).await;
    let (pool, operator_id) = (ctx.env.control.clone(), ctx.operator_id);
    let admission = tokio::spawn(async move { start(&pool, operator_id, a, "key").await });
    until_waiting(&ctx.env, 1, || admission.is_finished()).await;
    let (pool, request) = (ctx.env.control.clone(), ctx.abort_request(a.run_id));
    let abort = tokio::spawn(async move { abort_run(&pool, &request).await });
    until_waiting(&ctx.env, 2, || abort.is_finished()).await;
    assert!(!abort.is_finished(), "the abort must wait");
    pause.commit().await.expect("release");

    let started = admission.await.expect("task").expect("start");
    assert!(matches!(started, StartResult::Accepted { .. }));
    let err = abort.await.expect("task").unwrap_err();
    assert!(matches!(err, AbortError::OutcomeMissing), "{err}");
}

#[tokio::test]
async fn an_abort_sees_the_outcome_it_waited_for() {
    let ctx = Ctx::new().await;
    let (a, attempt_id) = ctx.prepared().await;
    let mut outcome = ctx.env.broker.begin().await.expect("begin");
    hold_run_lock(&mut outcome, 7, a.run_id).await;
    let (pool, request) = (ctx.env.control.clone(), ctx.abort_request(a.run_id));
    let abort = tokio::spawn(async move { abort_run(&pool, &request).await });
    until_waiting(&ctx.env, 1, || abort.is_finished()).await;
    assert!(!abort.is_finished(), "the abort must wait");
    next_event(
        &mut *outcome,
        a.run_id,
        "attempt_outcome_recorded",
        "broker",
        attempt_id,
        NOT_STARTED,
    )
    .await;
    outcome.commit().await.expect("record the outcome");
    assert_eq!(abort.await.expect("task").expect("abort"), Stopped::Now);
}

#[tokio::test]
async fn a_lost_stop_commit_is_indeterminate_and_a_retry_is_safe() {
    let ctx = Ctx::new().await;
    let a = ctx.approved().await;
    let already = Stopped::Already {
        by: ctx.operator_id,
    };

    let lossy = commit_acknowledgement_losing_control_pool(&ctx.env, Phases::start()).await;
    let err = revoke_policy(&lossy, &ctx.revocation(a)).await.unwrap_err();
    assert!(matches!(err, RevokeError::Indeterminate(_)), "{err}");
    assert_eq!(ctx.revoke(a).await.expect("retry"), already);
    assert_eq!(ctx.events(a.run_id, "policy_revoked").await.len(), 1);

    let lossy = commit_acknowledgement_losing_control_pool(&ctx.env, Phases::start()).await;
    let err = abort_run(&lossy, &ctx.abort_request(a.run_id))
        .await
        .unwrap_err();
    assert!(matches!(err, AbortError::Indeterminate(_)), "{err}");
    assert_eq!(ctx.abort(a.run_id).await.expect("retry"), already);
}
