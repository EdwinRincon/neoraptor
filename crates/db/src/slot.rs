//! Releasing the execution slot (docs/m1-protocol.md, "Slot release guard").
//!
//! The database decides whether a release is safe, and refuses an unsafe one however
//! it is written. This command asks first, so a caller learns what is still missing.

use crate::locks::lock_slot;
use crate::storage::{StorageError, storage_variant};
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
    /// Stored state is unreadable. Names what.
    Inconsistent(&'static str),
    Storage(StorageError),
}

impl std::fmt::Display for ReleaseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("attempt not found"),
            Self::Blocked(blocker) => write!(f, "the slot cannot be released: {blocker}"),
            Self::Inconsistent(what) => write!(f, "stored state is inconsistent: {what}"),
            Self::Storage(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ReleaseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(e) => std::error::Error::source(e),
            _ => None,
        }
    }
}

storage_variant!(ReleaseError);

/// Frees the slot that `attempt_id` holds, so the next run can start. Works while the
/// slot is `recovery_disabled`, and leaves it so.
pub async fn release_slot(pool: &PgPool, attempt_id: Uuid) -> Result<Released, ReleaseError> {
    let mut tx = begin_write(pool).await?;
    lock_slot(&mut tx).await?;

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
        return Err(ReleaseBlocker::from_code(&code).map_or(
            ReleaseError::Inconsistent("an unknown reason for keeping the slot"),
            ReleaseError::Blocked,
        ));
    }

    sqlx::query(
        "UPDATE neoraptor.deployment_execution_slot \
         SET active_attempt_id = NULL, updated_at = now() WHERE active_attempt_id = $1",
    )
    .bind(attempt_id)
    .execute(&mut *tx)
    .await?;
    commit(tx).await?;
    Ok(Released::Now)
}
