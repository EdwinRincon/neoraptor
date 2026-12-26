//! Gate A: deriving a run's state from its stored events
//! (docs/m1-protocol.md#replay).

mod common;

use common::{
    ApprovedRequest, TestEnv, insert_limits, seed_approved_request, seed_attempt_chain,
    seed_deployment_identity, seed_operator, seed_run, sqlstate, start_env,
};
use neoraptor::domain::{
    CaptureReasonCode, ExecutionOutcome, NotStartedReason, ObservationAvailability, RunLifecycle,
};
use neoraptor::replay::{ReplayError, RunState};
use neoraptor_db::StorageError;
use neoraptor_db::admission::{StartRequest, StartResult, start_run};
use neoraptor_db::evidence::{
    AppendBytes, BeginCapture, Unavailable, append_bytes, begin_capture, record_unavailable,
};
use neoraptor_db::recovery::{CloseCapture, close_capture, recover_capture};
use neoraptor_db::replay::{LoadRun, LoadRunError, load_run};
use std::time::SystemTime;
use uuid::Uuid;

const REASONS: [(CaptureReasonCode, &str); 7] = [
    (CaptureReasonCode::SourceUnavailable, "source_unavailable"),
    (CaptureReasonCode::SourceError, "source_error"),
    (CaptureReasonCode::CapExceeded, "cap_exceeded"),
    (CaptureReasonCode::WorkerTerminated, "worker_terminated"),
    (CaptureReasonCode::PersistenceFailure, "persistence_failure"),
    (
        CaptureReasonCode::RecoveryInterrupted,
        "recovery_interrupted",
    ),
    (CaptureReasonCode::IntegrityFailure, "integrity_failure"),
];

struct Ctx {
    env: TestEnv,
    operator_id: Uuid,
    tenant: (Uuid, Uuid),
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

    async fn run(&self) -> Uuid {
        seed_run(&self.env, self.operator_id, self.tenant.0, self.tenant.1).await
    }

    /// A run whose attempt was prepared outside admission.
    async fn prepared(&self) -> (Uuid, Uuid) {
        let run_id = self.run().await;
        let attempt_id = seed_attempt_chain(&self.env, run_id, self.operator_id)
            .await
            .attempt_id;
        self.event(run_id, "attempt_prepared", Some(attempt_id), "{}")
            .await
            .expect("prepare");
        (run_id, attempt_id)
    }

    /// Records the next event as the actor that owns `kind`.
    async fn event(
        &self,
        run_id: Uuid,
        kind: &str,
        attempt_id: Option<Uuid>,
        payload: &str,
    ) -> Result<(), sqlx::Error> {
        self.versioned_event(run_id, kind, 1, attempt_id, payload)
            .await
    }

    async fn versioned_event(
        &self,
        run_id: Uuid,
        kind: &str,
        version: i32,
        attempt_id: Option<Uuid>,
        payload: &str,
    ) -> Result<(), sqlx::Error> {
        let (pool, actor) = match kind {
            "run_aborted" => (&self.env.control, "operator"),
            "attempt_prepared" | "start_busy" | "attempt_outcome_recorded" => {
                (&self.env.control, "control_service")
            }
            _ => (&self.env.broker, "broker"),
        };
        sqlx::query(
            "INSERT INTO neoraptor.run_events \
             (id, run_id, event_sequence, schema_version, kind, actor, actor_operator_id, \
              actor_reference, attempt_id, payload, recorded_at) \
             SELECT $1, $2, max(event_sequence) + 1, $3, $4::neoraptor.event_kind, \
                    $5::neoraptor.actor_kind, $6, 'test', $7, $8::jsonb, now() \
             FROM neoraptor.run_events WHERE run_id = $2",
        )
        .bind(Uuid::now_v7())
        .bind(run_id)
        .bind(version)
        .bind(kind)
        .bind(actor)
        .bind((actor == "operator").then_some(self.operator_id))
        .bind(attempt_id)
        .bind(payload)
        .execute(pool)
        .await
        .map(|_| ())
    }

