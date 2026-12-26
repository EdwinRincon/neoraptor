//! Gate A: recovering an interrupted capture, and closing one that cannot be
//! verified (docs/m1-protocol.md#recovery-and-capture-accounting).

mod common;

use common::{
    Phases, TestEnv, commit_acknowledgement_losing_pool, seed_attempt_chain,
    seed_deployment_identity, seed_operator, seed_run, start_env, until_waiting,
};
use neoraptor::domain::{CaptureReasonCode, ObservationAvailability};
use neoraptor_db::StorageError;
use neoraptor_db::evidence::{
    AppendBytes, BeginCapture, CaptureError, Completeness, FinalizeCapture, append_bytes,
    begin_capture, finalize_capture,
};
use neoraptor_db::recovery::{
    CloseCapture, CloseCaptureError, RecordedObservation, RecoverError, Recovered,
    UnverifiableReason, close_capture, recover_capture,
};
use sqlx::PgPool;
use uuid::Uuid;

const INTERRUPTED: CaptureReasonCode = CaptureReasonCode::RecoveryInterrupted;

struct Ctx {
    env: TestEnv,
    operator_id: Uuid,
    tenant: (Uuid, Uuid),
}

#[derive(Clone, Copy)]
struct Attempt {
    run_id: Uuid,
    attempt_id: Uuid,
    artifact_id: Uuid,
}

impl Attempt {
    fn observed(&self, availability: ObservationAvailability) -> Recovered {
        Recovered {
            observations: vec![RecordedObservation {
                attempt_id: self.attempt_id,
                availability,
            }],
            counters_corrected: false,
        }
    }
}

