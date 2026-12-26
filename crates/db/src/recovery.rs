//! Recovering a run's capture after an interruption, and closing one that
//! cannot be verified (docs/m1-protocol.md, "Recovery and capture accounting").
//!
//! Both operations judge the stored evidence with the same check, so an operator
//! can never close a capture that recovery could still settle.

use crate::events::{EventKind, NewEvent, append_next, recorded_by};
use crate::evidence::{
    CaptureError, Completeness, capture_closed, finalize_staging, load_artifact,
    observe_unavailable,
};
use crate::locks::{RunCaptureLock, lock_run_append, lock_run_capture};
use crate::payload::Payload;
use crate::storage::{StorageError, storage_variant};
use crate::transaction::{begin_write, commit, lock_active_operator};
use neoraptor::domain::{CaptureReasonCode, ObservationAvailability};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

/// What one recovery wrote. Empty when the run was already settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recovered {
    pub observations: Vec<RecordedObservation>,
    /// The run's counters disagreed with its artifacts and were replaced.
    pub counters_corrected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordedObservation {
    pub attempt_id: Uuid,
    pub availability: ObservationAvailability,
}

/// Why stored evidence cannot be trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnverifiableReason {
    /// An artifact's chunks are missing or do not add up to its retained bytes.
    ChunksDisagree,
    /// A finalized artifact's bytes no longer match its digest.
    DigestMismatch,
    /// The artifacts together exceed the run's capture limit.
    TotalsExceedLimit,
}

impl UnverifiableReason {
    const fn code(self) -> &'static str {
        match self {
            Self::ChunksDisagree => "chunks_disagree",
            Self::DigestMismatch => "digest_mismatch",
            Self::TotalsExceedLimit => "totals_exceed_limit",
        }
    }
}

#[derive(Debug)]
pub enum RecoverError {
    NotFound,
    /// The broker has not recorded that every launched worker stopped.
    WorkerMayRun,
    /// Nothing was written. An operator may close the run's capture.
    Unverifiable(UnverifiableReason),
    /// Stored state is missing or unreadable. Names what.
    Inconsistent(&'static str),
    Storage(StorageError),
}

impl std::fmt::Display for RecoverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("run not found"),
            Self::WorkerMayRun => f.write_str("a worker of the run may still be running"),
            Self::Unverifiable(reason) => write!(f, "evidence is unverifiable: {}", reason.code()),
            Self::Inconsistent(what) => write!(f, "stored state is inconsistent: {what}"),
            Self::Storage(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for RecoverError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(e) => std::error::Error::source(e),
            _ => None,
        }
    }
}

storage_variant!(RecoverError);