    fn request(&self, run_id: Uuid) -> LoadRun {
        LoadRun {
            run_id,
            tenant_id: self.tenant.0,
            engagement_id: self.tenant.1,
        }
    }

    async fn load(&self, run_id: Uuid) -> Result<RunState, LoadRunError> {
        load_run(&self.env.control, &self.request(run_id)).await
    }

    async fn migrate(&self, sql: &'static str) {
        sqlx::raw_sql(sql)
            .execute(&self.env.migrator)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }

    /// Every row of every table, as one digest.
    async fn contents(&self) -> String {
        sqlx::query_scalar(
            "SELECT md5(string_agg(query_to_xml(format('SELECT * FROM neoraptor.%I t \
                        ORDER BY t::text', tablename), true, false, '')::text, '' \
                    ORDER BY tablename)) \
             FROM pg_tables WHERE schemaname = 'neoraptor'",
        )
        .fetch_one(&self.env.migrator)
        .await
        .expect("digest the tables")
    }
}

#[tokio::test]
async fn a_new_run_is_created_and_has_no_attempt() {
    let ctx = Ctx::new().await;
    let run_id = ctx.run().await;
    let state = ctx.load(run_id).await.expect("load");
    assert_eq!(state.run.id().as_bytes(), run_id.as_bytes());
    assert_eq!(state.run.lifecycle(), RunLifecycle::Created);
    assert_eq!(state.attempt, None);
    assert!(!state.capture_closed);
    assert_eq!(state.last_sequence, 1);
}

/// Follows one run through the production commands. The broker, which does not
/// exist yet, is the only part played by the test.
#[tokio::test]
async fn a_real_start_capture_and_recovery_replays_to_its_state() {
    let ctx = Ctx::new().await;
    insert_limits(&ctx.env.control, &[]).await.expect("limits");
    let run_id = ctx.run().await;
    let ApprovedRequest {
        request_id,
        approval_id,
    } = seed_approved_request(&ctx.env, run_id, ctx.operator_id).await;
    let start = StartRequest {
        operator_id: ctx.operator_id,
        run_id,
        request_id,
        approval_id,
        idempotency_key: "key",
    };
    let started = start_run(&ctx.env.control, &start, SystemTime::now).await;
    let Ok(StartResult::Accepted { attempt_id }) = started else {
        panic!("start: {started:?}");
    };
    let state = ctx.load(run_id).await.expect("started");
    assert_eq!(state.run.lifecycle(), RunLifecycle::Active);
    let attempt = state.attempt.expect("attempt");
    assert_eq!(attempt.id.as_bytes(), attempt_id.as_bytes());
    assert_eq!((attempt.outcome, attempt.observation), (None, None));

    ctx.event(run_id, "launch_authorized", Some(attempt_id), "{}")
        .await
        .expect("launch");
    let artifact_id = Uuid::now_v7();
    let begin = BeginCapture {
        run_id,
        attempt_id,
        artifact_id,
        http_status: 200,
        content_type: None,
        content_length: None,
    };
    begin_capture(&ctx.env.ingestion, &begin)
        .await
        .expect("begin");
    let body = AppendBytes {
        run_id,
        artifact_id,
        first_chunk: 0,
        bytes: b"abc",
    };
    append_bytes(&ctx.env.ingestion, &body)
        .await
        .expect("append");
    ctx.event(run_id, "worker_stopped", Some(attempt_id), "{}")
        .await
        .expect("stop");
    let unknown = r#"{"outcome":"unknown"}"#;
    ctx.event(
        run_id,
        "attempt_outcome_recorded",
        Some(attempt_id),
        unknown,
    )
    .await
    .expect("outcome");
    // Evidence settled after the run ended does not change how it ended.
    recover_capture(&ctx.env.ingestion, run_id)
        .await
        .expect("recover");

    let state = ctx.load(run_id).await.expect("recovered");
    assert_eq!(state.run.lifecycle(), RunLifecycle::NeedsReconciliation);
    let attempt = state.attempt.expect("attempt");
    assert_eq!(attempt.outcome, Some(ExecutionOutcome::Unknown));
    assert_eq!(
        attempt.observation,
        Some(ObservationAvailability::Incomplete(
            CaptureReasonCode::RecoveryInterrupted
        ))
    );
}

