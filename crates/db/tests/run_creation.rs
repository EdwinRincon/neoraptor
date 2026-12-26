//! Gate A: a run, its capture accounting, and its first event are created
//! together, for the deployment's own tenant and engagement only.

mod common;

use common::{
    Phases, TestEnv, commit_acknowledgement_losing_control_pool, insert_accounting_row,
    insert_first_event, insert_limits, insert_run_row, seed_approved_request,
    seed_deployment_identity, seed_operator, sqlstate, start_env, until_waiting,
};
use neoraptor_db::admission::{StartRequest, StartResult, start_run};
use neoraptor_db::events::{ActorKind, AppendError, EventKind, NewEvent, append_events};
use neoraptor_db::runs::{CreateRun, CreateRunError, create_run};
use neoraptor_db::{Payload, StorageError};
use std::time::SystemTime;
use uuid::Uuid;

const CAPTURE_LIMIT: i64 = 2_097_152;

struct Ctx {
    env: TestEnv,
    /// A request that is valid as it stands.
    request: CreateRun,
    /// The deployment's only execution configuration, at revision 1.
    config_id: Uuid,
}

impl Ctx {
    async fn new() -> Self {
        let env = start_env().await;
        let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
        Self::with_identity(env, tenant_id, engagement_id).await
    }

    async fn with_identity(env: TestEnv, tenant_id: Uuid, engagement_id: Uuid) -> Self {
        let operator_id = seed_operator(&env).await;
        let config_id = seed_config(&env, operator_id, 1, CAPTURE_LIMIT).await;
        let request = CreateRun {
            run_id: Uuid::now_v7(),
            operator_id,
            tenant_id,
            engagement_id,
        };
        Self {
            env,
            request,
            config_id,
        }
    }

    async fn create(&self, request: &CreateRun) -> Result<(), CreateRunError> {
        create_run(&self.env.control, request).await
    }

    /// Rows in `runs`, `run_capture_accounting`, and `run_events`.
    async fn footprint(&self) -> (i64, i64, i64) {
        sqlx::query_as(
            "SELECT (SELECT count(*) FROM neoraptor.runs), \
                    (SELECT count(*) FROM neoraptor.run_capture_accounting), \
                    (SELECT count(*) FROM neoraptor.run_events)",
        )
        .fetch_one(&self.env.control)
        .await
        .expect("count rows")
    }

    async fn deactivate_operators(&self) {
        sqlx::query("UPDATE neoraptor.operators SET active = false")
            .execute(&self.env.migrator)
            .await
            .expect("deactivate operators");
    }

    /// An operator event that may follow `run_created`.
    fn event(&self, kind: EventKind) -> NewEvent {
        NewEvent {
            id: Uuid::now_v7(),
            kind,
            schema_version: 1,
            actor: ActorKind::Operator,
            actor_operator_id: Some(self.request.operator_id),
            actor_reference: "test".into(),
            request_id: None,
            policy_revision_id: None,
            attempt_id: None,
            payload: Payload::new(),
        }
    }

    /// A transaction holding only the request's `runs` row.
    async fn begin_with_run_row(&self) -> sqlx::Transaction<'static, sqlx::Postgres> {
        let r = self.request;
        let mut tx = self.env.control.begin().await.expect("begin");
        insert_run_row(
            &mut tx,
            r.run_id,
            r.operator_id,
            r.tenant_id,
            r.engagement_id,
        )
        .await;
        tx
    }
}

async fn seed_config(env: &TestEnv, operator_id: Uuid, revision: i32, capture_limit: i64) -> Uuid {
    let limits = [("run_capture_bytes", Some(capture_limit))];
    let limits_id = insert_limits(&env.control, &limits)
        .await
        .expect("seed limits");
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO neoraptor.execution_config_revisions \
         (id, revision, worker_image_digest, fixture_image_digest, firewall_profile, \
          resource_limits_id, created_by, created_at) \
         VALUES ($1, $2, 'sha256:' || repeat('0', 64), 'sha256:' || repeat('0', 64), \
                 'default', $3, $4, now())",
    )
    .bind(id)
    .bind(revision)
    .bind(limits_id)
    .bind(operator_id)
    .execute(&env.control)
    .await
    .expect("seed execution configuration");
    id
}

