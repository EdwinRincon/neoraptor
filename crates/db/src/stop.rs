//! The operator commands that end work: revoking a policy and aborting a run
//! (docs/m1-protocol.md, "Stopping work").
//!
//! Repeating either one succeeds, whoever asks: what the operator wants already
//! holds, and a stop command must not fail because somebody else was faster.

use crate::events::{NewEvent, append_next, recorded_by};
use crate::locks::{LockClass, lock};
use crate::replay::{LoadRun, LoadRunError, replay};
use crate::transaction::{begin_write, commit, lock_active_operator};
use neoraptor::replay::{ReplayError, RunFact};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

const RUN_ABORTED: &str = "run_aborted";

/// The stop holds and is durable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopped {
    /// This request recorded it.
    Now,
    /// It was recorded before, by this operator. Nothing was written.
    Already { by: Uuid },
}

/// Why an operator revokes a policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevocationReason {
    OperatorRequested,
    SecurityConcern,
}

impl RevocationReason {
    const fn code(self) -> &'static str {
        match self {
            Self::OperatorRequested => "operator_requested",
            Self::SecurityConcern => "security_concern",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RevokePolicy {
    pub run_id: Uuid,
    pub policy_revision_id: Uuid,
    /// Already authenticated by the caller.
    pub operator_id: Uuid,
    pub reason: RevocationReason,
}

#[derive(Debug)]
pub enum RevokeError {
    /// The operator is unknown or deactivated.
    OperatorNotActive,
    /// No such policy revision in this run.
    NotFound,
    /// The commit was not acknowledged; retry with the same request.
    Indeterminate(sqlx::Error),
    Database(sqlx::Error),
}

impl std::fmt::Display for RevokeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OperatorNotActive => f.write_str("operator is not active"),
            Self::NotFound => f.write_str("policy revision not found"),
            Self::Indeterminate(e) => write!(f, "commit outcome unknown: {e}"),
            Self::Database(e) => write!(f, "database error: {e}"),
        }
    }
}

impl std::error::Error for RevokeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Indeterminate(e) | Self::Database(e) => Some(e),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for RevokeError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct AbortRun {
    pub run_id: Uuid,
    /// Already authenticated by the caller.
    pub operator_id: Uuid,
}

#[derive(Debug)]
pub enum AbortError {
    /// The operator is unknown or deactivated.
    OperatorNotActive,
    NotFound,
    /// The run's attempt has no recorded outcome yet.
    OutcomeMissing,
    /// The run's attempt still holds the execution slot.
    SlotHeld,
    /// The run completed or needs reconciliation.
    AlreadyEnded,
    /// The run's state cannot be derived from its history.
    Unreadable(LoadRunError),
    /// The commit was not acknowledged; retry with the same request.
    Indeterminate(sqlx::Error),
    Database(sqlx::Error),
}

impl std::fmt::Display for AbortError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OperatorNotActive => f.write_str("operator is not active"),
            Self::NotFound => f.write_str("run not found"),
            Self::OutcomeMissing => f.write_str("the run's attempt has no outcome yet"),
            Self::SlotHeld => f.write_str("the run's attempt still holds the execution slot"),
            Self::AlreadyEnded => f.write_str("the run already ended"),
            Self::Unreadable(e) => write!(f, "the run's state is unreadable: {e}"),
            Self::Indeterminate(e) => write!(f, "commit outcome unknown: {e}"),
            Self::Database(e) => write!(f, "database error: {e}"),
        }
    }
}

impl std::error::Error for AbortError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Unreadable(e) => Some(e),
            Self::Indeterminate(e) | Self::Database(e) => Some(e),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for AbortError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

impl From<LoadRunError> for AbortError {
    fn from(error: LoadRunError) -> Self {
        match error {
            LoadRunError::Database(e) => Self::Database(e),
            other => Self::Unreadable(other),
        }
    }
}

/// Why replay would refuse the abort.
impl From<ReplayError> for AbortError {
    fn from(error: ReplayError) -> Self {
        match error {
            ReplayError::AbortedWithoutOutcome => Self::OutcomeMissing,
            ReplayError::InvalidTransition(_) => Self::AlreadyEnded,
            other => Self::Unreadable(LoadRunError::InvalidHistory(other)),
        }
    }
}

/// Withdraws a policy revision, so nothing can start under it. If a launch under it
/// was authorized and its worker is not confirmed stopped, the same commit asks the
/// broker to cancel it. Runs as the control role.
///
/// Success does not mean that a running worker has stopped.
pub async fn revoke_policy(pool: &PgPool, request: &RevokePolicy) -> Result<Stopped, RevokeError> {
    let run_id = request.run_id;
    let mut tx = begin_write(pool).await?;
    if !lock_active_operator(&mut tx, request.operator_id).await? {
        return Err(RevokeError::OperatorNotActive);
    }
    lock(&mut tx, LockClass::RunAuthorization, Some(run_id)).await?;
    lock(&mut tx, LockClass::RunAppend, Some(run_id)).await?;
    if !policy_exists(&mut tx, request).await? {
        return Err(RevokeError::NotFound);
    }
    if let Some(by) = revoked_by(&mut tx, request).await? {
        return Ok(Stopped::Already { by });
    }

    record_revocation(
        &mut tx,
        run_id,
        request.policy_revision_id,
        request.operator_id,
        request.reason.code(),
    )
    .await?;
    if let Some(attempt_id) = attempt_to_cancel(&mut tx, request).await? {
        let cancel = NewEvent {
            policy_revision_id: Some(request.policy_revision_id),
            attempt_id: Some(attempt_id),
            ..NewEvent::by_operator("cancellation_requested", request.operator_id, "{}".into())
        };
        append_next(&mut tx, run_id, &cancel).await?;
    }
    commit(tx, RevokeError::Database, RevokeError::Indeterminate).await?;
    Ok(Stopped::Now)
}