/// The evidence was verified first, so a refused capture step means the stored
/// state is not what was read.
impl From<CaptureError> for RecoverError {
    fn from(error: CaptureError) -> Self {
        match error {
            CaptureError::Storage(e) => Self::Storage(e),
            CaptureError::Inconsistent(what) => Self::Inconsistent(what),
            _ => Self::Inconsistent("evidence that changed after it was verified"),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CloseCapture {
    pub run_id: Uuid,
    /// Already authenticated by the caller.
    pub operator_id: Uuid,
}

#[derive(Debug)]
pub enum CloseCaptureError {
    /// The operator is unknown or deactivated.
    OperatorNotActive,
    NotFound,
    /// The broker has not recorded that every launched worker stopped.
    WorkerMayRun,
    /// The evidence verifies, so run recovery instead.
    CaptureRecoverable,
    /// Another operator closed it.
    AlreadyClosed,
    Storage(StorageError),
}

impl std::fmt::Display for CloseCaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OperatorNotActive => f.write_str("operator is not active"),
            Self::NotFound => f.write_str("run not found"),
            Self::WorkerMayRun => f.write_str("a worker of the run may still be running"),
            Self::CaptureRecoverable => f.write_str("the run's capture can be recovered"),
            Self::AlreadyClosed => f.write_str("another operator closed the run's capture"),
            Self::Storage(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for CloseCaptureError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(e) => std::error::Error::source(e),
            _ => None,
        }
    }
}

storage_variant!(CloseCaptureError);

/// Gives every launched attempt an observation and makes the run's counters match
/// its verified artifacts, all or nothing. Runs as the ingestion role.
///
/// Call it when ingestion starts, before it accepts output: it ends any capture
/// still in progress as incomplete. Reads every byte the run retains.
pub async fn recover_capture(pool: &PgPool, run_id: Uuid) -> Result<Recovered, RecoverError> {
    let mut tx = begin_write(pool).await?;
    let capture = lock_run_capture(&mut tx, run_id).await?;
    if !run_exists(&mut tx, run_id).await? {
        return Err(RecoverError::NotFound);
    }
    let attempts = load_attempts(&mut tx, run_id).await?;
    if attempts.iter().any(Attempt::worker_may_run) {
        return Err(RecoverError::WorkerMayRun);
    }

    let closed = capture_closed(&mut tx, run_id).await?;
    let counters_corrected = !closed && settle_counters(&mut tx, &capture).await?;
    let mut observations = Vec::new();
    for attempt in attempts.iter().filter(|a| a.launched && !a.observed) {
        let availability = observe(&mut tx, &capture, attempt, closed).await?;
        observations.push(RecordedObservation {
            attempt_id: attempt.id,
            availability,
        });
    }
    if counters_corrected || !observations.is_empty() {
        commit(tx).await?;
    }
    Ok(Recovered {
        observations,
        counters_corrected,
    })
}

/// Stops the run from capturing anything more, because its evidence cannot be
/// verified. Changes no counter and no evidence. An identical retry writes
/// nothing. Runs as the control role. Reads every byte the run retains.
pub async fn close_capture(pool: &PgPool, request: &CloseCapture) -> Result<(), CloseCaptureError> {
    let run_id = request.run_id;
    let mut tx = begin_write(pool).await?;
    if !lock_active_operator(&mut tx, request.operator_id).await? {
        return Err(CloseCaptureError::OperatorNotActive);
    }
    let capture = lock_run_capture(&mut tx, run_id).await?;
    // Before the attempts are read, so none can be launched meanwhile.
    let append = lock_run_append(&mut tx, run_id).await?;
    if !run_exists(&mut tx, run_id).await? {
        return Err(CloseCaptureError::NotFound);
    }
    match recorded_by(&mut tx, &append, EventKind::CaptureClosedUnverified).await? {
        Some(operator_id) if operator_id == request.operator_id => return Ok(()),
        Some(_) => return Err(CloseCaptureError::AlreadyClosed),
        None => {}
    }
    let attempts = load_attempts(&mut tx, run_id).await?;
    if attempts.iter().any(Attempt::worker_may_run) {
        return Err(CloseCaptureError::WorkerMayRun);
    }
    let evidence = Evidence::load(&mut tx, &capture).await?;
    let Some(problem) = evidence.problem() else {
        return Err(CloseCaptureError::CaptureRecoverable);
    };

    let payload = closure_payload(&evidence, &problem);
    let event = NewEvent::by_operator(
        EventKind::CaptureClosedUnverified,
        request.operator_id,
        payload,
    );
    append_next(&mut tx, &append, &event).await?;
    commit(tx).await?;
    Ok(())
}

async fn run_exists(conn: &mut PgConnection, run_id: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM neoraptor.runs WHERE id = $1)")
        .bind(run_id)
        .fetch_one(conn)
        .await
}

#[derive(sqlx::FromRow)]
struct Attempt {
    id: Uuid,
    request_id: Uuid,
    artifact_id: Option<Uuid>,
    launched: bool,
    stopped: bool,
    observed: bool,
}

impl Attempt {
    const fn worker_may_run(&self) -> bool {
        self.launched && !self.stopped
    }
}