fn constraint(err: &sqlx::Error) -> Option<&str> {
    err.as_database_error().and_then(|e| e.constraint())
}

#[tokio::test]
async fn creating_a_run_stores_its_accounting_and_first_event() {
    let ctx = Ctx::new().await;
    let request = ctx.request;
    ctx.create(&request).await.expect("create");
    assert_eq!(ctx.footprint().await, (1, 1, 1));

    let run: (Uuid, Uuid, Uuid) = sqlx::query_as(
        "SELECT tenant_id, engagement_id, created_by FROM neoraptor.runs WHERE id = $1",
    )
    .bind(request.run_id)
    .fetch_one(&ctx.env.control)
    .await
    .expect("read run");
    assert_eq!(
        run,
        (
            request.tenant_id,
            request.engagement_id,
            request.operator_id
        )
    );

    let accounting: (i64, i64, i64) = sqlx::query_as(
        "SELECT capture_limit, reserved_bytes, retained_bytes \
         FROM neoraptor.run_capture_accounting WHERE run_id = $1",
    )
    .bind(request.run_id)
    .fetch_one(&ctx.env.control)
    .await
    .expect("read accounting");
    assert_eq!(accounting, (CAPTURE_LIMIT, 0, 0));

    let event: (i64, i32, String, String, Option<Uuid>, String) = sqlx::query_as(
        "SELECT event_sequence, schema_version, kind::text, actor::text, \
                actor_operator_id, actor_reference \
         FROM neoraptor.run_events WHERE run_id = $1",
    )
    .bind(request.run_id)
    .fetch_one(&ctx.env.control)
    .await
    .expect("read event");
    assert_eq!(
        event,
        (
            1,
            1,
            "run_created".into(),
            "operator".into(),
            Some(request.operator_id),
            "control_service".into()
        )
    );

    let payload_matches: bool = sqlx::query_scalar(
        "SELECT payload = jsonb_build_object( \
                    'execution_config_revision_id', $2::text, 'capture_limit', $3::bigint) \
         FROM neoraptor.run_events WHERE run_id = $1",
    )
    .bind(request.run_id)
    .bind(ctx.config_id.to_string())
    .bind(CAPTURE_LIMIT)
    .fetch_one(&ctx.env.control)
    .await
    .expect("read payload");
    assert!(payload_matches);
}

#[tokio::test]
async fn a_different_tenant_is_refused() {
    let ctx = Ctx::new().await;
    let request = CreateRun {
        tenant_id: Uuid::now_v7(),
        ..ctx.request
    };
    let err = ctx.create(&request).await.unwrap_err();
    assert!(matches!(err, CreateRunError::IdentityMismatch), "{err}");
    assert_eq!(ctx.footprint().await, (0, 0, 0));
}

#[tokio::test]
async fn a_different_engagement_is_refused() {
    let ctx = Ctx::new().await;
    let request = CreateRun {
        engagement_id: Uuid::now_v7(),
        ..ctx.request
    };
    let err = ctx.create(&request).await.unwrap_err();
    assert!(matches!(err, CreateRunError::IdentityMismatch), "{err}");
    assert_eq!(ctx.footprint().await, (0, 0, 0));
}

#[tokio::test]
async fn a_missing_deployment_identity_is_refused() {
    let env = start_env().await;
    let ctx = Ctx::with_identity(env, Uuid::now_v7(), Uuid::now_v7()).await;
    let err = ctx.create(&ctx.request).await.unwrap_err();
    assert!(
        matches!(err, CreateRunError::DeploymentIdentityMissing),
        "{err}"
    );
}

#[tokio::test]
async fn an_unknown_operator_is_refused() {
    let ctx = Ctx::new().await;
    let request = CreateRun {
        operator_id: Uuid::now_v7(),
        ..ctx.request
    };
    let err = ctx.create(&request).await.unwrap_err();
    assert!(matches!(err, CreateRunError::OperatorNotActive), "{err}");
}

