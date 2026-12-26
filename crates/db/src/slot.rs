//! Releasing the execution slot (docs/m1-protocol.md, "Slot release guard").
//!
//! The database decides whether a release is safe, and refuses an unsafe one however
//! it is written. This command asks first, so a caller learns what is still missing.

use crate::locks::{LockClass, lock};
use crate::transaction::{begin_write, commit};
use sqlx::PgPool;
use uuid::Uuid;

/// The attempt does not hold the slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Released {
    /// This request released it.
    Now,
    /// It was released before. Nothing was written.
    Already,
}

/// What must happen before the slot can be released.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseBlocker {
    /// The broker has not confirmed that the worker is gone and cleaned up.
    WorkerNotConfirmed,
    /// The attempt has no recorded outcome; `unknown` is enough.
    OutcomeMissing,
    /// The run's evidence or its accounting is unfinished.
    CaptureUnresolved,
}

impl ReleaseBlocker {
    /// Reads a code of `neoraptor.slot_release_blocker`.
    fn from_code(code: &str) -> Option<Self> {
        match code {
            "worker_not_confirmed" => Some(Self::WorkerNotConfirmed),
            "outcome_missing" => Some(Self::OutcomeMissing),
            "capture_unresolved" => Some(Self::CaptureUnresolved),
            _ => None,
        }
    }
}

impl std::fmt::Display for ReleaseBlocker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::WorkerNotConfirmed => "the worker is not confirmed gone",
            Self::OutcomeMissing => "the attempt has no outcome yet",
            Self::CaptureUnresolved => "the run's capture is not settled",
        })
    }
}

#[derive(Debug)]
pub enum ReleaseError {
    /// No such attempt was ever admitted.
    NotFound,
    Blocked(ReleaseBlocker),
    /// The database gave a reason this version does not know.
    Inconsistent,
    /// The commit was not acknowledged; retry with the same attempt.
    Indeterminate(sqlx::Error),
    Database(sqlx::Error),
}

impl std::fmt::Display for ReleaseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("attempt not found"),
            Self::Blocked(blocker) => write!(f, "the slot cannot be released: {blocker}"),
            Self::Inconsistent => f.write_str("unknown reason for keeping the slot"),
            Self::Indeterminate(e) => write!(f, "commit outcome unknown: {e}"),
            Self::Database(e) => write!(f, "database error: {e}"),
        }
    }
}

impl std::error::Error for ReleaseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Indeterminate(e) | Self::Database(e) => Some(e),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for ReleaseError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

/// Frees the slot that `attempt_id` holds, so the next run can start. Works while the
/// slot is `recovery_disabled`, and leaves it so.
pub async fn release_slot(pool: &PgPool, attempt_id: Uuid) -> Result<Released, ReleaseError> {
    let mut tx = begin_write(pool).await?;
    lock(&mut tx, LockClass::Slot, None).await?;

    let holds_slot: Option<bool> = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM neoraptor.deployment_execution_slot \
                        WHERE active_attempt_id = c.attempt_id) \
         FROM neoraptor.execution_claims c WHERE c.attempt_id = $1",
    )
    .bind(attempt_id)
    .fetch_optional(&mut *tx)
    .await?;
    match holds_slot {
        None => return Err(ReleaseError::NotFound),
        Some(false) => return Ok(Released::Already),
        Some(true) => {}
    }

    let blocker: Option<String> = sqlx::query_scalar("SELECT neoraptor.slot_release_blocker($1)")
        .bind(attempt_id)
        .fetch_one(&mut *tx)
        .await?;
    if let Some(code) = blocker {
        return Err(ReleaseBlocker::from_code(&code)
            .map_or(ReleaseError::Inconsistent, ReleaseError::Blocked));
    }

    sqlx::query(
        "UPDATE neoraptor.deployment_execution_slot \
         SET active_attempt_id = NULL, updated_at = now() WHERE active_attempt_id = $1",
    )
    .bind(attempt_id)
    .execute(&mut *tx)
    .await?;
    commit(tx, ReleaseError::Database, ReleaseError::Indeterminate).await?;
    Ok(Released::Now)
}
