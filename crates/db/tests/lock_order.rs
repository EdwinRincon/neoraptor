//! Gate A: every command takes its advisory locks in the documented order, so
//! two commands can never wait for each other
//! (docs/m1-protocol.md#transaction-and-ordering-requirements).

mod common;

use common::{
    SEEDED_HOST, TestEnv, confirm_cleanup, next_event, reserve_claim, seed_attempt_chain,
    seed_deployment_identity, seed_operator, seed_run, start_env, until_waiting,
};
use neoraptor::config::{FirewallProfile, FixtureEndpoint, ImageDigest};
use neoraptor::domain::{CaptureReasonCode, ExecutionOutcome, FixtureKey, ResourceLimitsInput};
use neoraptor_db::admission::{StartRequest, start_run};
use neoraptor_db::approval::{ApproveRequest, ProposeRequest, approve_request, propose_request};
use neoraptor_db::broker::{
    RegisterBroker, WorkerEnd, authorize_launch, claim_attempt, confirm_cleanup as confirm_removed,
    record_created, record_outcome, record_started, record_worker_end, register_broker,
    request_create, request_start, unfinished_claims,
};
use neoraptor_db::configuration::{
    ConfigureExecution, ConfigureFixture, configure_execution, configure_fixture,
};
use neoraptor_db::evidence::{
    AppendBytes, BeginCapture, Completeness, FinalizeCapture, Unavailable, append_bytes,
    begin_capture, finalize_capture, record_unavailable,
};
use neoraptor_db::policy::{CreatePolicy, create_policy};
use neoraptor_db::recovery::{CloseCapture, close_capture, recover_capture};
use neoraptor_db::runs::{CreateRun, create_run};
use neoraptor_db::slot::release_slot;
use neoraptor_db::stop::{AbortRun, RevocationReason, RevokePolicy, abort_run, revoke_policy};
use sqlx::{Postgres, Transaction};
use std::fmt::Debug;
use std::net::Ipv4Addr;
use std::pin::pin;
use std::time::{Duration, SystemTime};
use uuid::Uuid;

const OPERATOR: i32 = 0;
const SLOT: i32 = 1;
const AUTHORIZATION: i32 = 3;
const CAPTURE: i32 = 5;
const APPEND: i32 = 7;
const CONFIGURATION: i32 = 8;
const ALL: [i32; 6] = [
    OPERATOR,
    SLOT,
    AUTHORIZATION,
    CAPTURE,
    APPEND,
    CONFIGURATION,
];

const LIMITS: ResourceLimitsInput = ResourceLimitsInput {
    execution_runtime: Duration::from_secs(15),
    connect_timeout: Duration::from_secs(2),
    response_header_bytes: 32 * 1024,
    artifact_capture_bytes: 10 * 1024 * 1024,
    run_capture_bytes: 100 * 1024 * 1024,
    worker_memory_bytes: 256 * 1024 * 1024,
    worker_cpu_cores: 1,
    worker_processes: 32,
    writable_temp_bytes: 16 * 1024 * 1024,
};

/// Whose locks a command takes.
struct Subject<'a> {
    env: &'a TestEnv,
    /// What the lock of class 0 is for: an operator, or the broker's epoch.
    first_key: String,
    run_id: Uuid,
}

