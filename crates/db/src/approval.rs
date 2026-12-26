//! Proposing the exact request to run, and approving it under a policy
//! (docs/m1-protocol.md, "Preparing a start").

pub use crate::authorization::Denial;
use crate::authorization::{EvaluationError, StartIdentity, authorize};
use crate::events::{NewEvent, append_next};
use crate::locks::{LockClass, lock};
use crate::runs::run_eligibility;
use crate::transaction::{begin_write, commit, lock_active_operator};
use neoraptor::domain::{
    AuthorizationDenial, FixtureKey, PROBE_REQUEST_SCHEMA_VERSION, RunEligibility,
};
use sqlx::{PgConnection, PgPool};
use std::time::SystemTime;
use uuid::Uuid;

/// The one supported check, `GET /`, against a configured fixture. Not permission
/// to run it.
#[derive(Debug, Clone)]
pub struct ProposeRequest {
    /// Made once by the caller and reused on retry.
    pub request_id: Uuid,
    pub run_id: Uuid,
    /// Already authenticated by the caller.
    pub operator_id: Uuid,
    pub fixture_key: FixtureKey,
}

#[derive(Debug)]
pub enum ProposeError {
    /// The operator is unknown or deactivated.
    OperatorNotActive,
    /// No such run.
    NotFound,
    /// The run already has an attempt or was aborted.
    RunNotOpen,
    /// The request ID is already used by a different request.
    Conflict,
    /// The commit was not acknowledged; retry with the same request.
    Indeterminate(sqlx::Error),
    Database(sqlx::Error),
}

impl std::fmt::Display for ProposeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OperatorNotActive => f.write_str("operator is not active"),
            Self::NotFound => f.write_str("run not found"),
            Self::RunNotOpen => f.write_str("the run already started or ended"),
            Self::Conflict => f.write_str("request ID already used by a different request"),
            Self::Indeterminate(e) => write!(f, "commit outcome unknown: {e}"),
            Self::Database(e) => write!(f, "database error: {e}"),
        }
    }
}

impl std::error::Error for ProposeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Indeterminate(e) | Self::Database(e) => Some(e),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for ProposeError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

/// Binds one request to one policy revision. Both are immutable, so their IDs
/// identify exactly what the operator was shown: the fixture, the configurations,
/// the validity window, and the limits.
#[derive(Debug, Clone, Copy)]
pub struct ApproveRequest {
    /// Made once by the caller and reused on retry.
    pub approval_id: Uuid,
    pub run_id: Uuid,
    pub request_id: Uuid,
    pub policy_revision_id: Uuid,
    /// Already authenticated by the caller.
    pub operator_id: Uuid,
}

#[derive(Debug)]
pub enum ApproveError {
    /// The operator is unknown or deactivated.
    OperatorNotActive,
    /// No such run, or no such request or policy revision in it.
    NotFound,
    /// The run already has an attempt or was aborted.
    RunNotOpen,
    /// A start with this approval would be denied for this reason.
    Refused(Denial),
    /// The approval ID is already used by a different approval.
    Conflict,
    /// Stored state is missing or unreadable.
    Inconsistent,
    /// The commit was not acknowledged; retry with the same request.
    Indeterminate(sqlx::Error),
    Database(sqlx::Error),
}

impl std::fmt::Display for ApproveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OperatorNotActive => f.write_str("operator is not active"),
            Self::NotFound => f.write_str("run, request, or policy revision not found"),
            Self::RunNotOpen => f.write_str("the run already started or ended"),
            Self::Refused(denial) => write!(f, "approval refused: {}", denial.reason()),
            Self::Conflict => f.write_str("approval ID already used by a different approval"),
            Self::Inconsistent => f.write_str("stored state is inconsistent"),
            Self::Indeterminate(e) => write!(f, "commit outcome unknown: {e}"),
            Self::Database(e) => write!(f, "database error: {e}"),
        }
    }
}

impl std::error::Error for ApproveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Indeterminate(e) | Self::Database(e) => Some(e),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for ApproveError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

impl From<EvaluationError> for ApproveError {
    fn from(error: EvaluationError) -> Self {
        match error {
            EvaluationError::NotFound => Self::NotFound,
            EvaluationError::Inconsistent => Self::Inconsistent,
            EvaluationError::Database(e) => Self::Database(e),
        }
    }
}

/// Stores a request for an open run. An identical retry succeeds and writes
/// nothing. Runs as the control role.
pub async fn propose_request(pool: &PgPool, request: &ProposeRequest) -> Result<(), ProposeError> {
    let run_id = request.run_id;
    let mut tx = begin_write(pool).await?;
    if !lock_active_operator(&mut tx, request.operator_id).await? {
        return Err(ProposeError::OperatorNotActive);
    }
    lock(&mut tx, LockClass::RunAppend, Some(run_id)).await?;
    match request_matches_stored(&mut tx, request).await? {
        Some(true) => return Ok(()),
        Some(false) => return Err(ProposeError::Conflict),
        None => {}
    }
    match run_eligibility(&mut tx, run_id).await? {
        None => return Err(ProposeError::NotFound),
        Some(RunEligibility::NotEligible) => return Err(ProposeError::RunNotOpen),
        Some(RunEligibility::Eligible) => {}
    }

    insert_request(&mut tx, request).await?;
    let event = NewEvent {
        actor: "control_service".into(),
        request_id: Some(request.request_id),
        ..NewEvent::by_operator("request_proposed", request.operator_id, "{}".into())
    };
    append_next(&mut tx, run_id, &event).await?;
    commit(tx, ProposeError::Database, ProposeError::Indeterminate).await
}

