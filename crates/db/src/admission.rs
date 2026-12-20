//! Admission and start idempotency (docs/m1-protocol.md).

use crate::authorization::authorize;
use crate::events::{NewEvent, current_revision, insert_event};
use crate::locks::{LockClass, lock, lock_operator_status};
use neoraptor::domain::{
    AdmissionOutcome, AdmissionRejection, AuthorizationDenial, CaptureBudget, ExecutionSlotState,
    RunEligibility, decide_admission,
};
use sqlx::{PgConnection, PgPool};
use std::time::SystemTime;
use uuid::Uuid;

/// Longest accepted idempotency key, in bytes.
pub const MAX_IDEMPOTENCY_KEY_BYTES: usize = 128;

#[derive(Debug, Clone, Copy)]
pub struct StartRequest<'a> {
    pub operator_id: Uuid,
    pub run_id: Uuid,
    pub request_id: Uuid,
    pub approval_id: Uuid,
    pub idempotency_key: &'a str,
}

/// The durable result of a start request. Not permission to execute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartResult {
    Accepted { attempt_id: Uuid },
    Busy,
    Rejected(AdmissionRejection),
}

#[derive(Debug)]
pub enum StartError {
    /// The key is empty or longer than [`MAX_IDEMPOTENCY_KEY_BYTES`].
    InvalidKey,
    /// The key was already used for a different run or request.
    KeyConflict,
    /// The operator is unknown or deactivated.
    OperatorNotActive,
    /// No such request or approval in this run.
    NotFound,
    Revoked,
    /// The approval's policy revision is not the run's highest revision.
    PolicySuperseded,
    Denied(AuthorizationDenial),
    /// Stored state is missing or unreadable.
    Inconsistent,
    /// The commit was not acknowledged; retry with the same key.
    Indeterminate(sqlx::Error),
    Database(sqlx::Error),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidKey => f.write_str("invalid idempotency key"),
            Self::KeyConflict => f.write_str("idempotency key used for a different request"),
            Self::OperatorNotActive => f.write_str("operator is not active"),
            Self::NotFound => f.write_str("request or approval not found"),
            Self::Revoked => f.write_str("policy is revoked"),
            Self::PolicySuperseded => f.write_str("policy revision is superseded"),
            Self::Denied(denial) => write!(f, "authorization denied: {denial:?}"),
            Self::Inconsistent => f.write_str("stored state is inconsistent"),
            Self::Indeterminate(e) => write!(f, "commit outcome unknown: {e}"),
            Self::Database(e) => write!(f, "database error: {e}"),
        }
    }
}

impl std::error::Error for StartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Indeterminate(e) | Self::Database(e) => Some(e),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for StartError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

/// Resolves `request` to one durable result in one transaction. The caller has
/// already authenticated `operator_id`; this checks that it is still active.
pub async fn start_run(
    pool: &PgPool,
    request: &StartRequest<'_>,
    evaluated_at: SystemTime,
) -> Result<StartResult, StartError> {
    if !(1..=MAX_IDEMPOTENCY_KEY_BYTES).contains(&request.idempotency_key.len()) {
        return Err(StartError::InvalidKey);
    }
    let mut tx = pool.begin().await?;
    lock_operator_status(&mut tx, request.operator_id).await?;
    require_active_operator(&mut tx, request.operator_id).await?;
    lock(&mut tx, LockClass::Slot, None).await?;
    if let Some(stored) = stored_result(&mut tx, request).await? {
        return Ok(stored);
    }

    lock(&mut tx, LockClass::RunAuthorization, Some(request.run_id)).await?;
    let policy_id = authorize(&mut tx, request, evaluated_at).await?;
    let budget = capture_budget(&mut tx, request.run_id).await?;

    lock(&mut tx, LockClass::RunAppend, Some(request.run_id)).await?;
    let eligibility = run_eligibility(&mut tx, request.run_id).await?;
    let slot = slot_state(&mut tx).await?;

    let result = match decide_admission(eligibility, slot, budget) {
        AdmissionOutcome::Accepted => {
            let attempt_id = reserve_attempt(&mut tx, request).await?;
            for kind in ["attempt_prepared", "dispatch_intent"] {
                record_event(&mut tx, request, policy_id, kind, Some(attempt_id)).await?;
            }
            StartResult::Accepted { attempt_id }
        }
        AdmissionOutcome::Busy => {
            record_event(&mut tx, request, policy_id, "start_busy", None).await?;
            StartResult::Busy
        }
        AdmissionOutcome::Rejected(reason) => StartResult::Rejected(reason),
    };
    store_result(&mut tx, request, result).await?;

    tx.commit().await.map_err(|e| match e {
        // The server answered, so the transaction did not commit.
        sqlx::Error::Database(_) => StartError::Database(e),
        _ => StartError::Indeterminate(e),
    })?;
    Ok(result)
}