#[tokio::test]
async fn an_inactive_operator_is_refused() {
    let ctx = Ctx::new().await;
    ctx.deactivate_operators().await;
    let err = ctx.create(&ctx.request).await.unwrap_err();
    assert!(matches!(err, CreateRunError::OperatorNotActive), "{err}");
    assert_eq!(ctx.footprint().await, (0, 0, 0));
}

#[tokio::test]
async fn creation_waits_for_an_in_flight_deactivation() {
    let ctx = Ctx::new().await;
    let mut deactivation = ctx.env.migrator.begin().await.expect("begin");
    sqlx::query("UPDATE neoraptor.operators SET active = false")
        .execute(&mut *deactivation)
        .await
        .expect("deactivate without committing");

    let (pool, request) = (ctx.env.control.clone(), ctx.request);
    let creation = tokio::spawn(async move { create_run(&pool, &request).await });
    until_waiting(&ctx.env, 1, || creation.is_finished()).await;
    assert!(
        !creation.is_finished(),
        "creation must wait for the deactivation"
    );
    deactivation.commit().await.expect("commit");

    let err = creation.await.expect("task").expect_err("must be refused");
    assert!(matches!(err, CreateRunError::OperatorNotActive), "{err}");
    assert_eq!(ctx.footprint().await, (0, 0, 0));
}

#[tokio::test]
async fn a_deployment_without_an_execution_config_is_refused() {
    let ctx = Ctx::new().await;
    sqlx::query("DELETE FROM neoraptor.execution_config_revisions")
        .execute(&ctx.env.migrator)
        .await
        .expect("remove the configuration");
    let err = ctx.create(&ctx.request).await.unwrap_err();
    assert!(
        matches!(err, CreateRunError::ExecutionConfigMissing),
        "{err}"
    );
    assert_eq!(ctx.footprint().await, (0, 0, 0));
}

/// An older configuration with a larger limit must not be usable.
#[tokio::test]
async fn the_newest_execution_config_sets_the_capture_limit() {
    let ctx = Ctx::new().await;
    // Stored out of order: the revision decides, not the insertion time.
    let operator_id = ctx.request.operator_id;
    seed_config(&ctx.env, operator_id, 3, CAPTURE_LIMIT / 2).await;
    seed_config(&ctx.env, operator_id, 2, CAPTURE_LIMIT * 2).await;
    ctx.create(&ctx.request).await.expect("create");
    let limit: i64 =
        sqlx::query_scalar("SELECT capture_limit FROM neoraptor.run_capture_accounting")
            .fetch_one(&ctx.env.control)
            .await
            .expect("read limit");
    assert_eq!(limit, CAPTURE_LIMIT / 2);
}

#[tokio::test]
async fn an_identical_retry_writes_nothing() {
    let ctx = Ctx::new().await;
    ctx.create(&ctx.request).await.expect("create");
    ctx.create(&ctx.request).await.expect("retry");
    assert_eq!(ctx.footprint().await, (1, 1, 1));
}

#[tokio::test]
async fn a_retry_succeeds_after_later_events_and_configuration() {
    let ctx = Ctx::new().await;
    ctx.create(&ctx.request).await.expect("create");
    let later = ctx.event(EventKind::RunAborted);
    append_events(&ctx.env.control, ctx.request.run_id, 1, &[later])
        .await
        .expect("append after run_created");
    seed_config(&ctx.env, ctx.request.operator_id, 2, 1).await;

    ctx.create(&ctx.request).await.expect("retry");
    assert_eq!(ctx.footprint().await, (1, 1, 2));
}

#[tokio::test]
async fn a_run_id_used_by_another_operator_conflicts() {
    let ctx = Ctx::new().await;
    ctx.create(&ctx.request).await.expect("create");
    let request = CreateRun {
        operator_id: seed_operator(&ctx.env).await,
        ..ctx.request
    };
    let err = ctx.create(&request).await.unwrap_err();
    assert!(matches!(err, CreateRunError::Conflict), "{err}");
    assert_eq!(ctx.footprint().await, (1, 1, 1));
}