impl Subject<'_> {
    async fn hold(&self, classes: &[i32]) -> Transaction<'static, Postgres> {
        let mut tx = self.env.migrator.begin().await.expect("begin");
        for class in classes {
            let key = match *class {
                OPERATOR => Some(self.first_key.clone()),
                SLOT | CONFIGURATION => None,
                _ => Some(self.run_id.to_string()),
            };
            sqlx::query("SELECT pg_advisory_xact_lock($1, coalesce(hashtext($2::text), 0))")
                .bind(class)
                .bind(key)
                .execute(&mut *tx)
                .await
                .expect("hold a lock");
        }
        tx
    }

    /// Asserts that `command` takes exactly `classes`, in that order, then lets it
    /// succeed. It is stopped at each lock in turn to read what it already holds.
    async fn takes<T, E, F>(&self, name: &str, classes: &[i32], command: impl Fn() -> F)
    where
        T: Debug,
        E: Debug,
        F: Future<Output = Result<T, E>>,
    {
        assert!(classes.is_sorted(), "{name}: {classes:?}");
        for (position, class) in classes.iter().enumerate() {
            let holder = self.hold(&[*class]).await;
            let mut running = pin!(command());
            tokio::select! {
                result = &mut running => panic!("{name} did not wait at class {class}: {result:?}"),
                () = until_waiting(self.env, 1, || false) => {}
            }
            let (pid, waiting): (i32, i32) = sqlx::query_as(
                "SELECT pid, classid::int FROM pg_locks WHERE locktype = 'advisory' AND NOT granted",
            )
            .fetch_one(&self.env.migrator)
            .await
            .expect("the waiting backend");
            let held: Vec<i32> = sqlx::query_scalar(
                "SELECT DISTINCT classid::int FROM pg_locks \
                 WHERE locktype = 'advisory' AND granted AND pid = $1 ORDER BY 1",
            )
            .bind(pid)
            .fetch_all(&self.env.migrator)
            .await
            .expect("held locks");
            assert_eq!(waiting, *class, "{name}");
            assert_eq!(held, classes[..position], "{name}, waiting at {class}");

            // Ends the command before it can commit, so it can run again.
            sqlx::query("SELECT pg_terminate_backend($1)")
                .bind(pid)
                .execute(&self.env.migrator)
                .await
                .expect("stop the command");
            running.await.expect_err("the command was stopped");
            holder.rollback().await.expect("release the lock");
        }

        let others: Vec<i32> = ALL.into_iter().filter(|c| !classes.contains(c)).collect();
        let holder = self.hold(&others).await;
        tokio::select! {
            result = command() => { result.unwrap_or_else(|e| panic!("{name}: {e:?}")); }
            () = until_waiting(self.env, 1, || false) => panic!("{name} takes one of {others:?}"),
        }
        holder.rollback().await.expect("release the locks");
    }
}

fn key() -> FixtureKey {
    FixtureKey::try_new("shop").expect("key")
}

fn image() -> ImageDigest {
    ImageDigest::try_new(format!("sha256:{}", "a".repeat(64))).expect("digest")
}