/// Authentication proves who is calling; whether that operator may still act
/// is stored state, so it is read in the admission transaction.
async fn require_active_operator(
    conn: &mut PgConnection,
    operator_id: Uuid,
) -> Result<(), StartError> {
    let active: Option<bool> =
        sqlx::query_scalar("SELECT active FROM neoraptor.operators WHERE id = $1")
            .bind(operator_id)
            .fetch_optional(conn)
            .await?;
    match active {
        Some(true) => Ok(()),
        _ => Err(StartError::OperatorNotActive),
    }
}

async fn stored_result(
    conn: &mut PgConnection,
    request: &StartRequest<'_>,
) -> Result<Option<StartResult>, StartError> {
    let row: Option<(bool, String, Option<String>, Option<Uuid>)> = sqlx::query_as(
        "SELECT k.run_id = $3 AND k.request_id = $4 \
                    AND k.normalized_request_data = r.normalized_request_data, \
                k.outcome::text, k.rejection_code::text, k.attempt_id \
         FROM neoraptor.start_idempotency k \
         JOIN neoraptor.probe_requests r ON r.run_id = k.run_id AND r.id = k.request_id \
         WHERE k.operator_id = $1 AND k.operation = 'start' AND k.idempotency_key = $2",
    )
    .bind(request.operator_id)
    .bind(request.idempotency_key)
    .bind(request.run_id)
    .bind(request.request_id)
    .fetch_optional(conn)
    .await?;
    let Some((same_request, outcome, code, attempt_id)) = row else {
        return Ok(None);
    };
    if !same_request {
        return Err(StartError::KeyConflict);
    }
    let result = match (outcome.as_str(), code.as_deref(), attempt_id) {
        ("accepted", None, Some(attempt_id)) => StartResult::Accepted { attempt_id },
        ("busy", None, None) => StartResult::Busy,
        ("rejected", Some("run_not_eligible"), None) => {
            StartResult::Rejected(AdmissionRejection::RunNotEligible)
        }
        ("rejected", Some("capture_budget_exhausted"), None) => {
            StartResult::Rejected(AdmissionRejection::CaptureBudgetExhausted)
        }
        _ => return Err(StartError::Inconsistent),
    };
    Ok(Some(result))
}

async fn capture_budget(
    conn: &mut PgConnection,
    run_id: Uuid,
) -> Result<CaptureBudget, StartError> {
    let available: bool = sqlx::query_scalar(
        "SELECT reserved_bytes + retained_bytes < capture_limit \
         FROM neoraptor.run_capture_accounting WHERE run_id = $1",
    )
    .bind(run_id)
    .fetch_optional(conn)
    .await?
    .ok_or(StartError::Inconsistent)?;
    Ok(if available {
        CaptureBudget::Available
    } else {
        CaptureBudget::Exhausted
    })
}

/// A run is eligible while it is `Created` (not aborted) and has no attempt.
async fn run_eligibility(
    conn: &mut PgConnection,
    run_id: Uuid,
) -> Result<RunEligibility, StartError> {
    let eligible: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM neoraptor.execution_attempts WHERE run_id = $1) \
            AND NOT EXISTS (SELECT 1 FROM neoraptor.run_events \
                            WHERE run_id = $1 AND kind = 'run_aborted')",
    )
    .bind(run_id)
    .fetch_one(conn)
    .await?;
    Ok(if eligible {
        RunEligibility::Eligible
    } else {
        RunEligibility::NotEligible
    })
}