/// The database refuses an incomplete run whatever code writes it.
#[tokio::test]
async fn a_run_without_accounting_cannot_be_committed() {
    let ctx = Ctx::new().await;
    let mut tx = ctx.begin_with_run_row().await;
    insert_first_event(
        &mut tx,
        ctx.request.run_id,
        ctx.request.operator_id,
        "run_created",
    )
    .await
    .expect("first event");
    let err = tx.commit().await.expect_err("accounting is missing");
    assert_eq!(sqlstate(&err), "23503", "{err}");
    assert_eq!(constraint(&err), Some("fk_run_capture_accounting"));
}

#[tokio::test]
async fn a_run_without_a_first_event_cannot_be_committed() {
    let ctx = Ctx::new().await;
    let mut tx = ctx.begin_with_run_row().await;
    insert_accounting_row(&mut tx, ctx.request.run_id).await;
    let err = tx.commit().await.expect_err("run_created is missing");
    assert_eq!(sqlstate(&err), "23503", "{err}");
    assert_eq!(constraint(&err), Some("fk_run_first_event"));
}

#[tokio::test]
async fn a_history_must_start_with_run_created() {
    let ctx = Ctx::new().await;
    let mut tx = ctx.begin_with_run_row().await;
    let err = insert_first_event(
        &mut tx,
        ctx.request.run_id,
        ctx.request.operator_id,
        "run_aborted",
    )
    .await
    .expect_err("another kind must not come first");
    assert_eq!(constraint(&err), Some("run_events_first_event"), "{err}");
}

#[tokio::test]
async fn run_created_cannot_be_recorded_twice() {
    let ctx = Ctx::new().await;
    ctx.create(&ctx.request).await.expect("create");
    let again = ctx.event(EventKind::RunCreated);
    let err = append_events(&ctx.env.control, ctx.request.run_id, 1, &[again])
        .await
        .unwrap_err();
    let AppendError::Storage(StorageError::Database(err)) = err else {
        panic!("expected a database refusal, got {err}");
    };
    assert_eq!(constraint(&err), Some("run_events_first_event"), "{err}");
}

#[tokio::test]
async fn concurrent_identical_requests_create_one_run() {
    let ctx = Ctx::new().await;
    // Holding the run's append lock makes both requests overlap.
    let mut hold = ctx.env.migrator.begin().await.expect("begin");
    sqlx::query("SELECT pg_advisory_xact_lock(7, hashtext($1::text))")
        .bind(ctx.request.run_id)
        .execute(&mut *hold)
        .await
        .expect("hold run append lock");
    let spawn = || {
        let (pool, request) = (ctx.env.control.clone(), ctx.request);
        tokio::spawn(async move { create_run(&pool, &request).await })
    };
    let (first, second) = (spawn(), spawn());
    until_waiting(&ctx.env, 2, || first.is_finished() || second.is_finished()).await;
    hold.commit().await.expect("release");

    first.await.expect("task").expect("first");
    second.await.expect("task").expect("second");
    assert_eq!(ctx.footprint().await, (1, 1, 1));
}

#[tokio::test]
async fn a_lost_commit_is_indeterminate_and_a_retry_succeeds() {
    let ctx = Ctx::new().await;
    let lossy = commit_acknowledgement_losing_control_pool(&ctx.env, Phases::start()).await;
    let err = create_run(&lossy, &ctx.request).await.unwrap_err();
    assert!(
        matches!(err, CreateRunError::Storage(StorageError::Indeterminate(_))),
        "{err:?}"
    );
    ctx.create(&ctx.request).await.expect("retry");
    assert_eq!(ctx.footprint().await, (1, 1, 1));
}

#[tokio::test]
async fn a_created_run_can_be_started() {
    let ctx = Ctx::new().await;
    let CreateRun {
        run_id,
        operator_id,
        ..
    } = ctx.request;
    ctx.create(&ctx.request).await.expect("create");
    let approved = seed_approved_request(&ctx.env, run_id, operator_id).await;
    let start = StartRequest {
        operator_id,
        run_id,
        request_id: approved.request_id,
        approval_id: approved.approval_id,
        idempotency_key: "k",
    };
    let result = start_run(&ctx.env.control, &start, SystemTime::now)
        .await
        .expect("start");
    assert!(matches!(result, StartResult::Accepted { .. }), "{result:?}");
}
