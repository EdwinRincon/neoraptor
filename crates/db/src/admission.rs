//! Admission and start idempotency (docs/m1-protocol.md).

use crate::authorization::{Denial, Evaluation, StartIdentity, authorize};
use crate::events::{EventKind, NewEvent, append_next};
use crate::locks::{RunAppendLock, lock_run_append, lock_run_authorization, lock_slot};
use crate::payload::Payload;
use crate::runs::run_eligibility;
use crate::storage::{StorageError, storage_variant};
use crate::transaction::{begin_write, commit, lock_active_operator};
use neoraptor::capture::CaptureAccounting;
use neoraptor::domain::{
    AdmissionOutcome, AdmissionRejection, AuthorizationDenial, CaptureBudget, ExecutionSlotState,
    decide_admission,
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
    /// A newer configuration of the approved fixture exists.
    FixtureConfigSuperseded,
    /// A newer execution configuration exists.
    ExecutionConfigSuperseded,
    Denied(AuthorizationDenial),
    /// Stored state is missing or unreadable. Names what.
    Inconsistent(&'static str),
    Storage(StorageError),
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
            Self::FixtureConfigSuperseded => {
                f.write_str("fixture configuration revision is superseded")
            }
            Self::ExecutionConfigSuperseded => {
                f.write_str("execution configuration revision is superseded")
            }
            Self::Denied(denial) => write!(f, "authorization denied: {denial:?}"),
            Self::Inconsistent(what) => write!(f, "stored state is inconsistent: {what}"),
            Self::Storage(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for StartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(e) => std::error::Error::source(e),
            _ => None,
        }
    }
}

storage_variant!(StartError);

/// Resolves `request` to one durable result in one transaction. The caller has
/// already authenticated `operator_id`; this checks that it is still active.
///
/// A policy denial is an error that consumes no key; it is recorded before it
/// is returned (docs/adr/ADR-024-recorded-authorization-decisions.md).
pub async fn start_run(
    pool: &PgPool,
    request: &StartRequest<'_>,
    clock: fn() -> SystemTime,
) -> Result<StartResult, StartError> {
    if !(1..=MAX_IDEMPOTENCY_KEY_BYTES).contains(&request.idempotency_key.len()) {
        return Err(StartError::InvalidKey);
    }
    let mut tx = begin_write(pool).await?;
    if !lock_active_operator(&mut tx, request.operator_id).await? {
        return Err(StartError::OperatorNotActive);
    }
    lock_slot(&mut tx).await?;
    if let Some(stored) = stored_result(&mut tx, request).await? {
        return Ok(stored);
    }

    lock_run_authorization(&mut tx, request.run_id).await?;
    let append = lock_run_append(&mut tx, request.run_id).await?;
    // Read the clock only after the last lock: a policy may expire during any
    // wait before this point.
    let start = StartIdentity {
        run_id: request.run_id,
        request_id: request.request_id,
        approval_id: request.approval_id,
    };
    let evaluation = authorize(&mut tx, &start, clock()).await?;
    if let Err(denial) = evaluation.verdict {
        if !denial_recorded(&mut tx, &append, request, denial).await? {
            append_next(
                &mut tx,
                &append,
                &decision_event(request, &evaluation, None),
            )
            .await?;
            commit(tx).await?;
        }
        return Err(denial.into());
    }
    let policy_id = evaluation.policy_id;

    let budget = capture_budget(&mut tx, request.run_id).await?;
    let eligibility = run_eligibility(&mut tx, &append)
        .await?
        .ok_or(StartError::Inconsistent("the approval's run"))?;
    let slot = slot_state(&mut tx).await?;

    let result = match decide_admission(eligibility, slot, budget) {
        AdmissionOutcome::Accepted => {
            let attempt_id = reserve_attempt(&mut tx, request).await?;
            let decision = decision_event(request, &evaluation, Some(attempt_id));
            append_next(&mut tx, &append, &decision).await?;
            for kind in [EventKind::AttemptPrepared, EventKind::DispatchIntent] {
                let event = start_event(request, policy_id, kind, Some(attempt_id));
                append_next(&mut tx, &append, &event).await?;
            }
            StartResult::Accepted { attempt_id }
        }
        AdmissionOutcome::Busy => {
            let event = start_event(request, policy_id, EventKind::StartBusy, None);
            append_next(&mut tx, &append, &event).await?;
            StartResult::Busy
        }
        AdmissionOutcome::Rejected(reason) => StartResult::Rejected(reason),
    };
    store_result(&mut tx, request, result).await?;

    commit(tx).await?;
    Ok(result)
}