#[tokio::test]
async fn every_outcome_is_read_back() {
    let ctx = Ctx::new().await;
    for (payload, outcome, lifecycle) in [
        (
            r#"{"outcome":"completed"}"#,
            ExecutionOutcome::Completed,
            RunLifecycle::Completed,
        ),
        (
            r#"{"outcome":"interrupted"}"#,
            ExecutionOutcome::Interrupted,
            RunLifecycle::NeedsReconciliation,
        ),
        (
            r#"{"outcome":"unknown"}"#,
            ExecutionOutcome::Unknown,
            RunLifecycle::NeedsReconciliation,
        ),
        (
            r#"{"outcome":"not_started","reason":"denied"}"#,
            ExecutionOutcome::NotStarted(NotStartedReason::Denied),
            RunLifecycle::Active,
        ),
        (
            r#"{"outcome":"not_started","reason":"cancelled"}"#,
            ExecutionOutcome::NotStarted(NotStartedReason::Cancelled),
            RunLifecycle::Active,
        ),
        (
            r#"{"outcome":"not_started","reason":"launch_failed"}"#,
            ExecutionOutcome::NotStarted(NotStartedReason::LaunchFailed),
            RunLifecycle::Active,
        ),
    ] {
        let (run_id, attempt_id) = ctx.prepared().await;
        ctx.event(
            run_id,
            "attempt_outcome_recorded",
            Some(attempt_id),
            payload,
        )
        .await
        .expect("record");
        let state = ctx.load(run_id).await.expect("load");
        assert_eq!(state.run.lifecycle(), lifecycle, "{payload}");
        assert_eq!(state.attempt.expect("attempt").outcome, Some(outcome));
    }
}

#[tokio::test]
async fn every_capture_reason_is_read_back() {
    let ctx = Ctx::new().await;
    for (reason, code) in REASONS {
        let (run_id, attempt_id) = ctx.prepared().await;
        let request = Unavailable {
            run_id,
            attempt_id,
            reason,
        };
        record_unavailable(&ctx.env.ingestion, &request)
            .await
            .expect("record");
        let state = ctx.load(run_id).await.expect("load");
        assert_eq!(
            state.attempt.expect("attempt").observation,
            Some(ObservationAvailability::Unavailable(reason)),
            "{code}"
        );
    }
}

#[tokio::test]
async fn a_closed_capture_is_read_back() {
    let ctx = Ctx::new().await;
    let (run_id, _) = ctx.prepared().await;
    // Damage no service can do: more bytes retained than the run may hold.
    sqlx::query(
        "INSERT INTO neoraptor.evidence_artifacts \
         (id, run_id, attempt_id, lifecycle, max_retained_bytes, reserved_bytes, \
          retained_bytes, http_status, created_at) \
         SELECT $1, run_id, id, 'staging', 1000000, 1000000, 0, 200, now() \
         FROM neoraptor.execution_attempts WHERE run_id = $2",
    )
    .bind(Uuid::now_v7())
    .bind(run_id)
    .execute(&ctx.env.migrator)
    .await
    .expect("damage");
    let request = CloseCapture {
        run_id,
        operator_id: ctx.operator_id,
    };
    close_capture(&ctx.env.control, &request)
        .await
        .expect("close");
    assert!(ctx.load(run_id).await.expect("load").capture_closed);
}

#[tokio::test]
async fn replaying_twice_agrees_and_changes_no_table() {
    let ctx = Ctx::new().await;
    let (run_id, _) = ctx.prepared().await;
    let before = ctx.contents().await;
    let first = ctx.load(run_id).await.expect("first");
    assert_eq!(ctx.load(run_id).await.expect("second"), first);
    assert_eq!(ctx.contents().await, before);
}