/// Ends a run for good. It stops no worker, so it is refused until the run's attempt
/// has an outcome and has left the execution slot. Reads the run's whole history.
/// Runs as the control role.
pub async fn abort_run(pool: &PgPool, request: &AbortRun) -> Result<Stopped, AbortError> {
    let run_id = request.run_id;
    let mut tx = begin_write(pool).await?;
    if !lock_active_operator(&mut tx, request.operator_id).await? {
        return Err(AbortError::OperatorNotActive);
    }
    lock(&mut tx, LockClass::RunAppend, Some(run_id)).await?;
    let run = find_run(&mut tx, run_id)
        .await?
        .ok_or(AbortError::NotFound)?;
    if let Some(by) = recorded_by(&mut tx, run_id, RUN_ABORTED).await? {
        return Ok(Stopped::Already { by });
    }

    replay(&mut tx, &run).await?.after(RunFact::Aborted)?;
    if holds_slot(&mut tx, run_id).await? {
        return Err(AbortError::SlotHeld);
    }
    let event = NewEvent::by_operator(RUN_ABORTED, request.operator_id, "{}".into());
    append_next(&mut tx, run_id, &event).await?;
    commit(tx, AbortError::Database, AbortError::Indeterminate).await?;
    Ok(Stopped::Now)
}

async fn policy_exists(
    conn: &mut PgConnection,
    request: &RevokePolicy,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM neoraptor.scope_policies WHERE run_id = $1 AND id = $2)",
    )
    .bind(request.run_id)
    .bind(request.policy_revision_id)
    .fetch_one(conn)
    .await
}

async fn revoked_by(
    conn: &mut PgConnection,
    request: &RevokePolicy,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT operator_id FROM neoraptor.policy_revocations \
         WHERE run_id = $1 AND policy_revision_id = $2",
    )
    .bind(request.run_id)
    .bind(request.policy_revision_id)
    .fetch_optional(conn)
    .await
}

/// Stores a revocation and its `policy_revoked` event. `reason` is a
/// `neoraptor.policy_revocation_reason` label. Hold the run authorization and append
/// locks.
pub(crate) async fn record_revocation(
    conn: &mut PgConnection,
    run_id: Uuid,
    policy_revision_id: Uuid,
    operator_id: Uuid,
    reason: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO neoraptor.policy_revocations \
         (id, run_id, policy_revision_id, operator_id, reason_code, revoked_at) \
         VALUES ($1, $2, $3, $4, $5::neoraptor.policy_revocation_reason, now())",
    )
    .bind(Uuid::now_v7())
    .bind(run_id)
    .bind(policy_revision_id)
    .bind(operator_id)
    .bind(reason)
    .execute(&mut *conn)
    .await?;
    let payload = format!(r#"{{"reason":"{reason}"}}"#);
    let event = NewEvent {
        policy_revision_id: Some(policy_revision_id),
        ..NewEvent::by_operator("policy_revoked", operator_id, payload)
    };
    append_next(conn, run_id, &event).await
}

/// The attempt launched under the policy whose worker may still run and whose
/// cancellation nobody requested. M1 allows one attempt per run.
async fn attempt_to_cancel(
    conn: &mut PgConnection,
    request: &RevokePolicy,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT a.id FROM neoraptor.execution_attempts a \
         JOIN neoraptor.approvals p ON p.run_id = a.run_id AND p.id = a.approval_id \
         JOIN neoraptor.run_events v ON v.run_id = a.run_id AND v.attempt_id = a.id \
         WHERE a.run_id = $1 AND p.policy_revision_id = $2 \
         GROUP BY a.id \
         HAVING bool_or(v.kind = 'launch_authorized') \
            AND NOT bool_or(v.kind IN ('worker_stopped', 'cancellation_requested'))",
    )
    .bind(request.run_id)
    .bind(request.policy_revision_id)
    .fetch_optional(conn)
    .await
}

async fn find_run(conn: &mut PgConnection, run_id: Uuid) -> Result<Option<LoadRun>, sqlx::Error> {
    let owner: Option<(Uuid, Uuid)> =
        sqlx::query_as("SELECT tenant_id, engagement_id FROM neoraptor.runs WHERE id = $1")
            .bind(run_id)
            .fetch_optional(conn)
            .await?;
    Ok(owner.map(|(tenant_id, engagement_id)| LoadRun {
        run_id,
        tenant_id,
        engagement_id,
    }))
}

async fn holds_slot(conn: &mut PgConnection, run_id: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM neoraptor.deployment_execution_slot s \
                        JOIN neoraptor.execution_attempts a ON a.id = s.active_attempt_id \
                        WHERE a.run_id = $1)",
    )
    .bind(run_id)
    .fetch_one(conn)
    .await
}