fn nothing() -> Recovered {
    Recovered {
        observations: vec![],
        counters_corrected: false,
    }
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

    async fn unlaunched(&self) -> Attempt {
        let run_id = seed_run(&self.env, self.operator_id, self.tenant.0, self.tenant.1).await;
        let chain = seed_attempt_chain(&self.env, run_id, self.operator_id).await;
        Attempt {
            run_id,
            attempt_id: chain.attempt_id,
            artifact_id: Uuid::now_v7(),
        }
    }

    async fn launched(&self) -> Attempt {
        let a = self.unlaunched().await;
        self.broker_event(a, "launch_authorized").await;
        a
    }

    async fn broker_event(&self, a: Attempt, kind: &str) {
        sqlx::query(
            "INSERT INTO neoraptor.run_events \
             (id, run_id, event_sequence, schema_version, kind, actor, actor_reference, \
              attempt_id, payload, recorded_at) \
             SELECT $1, $2, max(event_sequence) + 1, 1, $3::neoraptor.event_kind, 'broker', \
                    'test', $4, '{}'::jsonb, now() \
             FROM neoraptor.run_events WHERE run_id = $2",
        )
        .bind(Uuid::now_v7())
        .bind(a.run_id)
        .bind(kind)
        .bind(a.attempt_id)
        .execute(&self.env.broker)
        .await
        .expect("record a broker event");
    }

    /// An unfinished capture holding "abc" in two chunks, its worker running.
    async fn staging(&self) -> Attempt {
        let a = self.launched().await;
        let request = BeginCapture {
            run_id: a.run_id,
            attempt_id: a.attempt_id,
            artifact_id: a.artifact_id,
            http_status: 200,
            content_type: None,
            content_length: None,
        };
        begin_capture(&self.env.ingestion, &request)
            .await
            .expect("begin");
        self.append(a, 0, b"ab").await.expect("first chunk");
        self.append(a, 1, b"c").await.expect("second chunk");
        a
    }

    async fn interrupted(&self) -> Attempt {
        let a = self.staging().await;
        self.broker_event(a, "worker_stopped").await;
        a
    }

    async fn finalized(&self) -> Attempt {
        let a = self.interrupted().await;
        let request = FinalizeCapture {
            run_id: a.run_id,
            artifact_id: a.artifact_id,
            completeness: Completeness::Complete,
        };
        finalize_capture(&self.env.ingestion, &request)
            .await
            .expect("finalize");
        a
    }

    async fn append(
        &self,
        a: Attempt,
        first_chunk: u32,
        bytes: &[u8],
    ) -> Result<u32, CaptureError> {
        let request = AppendBytes {
            run_id: a.run_id,
            artifact_id: a.artifact_id,
            first_chunk,
            bytes,
        };
        append_bytes(&self.env.ingestion, &request).await
    }

    async fn recover(&self, a: Attempt) -> Result<Recovered, RecoverError> {
        recover_capture(&self.env.ingestion, a.run_id).await
    }

    async fn close(&self, a: Attempt) -> Result<(), CloseCaptureError> {
        self.close_as(a, self.operator_id).await
    }

    async fn close_as(&self, a: Attempt, operator_id: Uuid) -> Result<(), CloseCaptureError> {
        let request = CloseCapture {
            run_id: a.run_id,
            operator_id,
        };
        close_capture(&self.env.control, &request).await
    }

    /// Damages stored evidence as no service can: with every trigger off.
    async fn damage(&self, a: Attempt, sql: &'static str) {
        let mut tx = self.env.migrator.begin().await.expect("begin");
        sqlx::query("SET LOCAL session_replication_role = replica")
            .execute(&mut *tx)
            .await
            .expect("disable triggers");
        let changed = sqlx::query(sql)
            .bind(a.artifact_id)
            .execute(&mut *tx)
            .await
            .expect("damage");
        assert_eq!(changed.rows_affected(), 1, "{sql}");
        tx.commit().await.expect("commit damage");
    }

    /// An interrupted capture that lost its first chunk.
    async fn damaged(&self) -> Attempt {
        let a = self.interrupted().await;
        self.damage(
            a,
            "DELETE FROM neoraptor.artifact_chunks WHERE artifact_id = $1 AND chunk_number = 0",
        )
        .await;
        a
    }

    async fn set_counters(&self, a: Attempt, reserved: i64, retained: i64) {
        sqlx::query(
            "UPDATE neoraptor.run_capture_accounting \
             SET reserved_bytes = $2, retained_bytes = $3 WHERE run_id = $1",
        )
        .bind(a.run_id)
        .bind(reserved)
        .bind(retained)
        .execute(&self.env.migrator)
        .await
        .expect("set counters");
    }

    /// (reserved, retained) bytes of the run.
    async fn counters(&self, a: Attempt) -> (i64, i64) {
        sqlx::query_as(
            "SELECT reserved_bytes, retained_bytes FROM neoraptor.run_capture_accounting \
             WHERE run_id = $1",
        )
        .bind(a.run_id)
        .fetch_one(&self.env.control)
        .await
        .expect("read counters")
    }

    /// Kinds recorded after `run_created` by anyone but the broker, in order.
    async fn events(&self, a: Attempt) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT kind::text FROM neoraptor.run_events \
             WHERE run_id = $1 AND event_sequence > 1 AND actor <> 'broker' \
             ORDER BY event_sequence",
        )
        .bind(a.run_id)
        .fetch_all(&self.env.control)
        .await
        .expect("read events")
    }

    async fn payload_matches(&self, a: Attempt, kind: &str, expected: &str) -> bool {
        sqlx::query_scalar(
            "SELECT payload = $3::jsonb FROM neoraptor.run_events \
             WHERE run_id = $1 AND kind = $2::neoraptor.event_kind",
        )
        .bind(a.run_id)
        .bind(kind)
        .bind(expected)
        .fetch_one(&self.env.control)
        .await
        .expect("read payload")
    }
}

