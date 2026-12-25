//! Recovering a run's capture after an interruption, and closing one that
//! cannot be verified (docs/m1-protocol.md, "Recovery and capture accounting").
//!
//! Both operations judge the stored evidence with the same check, so an operator
//! can never close a capture that recovery could still settle.

use crate::events::{NewEvent, current_revision, insert_event};
use crate::evidence::{
    CaptureError, Completeness, FinalizeCapture, capture_closed, commit, finalize_staging,
    load_artifact, observe_unavailable,
};
use crate::locks::{LockClass, lock};
use crate::transaction::{commit_was_refused, lock_active_operator};
use neoraptor::domain::{CaptureReasonCode, ObservationAvailability};
use sqlx::{PgConnection, PgPool};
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
    /// Stored state is missing or unreadable.
    Inconsistent,
    /// The commit was not acknowledged; retry with the same run.
    Indeterminate(sqlx::Error),
    Database(sqlx::Error),
}

impl std::fmt::Display for RecoverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("run not found"),
            Self::WorkerMayRun => f.write_str("a worker of the run may still be running"),
            Self::Unverifiable(reason) => write!(f, "evidence is unverifiable: {}", reason.code()),
            Self::Inconsistent => f.write_str("stored state is inconsistent"),
            Self::Indeterminate(e) => write!(f, "commit outcome unknown: {e}"),
            Self::Database(e) => write!(f, "database error: {e}"),
        }
    }
}

impl std::error::Error for RecoverError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Indeterminate(e) | Self::Database(e) => Some(e),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for RecoverError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

/// The evidence was verified first, so a refused capture step means the stored
/// state is not what was read.
impl From<CaptureError> for RecoverError {
    fn from(error: CaptureError) -> Self {
        match error {
            CaptureError::Database(e) => Self::Database(e),
            CaptureError::Indeterminate(e) => Self::Indeterminate(e),
            _ => Self::Inconsistent,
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
    /// The commit was not acknowledged; retry with the same request.
    Indeterminate(sqlx::Error),
    Database(sqlx::Error),
}

impl std::fmt::Display for CloseCaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OperatorNotActive => f.write_str("operator is not active"),
            Self::NotFound => f.write_str("run not found"),
            Self::WorkerMayRun => f.write_str("a worker of the run may still be running"),
            Self::CaptureRecoverable => f.write_str("the run's capture can be recovered"),
            Self::AlreadyClosed => f.write_str("another operator closed the run's capture"),
            Self::Indeterminate(e) => write!(f, "commit outcome unknown: {e}"),
            Self::Database(e) => write!(f, "database error: {e}"),
        }
    }
}

impl std::error::Error for CloseCaptureError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Indeterminate(e) | Self::Database(e) => Some(e),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for CloseCaptureError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

/// Gives every launched attempt an observation and makes the run's counters match
/// its verified artifacts, all or nothing. Runs as the ingestion role.
///
/// Call it when ingestion starts, before it accepts output: it ends any capture
/// still in progress as incomplete. Reads every byte the run retains.
pub async fn recover_capture(pool: &PgPool, run_id: Uuid) -> Result<Recovered, RecoverError> {
    let mut tx = pool.begin().await?;
    lock(&mut tx, LockClass::RunCapture, Some(run_id)).await?;
    if !run_exists(&mut tx, run_id).await? {
        return Err(RecoverError::NotFound);
    }
    let attempts = load_attempts(&mut tx, run_id).await?;
    if attempts.iter().any(Attempt::worker_may_run) {
        return Err(RecoverError::WorkerMayRun);
    }

    let closed = capture_closed(&mut tx, run_id).await?;
    let counters_corrected = !closed && settle_counters(&mut tx, run_id).await?;
    let mut observations = Vec::new();
    for attempt in attempts.iter().filter(|a| a.launched && !a.observed) {
        let availability = observe(&mut tx, run_id, attempt, closed).await?;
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
    let mut tx = pool.begin().await?;
    if !lock_active_operator(&mut tx, request.operator_id).await? {
        return Err(CloseCaptureError::OperatorNotActive);
    }
    lock(&mut tx, LockClass::RunCapture, Some(run_id)).await?;
    // Before the attempts are read, so none can be launched meanwhile.
    lock(&mut tx, LockClass::RunAppend, Some(run_id)).await?;
    if !run_exists(&mut tx, run_id).await? {
        return Err(CloseCaptureError::NotFound);
    }
    match closed_by(&mut tx, run_id).await? {
        Some(operator_id) if operator_id == request.operator_id => return Ok(()),
        Some(_) => return Err(CloseCaptureError::AlreadyClosed),
        None => {}
    }
    let attempts = load_attempts(&mut tx, run_id).await?;
    if attempts.iter().any(Attempt::worker_may_run) {
        return Err(CloseCaptureError::WorkerMayRun);
    }
    let evidence = Evidence::load(&mut tx, run_id).await?;
    let Some(problem) = evidence.problem() else {
        return Err(CloseCaptureError::CaptureRecoverable);
    };

    let event = NewEvent {
        id: Uuid::now_v7(),
        kind: "capture_closed_unverified".into(),
        schema_version: 1,
        actor: "operator".into(),
        actor_operator_id: Some(request.operator_id),
        actor_reference: "control".into(),
        request_id: None,
        policy_revision_id: None,
        attempt_id: None,
        payload: closure_payload(&evidence, &problem),
    };
    let sequence = current_revision(&mut tx, run_id).await? + 1;
    insert_event(&mut tx, run_id, sequence, &event).await?;
    tx.commit().await.map_err(|e| {
        if commit_was_refused(&e) {
            CloseCaptureError::Database(e)
        } else {
            CloseCaptureError::Indeterminate(e)
        }
    })
}

async fn run_exists(conn: &mut PgConnection, run_id: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM neoraptor.runs WHERE id = $1)")
        .bind(run_id)
        .fetch_one(conn)
        .await
}