/// Approves a request under a policy revision, with that policy's configuration and
/// limits. It applies the check that a start applies, so an approval that could not
/// start is refused and not stored. A policy that is not valid yet can be approved.
/// An identical retry succeeds and writes nothing. Runs as the control role.
///
/// An approval is not permission to execute: a start checks everything again.
pub async fn approve_request(
    pool: &PgPool,
    request: &ApproveRequest,
    clock: fn() -> SystemTime,
) -> Result<(), ApproveError> {
    let run_id = request.run_id;
    let mut tx = begin_write(pool).await?;
    if !lock_active_operator(&mut tx, request.operator_id).await? {
        return Err(ApproveError::OperatorNotActive);
    }
    lock(&mut tx, LockClass::RunAuthorization, Some(run_id)).await?;
    lock(&mut tx, LockClass::RunAppend, Some(run_id)).await?;
    match approval_matches_stored(&mut tx, request).await? {
        Some(true) => return Ok(()),
        Some(false) => return Err(ApproveError::Conflict),
        None => {}
    }
    match run_eligibility(&mut tx, run_id).await? {
        None => return Err(ApproveError::NotFound),
        Some(RunEligibility::NotEligible) => return Err(ApproveError::RunNotOpen),
        Some(RunEligibility::Eligible) => {}
    }

    if !insert_approval(&mut tx, request).await? {
        return Err(ApproveError::NotFound);
    }
    let start = StartIdentity {
        run_id,
        request_id: request.request_id,
        approval_id: request.approval_id,
    };
    // Returning drops the transaction, and the approval with it.
    match authorize(&mut tx, &start, clock()).await?.verdict {
        Ok(()) | Err(Denial::Domain(AuthorizationDenial::PolicyNotYetValid)) => {}
        Err(denial) => return Err(ApproveError::Refused(denial)),
    }
    let payload = format!(r#"{{"approval_id":"{}"}}"#, request.approval_id);
    let event = NewEvent {
        request_id: Some(request.request_id),
        policy_revision_id: Some(request.policy_revision_id),
        ..NewEvent::by_operator("approval_recorded", request.operator_id, payload)
    };
    append_next(&mut tx, run_id, &event).await?;
    commit(tx, ApproveError::Database, ApproveError::Indeterminate).await
}

/// Whether the stored request is identical; `None` if the ID is unused.
async fn request_matches_stored(
    conn: &mut PgConnection,
    request: &ProposeRequest,
) -> Result<Option<bool>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT run_id = $2 AND created_by = $3 AND fixture_key = $4 \
         FROM neoraptor.probe_requests WHERE id = $1",
    )
    .bind(request.request_id)
    .bind(request.run_id)
    .bind(request.operator_id)
    .bind(request.fixture_key.as_str())
    .fetch_optional(conn)
    .await
}

/// The method and path are the column defaults, the only ones supported.
async fn insert_request(
    conn: &mut PgConnection,
    request: &ProposeRequest,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO neoraptor.probe_requests \
         (id, run_id, schema_version, fixture_key, created_by, created_at) \
         VALUES ($1, $2, $3, $4, $5, now())",
    )
    .bind(request.request_id)
    .bind(request.run_id)
    .bind(PROBE_REQUEST_SCHEMA_VERSION.cast_signed())
    .bind(request.fixture_key.as_str())
    .bind(request.operator_id)
    .execute(conn)
    .await?;
    Ok(())
}

/// Whether the stored approval is identical; `None` if the ID is unused.
async fn approval_matches_stored(
    conn: &mut PgConnection,
    request: &ApproveRequest,
) -> Result<Option<bool>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT run_id = $2 AND request_id = $3 AND policy_revision_id = $4 AND operator_id = $5 \
         FROM neoraptor.approvals WHERE id = $1",
    )
    .bind(request.approval_id)
    .bind(request.run_id)
    .bind(request.request_id)
    .bind(request.policy_revision_id)
    .bind(request.operator_id)
    .fetch_optional(conn)
    .await
}

/// Copies the configuration and limits of the policy. Returns false if the run has
/// no such request or policy.
async fn insert_approval(
    conn: &mut PgConnection,
    request: &ApproveRequest,
) -> Result<bool, sqlx::Error> {
    let inserted = sqlx::query(
        "INSERT INTO neoraptor.approvals \
         (id, run_id, request_id, policy_revision_id, fixture_config_revision_id, \
          execution_config_revision_id, operator_id, approved_at, resource_limits_id) \
         SELECT $1, p.run_id, r.id, p.id, p.fixture_config_revision_id, \
                p.execution_config_revision_id, $5, now(), p.resource_limits_id \
         FROM neoraptor.scope_policies p \
         JOIN neoraptor.probe_requests r ON r.run_id = p.run_id \
         WHERE p.run_id = $2 AND r.id = $3 AND p.id = $4",
    )
    .bind(request.approval_id)
    .bind(request.run_id)
    .bind(request.request_id)
    .bind(request.policy_revision_id)
    .bind(request.operator_id)
    .execute(conn)
    .await?;
    Ok(inserted.rows_affected() == 1)
}