#[tokio::test]
async fn an_interrupted_capture_keeps_its_bytes_as_incomplete() {
    let ctx = Ctx::new().await;
    let a = ctx.interrupted().await;
    let recovered = ctx.recover(a).await.expect("recover");
    assert_eq!(
        recovered,
        a.observed(ObservationAvailability::Incomplete(INTERRUPTED))
    );
    assert_eq!(ctx.counters(a).await, (0, 3));
    assert_eq!(
        ctx.events(a).await,
        ["artifact_finalized", "observation_recorded"]
    );
}

#[tokio::test]
async fn an_attempt_without_a_response_becomes_unavailable() {
    let ctx = Ctx::new().await;
    let a = ctx.launched().await;
    ctx.broker_event(a, "worker_stopped").await;
    let recovered = ctx.recover(a).await.expect("recover");
    assert_eq!(
        recovered,
        a.observed(ObservationAvailability::Unavailable(INTERRUPTED))
    );
    assert_eq!(ctx.events(a).await, ["observation_recorded"]);
}

#[tokio::test]
async fn an_unlaunched_attempt_gets_no_observation() {
    let ctx = Ctx::new().await;
    let a = ctx.unlaunched().await;
    assert_eq!(ctx.recover(a).await.expect("recover"), nothing());
    assert!(ctx.events(a).await.is_empty());
}

#[tokio::test]
async fn a_repeated_recovery_writes_nothing() {
    let ctx = Ctx::new().await;
    let a = ctx.interrupted().await;
    ctx.recover(a).await.expect("recover");
    assert_eq!(ctx.recover(a).await.expect("again"), nothing());
    assert_eq!(ctx.events(a).await.len(), 2);
}

#[tokio::test]
async fn nothing_is_recovered_while_the_worker_may_run() {
    let ctx = Ctx::new().await;
    let a = ctx.staging().await;
    let err = ctx.recover(a).await.unwrap_err();
    assert!(matches!(err, RecoverError::WorkerMayRun), "{err}");
    assert!(ctx.events(a).await.is_empty());
}

#[tokio::test]
async fn an_unknown_run_is_not_found() {
    let ctx = Ctx::new().await;
    let a = Attempt {
        run_id: Uuid::now_v7(),
        attempt_id: Uuid::now_v7(),
        artifact_id: Uuid::now_v7(),
    };
    let err = ctx.recover(a).await.unwrap_err();
    assert!(matches!(err, RecoverError::NotFound), "{err}");
    let err = ctx.close(a).await.unwrap_err();
    assert!(matches!(err, CloseCaptureError::NotFound), "{err}");
}

#[tokio::test]
async fn wrong_counters_are_corrected_from_verified_artifacts() {
    let ctx = Ctx::new().await;
    let a = ctx.finalized().await;
    ctx.set_counters(a, 7, 2).await;
    let recovered = ctx.recover(a).await.expect("recover");
    assert!(recovered.counters_corrected);
    assert!(recovered.observations.is_empty());
    assert_eq!(ctx.counters(a).await, (0, 3));
    let expected = format!(
        r#"{{"prior_reserved_bytes":7,"prior_retained_bytes":2,"reserved_bytes":0,"retained_bytes":3,"artifact_ids":["{}"]}}"#,
        a.artifact_id
    );
    let kind = "accounting_reconciliation_recorded";
    assert!(ctx.payload_matches(a, kind, &expected).await);
    assert_eq!(ctx.recover(a).await.expect("again"), nothing());
}

#[tokio::test]
async fn wrong_counters_do_not_stop_an_interrupted_capture() {
    let ctx = Ctx::new().await;
    let a = ctx.interrupted().await;
    ctx.set_counters(a, 0, 0).await;
    let recovered = ctx.recover(a).await.expect("recover");
    assert!(recovered.counters_corrected);
    assert_eq!(recovered.observations.len(), 1);
    assert_eq!(ctx.counters(a).await, (0, 3));
}