async fn load_attempts(conn: &mut PgConnection, run_id: Uuid) -> Result<Vec<Attempt>, sqlx::Error> {
    sqlx::query_as(
        "SELECT a.id, a.request_id, e.id AS artifact_id, \
                EXISTS (SELECT 1 FROM neoraptor.run_events v \
                        WHERE v.run_id = a.run_id AND v.attempt_id = a.id \
                          AND v.kind = 'launch_authorized') AS launched, \
                EXISTS (SELECT 1 FROM neoraptor.run_events v \
                        WHERE v.run_id = a.run_id AND v.attempt_id = a.id \
                          AND v.kind = 'worker_stopped') AS stopped, \
                EXISTS (SELECT 1 FROM neoraptor.attempt_observations o \
                        WHERE o.run_id = a.run_id AND o.attempt_id = a.id) AS observed \
         FROM neoraptor.execution_attempts a \
         LEFT JOIN neoraptor.evidence_artifacts e \
           ON e.run_id = a.run_id AND e.attempt_id = a.id \
         WHERE a.run_id = $1 ORDER BY a.id",
    )
    .bind(run_id)
    .fetch_all(conn)
    .await
}

/// Records the observation of a launched attempt that has none.
async fn observe(
    tx: &mut Transaction<'_, Postgres>,
    lock: &RunCaptureLock,
    attempt: &Attempt,
    closed: bool,
) -> Result<ObservationAvailability, RecoverError> {
    let reason = if closed {
        CaptureReasonCode::IntegrityFailure
    } else {
        CaptureReasonCode::RecoveryInterrupted
    };
    if let (Some(artifact_id), false) = (attempt.artifact_id, closed) {
        let artifact = load_artifact(tx, lock, artifact_id).await?;
        finalize_staging(tx, lock, &artifact, Completeness::Incomplete(reason)).await?;
        return Ok(ObservationAvailability::Incomplete(reason));
    }
    observe_unavailable(tx, lock, attempt.id, attempt.request_id, reason).await?;
    Ok(ObservationAvailability::Unavailable(reason))
}