#[tokio::test]
async fn control_commands_take_their_locks_in_order() {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let pool = &env.control;
    let [run_id, policy_revision_id, request_id, approval_id] = [(); 4].map(|()| Uuid::now_v7());
    let subject = Subject {
        env: &env,
        first_key: operator_id.to_string(),
        run_id,
    };

    let fixture = ConfigureFixture {
        revision_id: Uuid::now_v7(),
        operator_id,
        fixture_key: key(),
        endpoint: FixtureEndpoint::try_new(Ipv4Addr::new(10, 0, 0, 5), 8080).expect("endpoint"),
    };
    subject
        .takes("configure_fixture", &[OPERATOR, CONFIGURATION], || {
            configure_fixture(pool, &fixture)
        })
        .await;

    let execution = ConfigureExecution {
        revision_id: Uuid::now_v7(),
        operator_id,
        worker_image: image(),
        fixture_image: image(),
        firewall_profile: FirewallProfile::try_new("default").expect("profile"),
        limits: LIMITS,
    };
    subject
        .takes("configure_execution", &[OPERATOR, CONFIGURATION], || {
            configure_execution(pool, &execution)
        })
        .await;

    let run = CreateRun {
        run_id,
        operator_id,
        tenant_id,
        engagement_id,
    };
    subject
        .takes("create_run", &[OPERATOR, APPEND], || create_run(pool, &run))
        .await;

    let policy = CreatePolicy {
        policy_revision_id,
        run_id,
        operator_id,
        fixture_key: key(),
        valid_from: SystemTime::now() - Duration::from_secs(60),
        valid_until: SystemTime::now() + Duration::from_secs(3600),
        limits: LIMITS,
    };
    subject
        .takes("create_policy", &[OPERATOR, AUTHORIZATION, APPEND], || {
            create_policy(pool, &policy)
        })
        .await;

    let request = ProposeRequest {
        request_id,
        run_id,
        operator_id,
        fixture_key: key(),
    };
    subject
        .takes("propose_request", &[OPERATOR, APPEND], || {
            propose_request(pool, &request)
        })
        .await;

    let approval = ApproveRequest {
        approval_id,
        run_id,
        request_id,
        policy_revision_id,
        operator_id,
    };
    subject
        .takes(
            "approve_request",
            &[OPERATOR, AUTHORIZATION, APPEND],
            || approve_request(pool, &approval, SystemTime::now),
        )
        .await;

    let start = StartRequest {
        operator_id,
        run_id,
        request_id,
        approval_id,
        idempotency_key: "key",
    };
    subject
        .takes(
            "start_run",
            &[OPERATOR, SLOT, AUTHORIZATION, APPEND],
            || start_run(pool, &start, SystemTime::now),
        )
        .await;

    let attempt_id = sqlx::query_scalar("SELECT id FROM neoraptor.execution_attempts")
        .fetch_one(pool)
        .await
        .expect("the started attempt");
    next_event(
        &env.broker,
        run_id,
        "attempt_outcome_recorded",
        "broker",
        attempt_id,
        r#"{"outcome":"not_started","reason":"cancelled"}"#,
    )
    .await;
    confirm_cleanup(&env, attempt_id).await;
    subject
        .takes("release_slot", &[SLOT], || release_slot(pool, attempt_id))
        .await;

    let revocation = RevokePolicy {
        run_id,
        policy_revision_id,
        operator_id,
        reason: RevocationReason::OperatorRequested,
    };
    subject
        .takes("revoke_policy", &[OPERATOR, AUTHORIZATION, APPEND], || {
            revoke_policy(pool, &revocation)
        })
        .await;

    let unstarted = seed_run(&env, operator_id, tenant_id, engagement_id).await;
    let abort = AbortRun {
        run_id: unstarted,
        operator_id,
    };
    Subject {
        run_id: unstarted,
        ..subject
    }
    .takes("abort_run", &[OPERATOR, APPEND], || abort_run(pool, &abort))
    .await;
}

/// Records the run's next event as the broker.
async fn broker_event(env: &TestEnv, run_id: Uuid, attempt_id: Uuid, kind: &str) {
    next_event(&env.broker, run_id, kind, "broker", attempt_id, "{}").await;
}