#[tokio::test]
async fn damaged_evidence_is_refused_and_left_as_it_was() {
    let ctx = Ctx::new().await;
    let cases = [
        (
            ctx.interrupted().await,
            "DELETE FROM neoraptor.artifact_chunks WHERE artifact_id = $1 AND chunk_number = 0",
            UnverifiableReason::ChunksDisagree,
        ),
        // Every byte is present, but the numbering has a gap.
        (
            ctx.interrupted().await,
            "UPDATE neoraptor.artifact_chunks SET chunk_number = 5 \
             WHERE artifact_id = $1 AND chunk_number = 1",
            UnverifiableReason::ChunksDisagree,
        ),
        (
            ctx.finalized().await,
            "UPDATE neoraptor.artifact_chunks SET chunk_bytes = 'xy' \
             WHERE artifact_id = $1 AND chunk_number = 0",
            UnverifiableReason::DigestMismatch,
        ),
        (
            ctx.interrupted().await,
            "UPDATE neoraptor.run_capture_accounting SET capture_limit = 1, reserved_bytes = 0 \
             WHERE run_id = (SELECT run_id FROM neoraptor.evidence_artifacts WHERE id = $1)",
            UnverifiableReason::TotalsExceedLimit,
        ),
    ];
    for (a, sql, expected) in cases {
        ctx.damage(a, sql).await;
        let before = (ctx.events(a).await, ctx.counters(a).await);
        let err = ctx.recover(a).await.unwrap_err();
        assert!(
            matches!(err, RecoverError::Unverifiable(reason) if reason == expected),
            "{sql}: {err}"
        );
        assert_eq!((ctx.events(a).await, ctx.counters(a).await), before);
    }
}

#[tokio::test]
async fn a_lost_recovery_commit_is_indeterminate_and_a_retry_is_safe() {
    let ctx = Ctx::new().await;
    let a = ctx.interrupted().await;
    let lossy = commit_acknowledgement_losing_pool(
        &ctx.env,
        neoraptor_db::roles::INGESTION,
        Phases::start(),
    )
    .await;
    let err = recover_capture(&lossy, a.run_id).await.unwrap_err();
    assert!(
        matches!(err, RecoverError::Storage(StorageError::Indeterminate(_))),
        "{err:?}"
    );
    assert_eq!(ctx.recover(a).await.expect("retry"), nothing());
    assert_eq!(ctx.events(a).await.len(), 2);
}

/// Takes the lock a capture step takes, so a recovery started now must wait.
async fn hold_capture_lock(pool: &PgPool, run_id: Uuid) -> sqlx::Transaction<'_, sqlx::Postgres> {
    let mut tx = pool.begin().await.expect("begin");
    sqlx::query("SELECT pg_advisory_xact_lock(5, hashtext($1::text))")
        .bind(run_id)
        .execute(&mut *tx)
        .await
        .expect("take the run capture lock");
    tx
}

#[tokio::test]
async fn a_chunk_in_flight_is_kept_and_a_later_one_refused() {
    let ctx = Ctx::new().await;
    let a = ctx.interrupted().await;
    let mut tx = hold_capture_lock(&ctx.env.migrator, a.run_id).await;
    sqlx::query(
        "INSERT INTO neoraptor.artifact_chunks \
         (run_id, artifact_id, chunk_number, chunk_bytes, byte_count, created_at) \
         VALUES ($1, $2, 2, 'de', 2, now())",
    )
    .bind(a.run_id)
    .bind(a.artifact_id)
    .execute(&mut *tx)
    .await
    .expect("chunk in flight");

    let pool = ctx.env.ingestion.clone();
    let recovery = tokio::spawn(async move { recover_capture(&pool, a.run_id).await });
    until_waiting(&ctx.env, 1, || recovery.is_finished()).await;
    assert!(!recovery.is_finished(), "recovery must wait for the chunk");
    tx.commit().await.expect("commit the chunk");
    recovery.await.expect("join").expect("recover");
    assert_eq!(ctx.counters(a).await, (0, 5));

    let err = ctx.append(a, 3, b"f").await.unwrap_err();
    assert!(matches!(err, CaptureError::AlreadyFinalized), "{err}");
}