/// Reading `runs` is made to write a row, which the database must refuse.
#[tokio::test]
async fn the_database_refuses_a_write_during_replay() {
    let ctx = Ctx::new().await;
    let run_id = ctx.run().await;
    ctx.migrate(
        "CREATE TABLE neoraptor.probe (n INTEGER); \
         GRANT INSERT ON neoraptor.probe TO neoraptor_control; \
         CREATE FUNCTION neoraptor.probe_write() RETURNS BOOLEAN LANGUAGE plpgsql VOLATILE AS \
         $$ BEGIN INSERT INTO neoraptor.probe VALUES (1); RETURN true; END $$; \
         ALTER TABLE neoraptor.runs RENAME TO runs_stored; \
         CREATE VIEW neoraptor.runs AS \
           SELECT * FROM neoraptor.runs_stored WHERE neoraptor.probe_write(); \
         GRANT SELECT ON neoraptor.runs TO neoraptor_control;",
    )
    .await;
    // Positive control: outside replay, the same read is allowed to write.
    sqlx::query("SELECT id FROM neoraptor.runs")
        .execute(&ctx.env.control)
        .await
        .expect("the probe works");
    let err = ctx.load(run_id).await.unwrap_err();
    let LoadRunError::Storage(StorageError::Database(e)) = err else {
        panic!("{err}");
    };
    assert_eq!(sqlstate(&e), "25006", "{e}");
}

#[tokio::test]
async fn a_run_of_another_tenant_or_engagement_is_not_found() {
    let ctx = Ctx::new().await;
    let run_id = ctx.run().await;
    let own = ctx.request(run_id);
    for request in [
        LoadRun {
            run_id: Uuid::now_v7(),
            ..own
        },
        LoadRun {
            tenant_id: Uuid::now_v7(),
            ..own
        },
        LoadRun {
            engagement_id: Uuid::now_v7(),
            ..own
        },
    ] {
        let err = load_run(&ctx.env.control, &request).await.unwrap_err();
        assert!(matches!(err, LoadRunError::NotFound), "{err}");
    }
}

#[tokio::test]
async fn an_unknown_version_or_kind_is_refused() {
    let ctx = Ctx::new().await;
    let run_id = ctx.run().await;
    ctx.versioned_event(run_id, "start_busy", 2, None, "{}")
        .await
        .expect("newer event");
    let err = ctx.load(run_id).await.unwrap_err();
    assert!(
        matches!(err, LoadRunError::UnsupportedVersion { sequence: 2 }),
        "{err}"
    );

    let run_id = ctx.run().await;
    ctx.migrate("ALTER TYPE neoraptor.event_kind ADD VALUE 'from_the_future'")
        .await;
    ctx.event(run_id, "from_the_future", None, "{}")
        .await
        .expect("unknown event");
    let err = ctx.load(run_id).await.unwrap_err();
    assert!(
        matches!(err, LoadRunError::UnknownKind { sequence: 2 }),
        "{err}"
    );
}

#[tokio::test]
async fn a_missing_event_is_refused() {
    let ctx = Ctx::new().await;
    let run_id = ctx.run().await;
    for _ in 0..2 {
        ctx.event(run_id, "start_busy", None, "{}")
            .await
            .expect("event");
    }
    ctx.migrate("DELETE FROM neoraptor.run_events WHERE event_sequence = 2")
        .await;
    let err = ctx.load(run_id).await.unwrap_err();
    assert!(
        matches!(
            err,
            LoadRunError::InvalidHistory(ReplayError::OutOfOrder {
                expected: 2,
                found: 3
            })
        ),
        "{err}"
    );
}