async fn slot_state(conn: &mut PgConnection) -> Result<ExecutionSlotState, StartError> {
    let row: (String, bool) = sqlx::query_as(
        "SELECT state::text, active_attempt_id IS NULL \
         FROM neoraptor.deployment_execution_slot WHERE slot_id = 1",
    )
    .fetch_optional(conn)
    .await?
    .ok_or(StartError::Inconsistent)?;
    match (row.0.as_str(), row.1) {
        ("enabled", true) => Ok(ExecutionSlotState::Free),
        ("enabled", false) => Ok(ExecutionSlotState::Occupied),
        ("recovery_disabled", _) => Ok(ExecutionSlotState::RecoveryDisabled),
        _ => Err(StartError::Inconsistent),
    }
}

/// Creates the attempt and its reserved claim, and occupies the slot.
async fn reserve_attempt(
    conn: &mut PgConnection,
    request: &StartRequest<'_>,
) -> Result<Uuid, StartError> {
    let attempt_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO neoraptor.execution_attempts \
         (id, run_id, request_id, approval_id, attempt_number, created_by, created_at) \
         VALUES ($1, $2, $3, $4, 1, $5, now())",
    )
    .bind(attempt_id)
    .bind(request.run_id)
    .bind(request.request_id)
    .bind(request.approval_id)
    .bind(request.operator_id)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO neoraptor.execution_claims \
         (attempt_id, launch_progress, worker_presence, cancellation_status, outcome_knowledge, \
          worker_identity, reserved_at, updated_at) \
         VALUES ($1, 'reserved', 'not_created', 'not_requested', 'not_established', $2, now(), now())",
    )
    .bind(attempt_id)
    .bind(Uuid::now_v7())
    .execute(&mut *conn)
    .await?;
    let occupied = sqlx::query(
        "UPDATE neoraptor.deployment_execution_slot \
         SET active_attempt_id = $1, updated_at = now() \
         WHERE slot_id = 1 AND state = 'enabled' AND active_attempt_id IS NULL",
    )
    .bind(attempt_id)
    .execute(conn)
    .await?;
    if occupied.rows_affected() != 1 {
        return Err(StartError::Inconsistent);
    }
    Ok(attempt_id)
}

/// Appends one control-service event. Hold the run append lock.
async fn record_event(
    conn: &mut PgConnection,
    request: &StartRequest<'_>,
    policy_id: Uuid,
    kind: &str,
    attempt_id: Option<Uuid>,
) -> Result<(), StartError> {
    let sequence = current_revision(conn, request.run_id).await? + 1;
    let event = NewEvent {
        id: Uuid::now_v7(),
        kind: kind.into(),
        schema_version: 1,
        actor: "control_service".into(),
        actor_operator_id: None,
        actor_reference: "control_service".into(),
        request_id: Some(request.request_id),
        policy_revision_id: Some(policy_id),
        attempt_id,
        payload: "{}".into(),
    };
    insert_event(conn, request.run_id, sequence, &event).await?;
    Ok(())
}

async fn store_result(
    conn: &mut PgConnection,
    request: &StartRequest<'_>,
    result: StartResult,
) -> Result<(), StartError> {
    let (outcome, code, approval_id, attempt_id) = match result {
        StartResult::Accepted { attempt_id } => (
            "accepted",
            None,
            Some(request.approval_id),
            Some(attempt_id),
        ),
        StartResult::Busy => ("busy", None, None, None),
        StartResult::Rejected(AdmissionRejection::RunNotEligible) => {
            ("rejected", Some("run_not_eligible"), None, None)
        }
        StartResult::Rejected(AdmissionRejection::CaptureBudgetExhausted) => {
            ("rejected", Some("capture_budget_exhausted"), None, None)
        }
    };
    sqlx::query(
        "INSERT INTO neoraptor.start_idempotency \
         (id, operator_id, idempotency_key, normalized_request_data, outcome, rejection_code, \
          run_id, request_id, approval_id, attempt_id, created_at) \
         SELECT $1, $2, $3, normalized_request_data, $4::neoraptor.idempotency_outcome, \
                $5::neoraptor.idempotency_rejection_code, run_id, id, $8, $9, now() \
         FROM neoraptor.probe_requests WHERE run_id = $6 AND id = $7",
    )
    .bind(Uuid::now_v7())
    .bind(request.operator_id)
    .bind(request.idempotency_key)
    .bind(outcome)
    .bind(code)
    .bind(request.run_id)
    .bind(request.request_id)
    .bind(approval_id)
    .bind(attempt_id)
    .execute(conn)
    .await?;
    Ok(())
}