#[tokio::test]
async fn closing_records_what_was_found_and_changes_no_counter() {
    let ctx = Ctx::new().await;
    let a = ctx.damaged().await;
    let (reserved, retained) = ctx.counters(a).await;
    ctx.close(a).await.expect("close");
    assert_eq!(ctx.counters(a).await, (reserved, retained));
    let expected = format!(
        r#"{{"reason":"chunks_disagree","reserved_bytes":{reserved},"retained_bytes":{retained},"artifact_reserved_bytes":{reserved},"artifact_retained_bytes":0,"artifact_ids":["{}"]}}"#,
        a.artifact_id
    );
    let kind = "capture_closed_unverified";
    assert!(ctx.payload_matches(a, kind, &expected).await);
}

#[tokio::test]
async fn a_recoverable_run_cannot_be_closed() {
    let ctx = Ctx::new().await;
    let a = ctx.interrupted().await;
    let err = ctx.close(a).await.unwrap_err();
    assert!(
        matches!(err, CloseCaptureError::CaptureRecoverable),
        "{err}"
    );
    ctx.set_counters(a, 0, 0).await;
    let err = ctx.close(a).await.unwrap_err();
    assert!(
        matches!(err, CloseCaptureError::CaptureRecoverable),
        "{err}"
    );
    assert!(ctx.events(a).await.is_empty());
}

#[tokio::test]
async fn closing_waits_for_the_worker_to_stop() {
    let ctx = Ctx::new().await;
    let a = ctx.staging().await;
    ctx.damage(
        a,
        "DELETE FROM neoraptor.artifact_chunks WHERE artifact_id = $1 AND chunk_number = 0",
    )
    .await;
    let err = ctx.close(a).await.unwrap_err();
    assert!(matches!(err, CloseCaptureError::WorkerMayRun), "{err}");
}

#[tokio::test]
async fn an_inactive_operator_cannot_close() {
    let ctx = Ctx::new().await;
    let a = ctx.damaged().await;
    sqlx::query("UPDATE neoraptor.operators SET active = false WHERE id = $1")
        .bind(ctx.operator_id)
        .execute(&ctx.env.migrator)
        .await
        .expect("deactivate");
    let err = ctx.close(a).await.unwrap_err();
    assert!(matches!(err, CloseCaptureError::OperatorNotActive), "{err}");
}

#[tokio::test]
async fn only_the_same_operator_can_repeat_a_closure() {
    let ctx = Ctx::new().await;
    let a = ctx.damaged().await;
    let lossy =
        commit_acknowledgement_losing_pool(&ctx.env, neoraptor_db::roles::CONTROL, Phases::start())
            .await;
    let request = CloseCapture {
        run_id: a.run_id,
        operator_id: ctx.operator_id,
    };
    let err = close_capture(&lossy, &request).await.unwrap_err();
    assert!(
        matches!(
            err,
            CloseCaptureError::Storage(StorageError::Indeterminate(_))
        ),
        "{err:?}"
    );
    ctx.close(a).await.expect("identical retry");
    assert_eq!(ctx.events(a).await, ["capture_closed_unverified"]);

    let other = seed_operator(&ctx.env).await;
    let err = ctx.close_as(a, other).await.unwrap_err();
    assert!(matches!(err, CloseCaptureError::AlreadyClosed), "{err}");
}

#[tokio::test]
async fn recovery_of_a_closed_run_records_only_unavailable() {
    let ctx = Ctx::new().await;
    let a = ctx.damaged().await;
    ctx.close(a).await.expect("close");
    let before = ctx.counters(a).await;
    let recovered = ctx.recover(a).await.expect("recover");
    assert_eq!(
        recovered,
        a.observed(ObservationAvailability::Unavailable(
            CaptureReasonCode::IntegrityFailure
        ))
    );
    assert_eq!(ctx.counters(a).await, before);
    assert_eq!(ctx.recover(a).await.expect("again"), nothing());
}