#[tokio::test]
async fn capture_commands_take_their_locks_in_order() {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let pool = &env.ingestion;
    // One run each: captured, unobserved, interrupted, and damaged.
    let mut runs = Vec::new();
    for _ in 0..4 {
        let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;
        let attempt_id = seed_attempt_chain(&env, run_id, operator_id)
            .await
            .attempt_id;
        broker_event(&env, run_id, attempt_id, "launch_authorized").await;
        runs.push((run_id, attempt_id));
    }
    let subject = |run_id| Subject {
        env: &env,
        first_key: operator_id.to_string(),
        run_id,
    };
    let capture = |(run_id, attempt_id): (Uuid, Uuid)| BeginCapture {
        run_id,
        attempt_id,
        artifact_id: Uuid::now_v7(),
        http_status: 200,
        content_type: None,
        content_length: None,
    };

    let begin = capture(runs[0]);
    let run_id = begin.run_id;
    let artifact_id = begin.artifact_id;
    subject(run_id)
        .takes("begin_capture", &[CAPTURE], || begin_capture(pool, &begin))
        .await;
    let body = AppendBytes {
        run_id,
        artifact_id,
        first_chunk: 0,
        bytes: b"abc",
    };
    subject(run_id)
        .takes("append_bytes", &[CAPTURE], || append_bytes(pool, &body))
        .await;
    let finalize = FinalizeCapture {
        run_id,
        artifact_id,
        completeness: Completeness::Complete,
    };
    subject(run_id)
        .takes("finalize_capture", &[CAPTURE, APPEND], || {
            finalize_capture(pool, &finalize)
        })
        .await;

    let (run_id, attempt_id) = runs[1];
    let unavailable = Unavailable {
        run_id,
        attempt_id,
        reason: CaptureReasonCode::SourceUnavailable,
    };
    subject(run_id)
        .takes("record_unavailable", &[CAPTURE, APPEND], || {
            record_unavailable(pool, &unavailable)
        })
        .await;

    let (run_id, attempt_id) = runs[2];
    broker_event(&env, run_id, attempt_id, "worker_stopped").await;
    subject(run_id)
        .takes("recover_capture", &[CAPTURE, APPEND], || {
            recover_capture(pool, run_id)
        })
        .await;

    let (run_id, attempt_id) = runs[3];
    begin_capture(pool, &capture(runs[3])).await.expect("begin");
    broker_event(&env, run_id, attempt_id, "worker_stopped").await;
    // Claims bytes that no chunk holds. No service can do this: every trigger is off.
    let mut damage = env.migrator.begin().await.expect("begin");
    sqlx::query("SET LOCAL session_replication_role = replica")
        .execute(&mut *damage)
        .await
        .expect("disable triggers");
    sqlx::query("UPDATE neoraptor.evidence_artifacts SET retained_bytes = 1 WHERE run_id = $1")
        .bind(run_id)
        .execute(&mut *damage)
        .await
        .expect("damage");
    damage.commit().await.expect("commit damage");
    let close = CloseCapture {
        run_id,
        operator_id,
    };
    subject(run_id)
        .takes("close_capture", &[OPERATOR, CAPTURE, APPEND], || {
            close_capture(&env.control, &close)
        })
        .await;
}

#[tokio::test]
async fn broker_commands_take_their_locks_in_order() {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;
    let id = seed_attempt_chain(&env, run_id, operator_id)
        .await
        .attempt_id;
    reserve_claim(&env, id).await;
    let pool = &env.broker;
    let subject = Subject {
        env: &env,
        first_key: "broker_epoch".to_owned(),
        run_id,
    };

    let request = RegisterBroker {
        deployment_id: Uuid::now_v7(),
        host_identity: SEEDED_HOST,
    };
    subject
        .takes("register_broker", &[OPERATOR], || {
            register_broker(pool, &request)
        })
        .await;
    let epoch = register_broker(pool, &request).await.expect("register");
    let both = [OPERATOR, APPEND];
    subject
        .takes("claim_attempt", &both, || claim_attempt(pool, &epoch, id))
        .await;
    subject
        .takes("unfinished_claims", &[OPERATOR], || {
            unfinished_claims(pool, &epoch)
        })
        .await;
    subject
        .takes(
            "authorize_launch",
            &[OPERATOR, AUTHORIZATION, APPEND],
            || authorize_launch(pool, &epoch, id, SystemTime::now),
        )
        .await;
    subject
        .takes("request_create", &both, || request_create(pool, &epoch, id))
        .await;
    subject
        .takes("record_created", &both, || {
            record_created(pool, &epoch, id, "c1")
        })
        .await;
    subject
        .takes("request_start", &both, || request_start(pool, &epoch, id))
        .await;
    subject
        .takes("record_started", &both, || record_started(pool, &epoch, id))
        .await;
    subject
        .takes("record_worker_end", &both, || {
            record_worker_end(pool, &epoch, id, WorkerEnd::Stopped, None)
        })
        .await;
    subject
        .takes("record_outcome", &both, || {
            record_outcome(pool, &epoch, id, ExecutionOutcome::Completed)
        })
        .await;
    subject
        .takes("confirm_cleanup", &[OPERATOR], || {
            confirm_removed(pool, &epoch, id)
        })
        .await;
}