/// Verifies the run's evidence and replaces its counters if they disagree.
/// Returns whether they did.
async fn settle_counters(
    tx: &mut Transaction<'_, Postgres>,
    lock: &RunCaptureLock,
) -> Result<bool, RecoverError> {
    // Artifact rows come before the run append lock in the lock order.
    sqlx::query(
        "SELECT id FROM neoraptor.evidence_artifacts WHERE run_id = $1 \
         ORDER BY id FOR NO KEY UPDATE",
    )
    .bind(lock.run_id())
    .execute(&mut **tx)
    .await?;
    let evidence = Evidence::load(tx, lock).await?;
    if let Some(problem) = evidence.problem() {
        return Err(RecoverError::Unverifiable(problem.reason));
    }
    let totals = evidence.totals();
    if totals == evidence.counters {
        return Ok(false);
    }

    sqlx::query(
        "UPDATE neoraptor.run_capture_accounting \
         SET reserved_bytes = $2, retained_bytes = $3, updated_at = now() WHERE run_id = $1",
    )
    .bind(lock.run_id())
    .bind(totals.reserved)
    .bind(totals.retained)
    .execute(&mut **tx)
    .await?;
    let payload = Payload::new()
        .integer("prior_reserved_bytes", evidence.counters.reserved)
        .integer("prior_retained_bytes", evidence.counters.retained)
        .integer("reserved_bytes", totals.reserved)
        .integer("retained_bytes", totals.retained)
        .ids("artifact_ids", &evidence.artifact_ids());
    let append = lock_run_append(tx, lock.run_id()).await?;
    let event = NewEvent::by_ingestion(EventKind::AccountingReconciliationRecorded, payload);
    append_next(tx, &append, &event).await?;
    Ok(true)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Counters {
    reserved: i64,
    retained: i64,
}

/// A run's counters, and its artifacts checked against their stored chunks.
struct Evidence {
    capture_limit: i64,
    counters: Counters,
    artifacts: Vec<CheckedArtifact>,
}

#[derive(sqlx::FromRow)]
struct CheckedArtifact {
    id: Uuid,
    finalized: bool,
    reserved_bytes: i64,
    retained_bytes: i64,
    chunks_agree: bool,
    digest_agrees: bool,
}

struct Problem {
    reason: UnverifiableReason,
    artifact_ids: Vec<Uuid>,
}

impl Evidence {
    async fn load(conn: &mut PgConnection, lock: &RunCaptureLock) -> Result<Self, sqlx::Error> {
        let (capture_limit, reserved, retained) = sqlx::query_as(
            "SELECT capture_limit, reserved_bytes, retained_bytes \
             FROM neoraptor.run_capture_accounting WHERE run_id = $1",
        )
        .bind(lock.run_id())
        .fetch_one(&mut *conn)
        .await?;
        // A staging artifact has no digest yet.
        let artifacts = sqlx::query_as(
            "SELECT a.id, a.lifecycle = 'finalized' AS finalized, \
                    a.reserved_bytes, a.retained_bytes, \
                    c.total = a.retained_bytes AND c.without_gaps AS chunks_agree, \
                    a.lifecycle = 'staging' OR a.retained_digest IS NOT DISTINCT FROM c.digest \
                      AS digest_agrees \
             FROM neoraptor.evidence_artifacts a \
             CROSS JOIN LATERAL ( \
               SELECT coalesce(sum(byte_count), 0) AS total, \
                      count(*) = coalesce(max(chunk_number) + 1, 0) AS without_gaps, \
                      'sha256:' || encode(sha256(coalesce( \
                        string_agg(chunk_bytes, ''::bytea ORDER BY chunk_number), \
                        ''::bytea)), 'hex') AS digest \
               FROM neoraptor.artifact_chunks \
               WHERE run_id = a.run_id AND artifact_id = a.id \
             ) c \
             WHERE a.run_id = $1 ORDER BY a.id",
        )
        .bind(lock.run_id())
        .fetch_all(conn)
        .await?;
        Ok(Self {
            capture_limit,
            counters: Counters { reserved, retained },
            artifacts,
        })
    }

    fn artifact_ids(&self) -> Vec<Uuid> {
        self.artifacts.iter().map(|a| a.id).collect()
    }

    /// The counters the artifacts call for. Saturates, so damaged values end over
    /// the limit instead of wrapping.
    fn totals(&self) -> Counters {
        let sum = |finalized: bool, bytes: fn(&CheckedArtifact) -> i64| {
            self.artifacts
                .iter()
                .filter(|a| a.finalized == finalized)
                .fold(0_i64, |total, a| total.saturating_add(bytes(a)))
        };
        Counters {
            reserved: sum(false, |a| a.reserved_bytes),
            retained: sum(true, |a| a.retained_bytes),
        }
    }

    /// Wrong counters alone are not a problem: verified artifacts correct them.
    fn problem(&self) -> Option<Problem> {
        let failing = |agrees: fn(&CheckedArtifact) -> bool| -> Vec<Uuid> {
            self.artifacts
                .iter()
                .filter(|a| !agrees(a))
                .map(|a| a.id)
                .collect()
        };
        let totals = self.totals();
        let (reason, artifact_ids) = if self.artifacts.iter().any(|a| !a.chunks_agree) {
            (
                UnverifiableReason::ChunksDisagree,
                failing(|a| a.chunks_agree),
            )
        } else if self.artifacts.iter().any(|a| !a.digest_agrees) {
            (
                UnverifiableReason::DigestMismatch,
                failing(|a| a.digest_agrees),
            )
        } else if totals.reserved.saturating_add(totals.retained) > self.capture_limit {
            (UnverifiableReason::TotalsExceedLimit, self.artifact_ids())
        } else {
            return None;
        };
        Some(Problem {
            reason,
            artifact_ids,
        })
    }
}

fn closure_payload(evidence: &Evidence, problem: &Problem) -> Payload {
    let totals = evidence.totals();
    Payload::new()
        .text("reason", problem.reason.code())
        .integer("reserved_bytes", evidence.counters.reserved)
        .integer("retained_bytes", evidence.counters.retained)
        .integer("artifact_reserved_bytes", totals.reserved)
        .integer("artifact_retained_bytes", totals.retained)
        .ids("artifact_ids", &problem.artifact_ids)
}