async fn stored_result(
    conn: &mut PgConnection,
    request: &StartRequest<'_>,
) -> Result<Option<StartResult>, StartError> {
    let row: Option<(bool, String, Option<String>, Option<Uuid>)> = sqlx::query_as(
        "SELECT run_id = $3 AND request_id = $4, \
                outcome::text, rejection_code::text, attempt_id \
         FROM neoraptor.start_idempotency \
         WHERE operator_id = $1 AND operation = 'start' AND idempotency_key = $2",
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
        _ => return Err(StartError::Inconsistent("the start stored under this key")),
    };
    Ok(Some(result))
}

async fn capture_budget(
    conn: &mut PgConnection,
    run_id: Uuid,
) -> Result<CaptureBudget, StartError> {
    const COUNTERS: &str = "the run's capture counters";
    let (limit, reserved, retained): (i64, i64, i64) = sqlx::query_as(
        "SELECT capture_limit, reserved_bytes, retained_bytes \
         FROM neoraptor.run_capture_accounting WHERE run_id = $1",
    )
    .bind(run_id)
    .fetch_optional(conn)
    .await?
    .ok_or(StartError::Inconsistent(COUNTERS))?;
    let bytes = |stored: i64| u64::try_from(stored).map_err(|_| StartError::Inconsistent(COUNTERS));
    CaptureAccounting::from_stored(bytes(limit)?, bytes(reserved)?, bytes(retained)?)
        .map(|accounting| accounting.budget())
        .map_err(|_| StartError::Inconsistent(COUNTERS))
}

async fn slot_state(conn: &mut PgConnection) -> Result<ExecutionSlotState, StartError> {
    let row: (String, bool) = sqlx::query_as(
        "SELECT state::text, active_attempt_id IS NULL \
         FROM neoraptor.deployment_execution_slot WHERE slot_id = 1",
    )
    .fetch_optional(conn)
    .await?
    .ok_or(StartError::Inconsistent("the execution slot"))?;
    match (row.0.as_str(), row.1) {
        ("enabled", true) => Ok(ExecutionSlotState::Free),
        ("enabled", false) => Ok(ExecutionSlotState::Occupied),
        ("recovery_disabled", _) => Ok(ExecutionSlotState::RecoveryDisabled),
        _ => Err(StartError::Inconsistent("the execution slot")),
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
        return Err(StartError::Inconsistent("the execution slot"));
    }
    Ok(attempt_id)
}

/// Whether an identical denial is already in the run's history.
async fn denial_recorded(
    conn: &mut PgConnection,
    lock: &RunAppendLock,
    request: &StartRequest<'_>,
    denial: Denial,
) -> Result<bool, StartError> {
    let recorded = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM neoraptor.run_events \
         WHERE run_id = $1 AND kind = 'policy_evaluated' AND payload ->> 'decision' = 'denied' \
           AND payload ->> 'approval_id' = $2::text AND payload ->> 'requested_by' = $3::text \
           AND payload ->> 'reason' = $4)",
    )
    .bind(lock.run_id())
    .bind(request.approval_id)
    .bind(request.operator_id)
    .bind(denial.reason())
    .fetch_one(conn)
    .await?;
    Ok(recorded)
}

/// The `policy_evaluated` event for `evaluation`. An allowed decision references the
/// attempt it admitted.
fn decision_event(
    request: &StartRequest<'_>,
    evaluation: &Evaluation,
    attempt_id: Option<Uuid>,
) -> NewEvent {
    let (decision, reason) = match evaluation.verdict {
        Ok(()) => ("allowed", None),
        Err(denial) => ("denied", Some(denial.reason())),
    };
    NewEvent {
        payload: Payload::new()
            .text("decision", decision)
            .optional_text("reason", reason)
            .id("approval_id", request.approval_id)
            .id("requested_by", request.operator_id)
            .id("fixture_config_revision_id", evaluation.fixture_config_id)
            .id(
                "execution_config_revision_id",
                evaluation.execution_config_id,
            )
            .integer("evaluated_at_unix_us", evaluation.evaluated_at_us),
        ..start_event(
            request,
            evaluation.policy_id,
            EventKind::PolicyEvaluated,
            attempt_id,
        )
    }
}

/// A control-service event about this start, with an empty payload.
fn start_event(
    request: &StartRequest<'_>,
    policy_id: Uuid,
    kind: EventKind,
    attempt_id: Option<Uuid>,
) -> NewEvent {
    NewEvent {
        request_id: Some(request.request_id),
        policy_revision_id: Some(policy_id),
        attempt_id,
        ..NewEvent::by_control_service(kind, Payload::new())
    }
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
         (id, operator_id, idempotency_key, outcome, rejection_code, \
          run_id, request_id, approval_id, attempt_id, created_at) \
         VALUES ($1, $2, $3, $4::neoraptor.idempotency_outcome, \
                 $5::neoraptor.idempotency_rejection_code, $6, $7, $8, $9, now())",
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