/// The operator who closed the run's capture, if it is closed.
async fn closed_by(conn: &mut PgConnection, run_id: Uuid) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT actor_operator_id FROM neoraptor.run_events \
         WHERE run_id = $1 AND kind = 'capture_closed_unverified'",
    )
    .bind(run_id)
    .fetch_optional(conn)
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
    conn: &mut PgConnection,
    run_id: Uuid,
    attempt: &Attempt,
    closed: bool,
) -> Result<ObservationAvailability, RecoverError> {
    let reason = if closed {
        CaptureReasonCode::IntegrityFailure
    } else {
        CaptureReasonCode::RecoveryInterrupted
    };
    if let (Some(artifact_id), false) = (attempt.artifact_id, closed) {
        let request = FinalizeCapture {
            run_id,
            artifact_id,
            completeness: Completeness::Incomplete(reason),
        };
        let artifact = load_artifact(conn, run_id, artifact_id).await?;
        finalize_staging(conn, &request, &artifact).await?;
        return Ok(ObservationAvailability::Incomplete(reason));
    }
    observe_unavailable(conn, run_id, attempt.id, attempt.request_id, reason).await?;
    Ok(ObservationAvailability::Unavailable(reason))
}

/// Verifies the run's evidence and replaces its counters if they disagree.
/// Returns whether they did. Hold the run capture lock.
async fn settle_counters(conn: &mut PgConnection, run_id: Uuid) -> Result<bool, RecoverError> {
    // Artifact rows come before the run append lock in the lock order.
    sqlx::query(
        "SELECT id FROM neoraptor.evidence_artifacts WHERE run_id = $1 \
         ORDER BY id FOR NO KEY UPDATE",
    )
    .bind(run_id)
    .execute(&mut *conn)
    .await?;
    let evidence = Evidence::load(conn, run_id).await?;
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
    .bind(run_id)
    .bind(totals.reserved)
    .bind(totals.retained)
    .execute(&mut *conn)
    .await?;
    lock(conn, LockClass::RunAppend, Some(run_id)).await?;
    let event = NewEvent {
        id: Uuid::now_v7(),
        kind: "accounting_reconciliation_recorded".into(),
        schema_version: 1,
        actor: "worker_report".into(),
        actor_operator_id: None,
        actor_reference: "ingestion".into(),
        request_id: None,
        policy_revision_id: None,
        attempt_id: None,
        payload: format!(
            r#"{{"prior_reserved_bytes":{},"prior_retained_bytes":{},"reserved_bytes":{},"retained_bytes":{},"artifact_ids":{}}}"#,
            evidence.counters.reserved,
            evidence.counters.retained,
            totals.reserved,
            totals.retained,
            json_ids(&evidence.artifact_ids()),
        ),
    };
    let sequence = current_revision(conn, run_id).await? + 1;
    insert_event(conn, run_id, sequence, &event).await?;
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
    /// Hold the run capture lock.
    async fn load(conn: &mut PgConnection, run_id: Uuid) -> Result<Self, sqlx::Error> {
        let (capture_limit, reserved, retained) = sqlx::query_as(
            "SELECT capture_limit, reserved_bytes, retained_bytes \
             FROM neoraptor.run_capture_accounting WHERE run_id = $1",
        )
        .bind(run_id)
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
        .bind(run_id)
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

/// Every value is a fixed code, a UUID, or an integer, so none needs escaping.
fn closure_payload(evidence: &Evidence, problem: &Problem) -> String {
    let totals = evidence.totals();
    format!(
        r#"{{"reason":"{}","reserved_bytes":{},"retained_bytes":{},"artifact_reserved_bytes":{},"artifact_retained_bytes":{},"artifact_ids":{}}}"#,
        problem.reason.code(),
        evidence.counters.reserved,
        evidence.counters.retained,
        totals.reserved,
        totals.retained,
        json_ids(&problem.artifact_ids),
    )
}

fn json_ids(ids: &[Uuid]) -> String {
    let quoted: Vec<String> = ids.iter().map(|id| format!(r#""{id}""#)).collect();
    format!("[{}]", quoted.join(","))
}