#[tokio::test]
async fn events_that_disagree_with_the_stored_records_are_refused() {
    let ctx = Ctx::new().await;
    // An attempt that no event mentions.
    let run_id = ctx.run().await;
    seed_attempt_chain(&ctx.env, run_id, ctx.operator_id).await;
    let err = ctx.load(run_id).await.unwrap_err();
    assert!(matches!(err, LoadRunError::Inconsistent(_)), "{err}");

    // An observation whose record is gone.
    let (run_id, attempt_id) = ctx.prepared().await;
    let request = Unavailable {
        run_id,
        attempt_id,
        reason: CaptureReasonCode::SourceError,
    };
    record_unavailable(&ctx.env.ingestion, &request)
        .await
        .expect("record");
    ctx.load(run_id).await.expect("consistent");
    ctx.migrate("DELETE FROM neoraptor.attempt_observations")
        .await;
    let err = ctx.load(run_id).await.unwrap_err();
    assert!(matches!(err, LoadRunError::Inconsistent(_)), "{err}");
}

/// Longer than two pages, and ending exactly at a page boundary.
#[tokio::test]
async fn a_long_history_is_read_to_its_end() {
    let ctx = Ctx::new().await;
    for last in [1_000_i64, 1_203] {
        let run_id = ctx.run().await;
        sqlx::query(
            "INSERT INTO neoraptor.run_events \
             (id, run_id, event_sequence, schema_version, kind, actor, actor_reference, \
              payload, recorded_at) \
             SELECT gen_random_uuid(), $1, n, 1, 'start_busy', 'control_service', 'test', \
                    '{}'::jsonb, now() FROM generate_series(2, $2) n",
        )
        .bind(run_id)
        .bind(last)
        .execute(&ctx.env.control)
        .await
        .expect("fill history");
        let state = ctx.load(run_id).await.expect("load");
        assert_eq!(i64::try_from(state.last_sequence).unwrap(), last);
    }
}

#[tokio::test]
async fn the_database_refuses_a_second_attempt_outcome_or_abort() {
    let ctx = Ctx::new().await;
    let (run_id, attempt_id) = ctx.prepared().await;
    let attempt = Some(attempt_id);
    let not_started = r#"{"outcome":"not_started","reason":"cancelled"}"#;
    ctx.event(run_id, "attempt_outcome_recorded", attempt, not_started)
        .await
        .expect("outcome");
    ctx.event(run_id, "run_aborted", None, "{}")
        .await
        .expect("abort");
    for (kind, attempt, payload) in [
        ("attempt_prepared", attempt, "{}"),
        (
            "attempt_outcome_recorded",
            attempt,
            r#"{"outcome":"completed"}"#,
        ),
        ("run_aborted", None, "{}"),
    ] {
        let err = ctx
            .event(run_id, kind, attempt, payload)
            .await
            .expect_err(kind);
        assert_eq!(sqlstate(&err), "23505", "{kind}: {err}");
    }
    let state = ctx.load(run_id).await.expect("load");
    assert_eq!(state.run.lifecycle(), RunLifecycle::Aborted);
}

#[tokio::test]
async fn the_database_refuses_a_malformed_outcome_or_preparation() {
    let ctx = Ctx::new().await;
    let (run_id, attempt_id) = ctx.prepared().await;
    let attempt = Some(attempt_id);
    for (attempt, payload) in [
        (None, r#"{"outcome":"completed"}"#),
        (attempt, "{}"),
        (attempt, r#"{"outcome":"finished"}"#),
        (attempt, r#"{"outcome":"not_started"}"#),
        (attempt, r#"{"outcome":"not_started","reason":"tired"}"#),
        (attempt, r#"{"outcome":"completed","reason":"denied"}"#),
        (attempt, r#"{"outcome":"completed","note":"x"}"#),
    ] {
        let err = ctx
            .event(run_id, "attempt_outcome_recorded", attempt, payload)
            .await
            .expect_err(payload);
        assert_eq!(sqlstate(&err), "23514", "{payload}: {err}");
    }
    let run_id = ctx.run().await;
    let err = ctx
        .event(run_id, "attempt_prepared", None, "{}")
        .await
        .expect_err("no attempt");
    assert_eq!(sqlstate(&err), "23514", "{err}");
}
