//! Run creation (docs/m1-protocol.md, "Run creation").

use crate::events::{NewEvent, insert_event};
use crate::locks::{LockClass, lock};
use crate::transaction::{begin_write, commit, lock_active_operator};
use neoraptor::domain::RunEligibility;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// A run to create.
#[derive(Debug, Clone, Copy)]
pub struct CreateRun {
    /// Made once by the caller and reused on retry: it identifies the request.
    pub run_id: Uuid,
    /// Already authenticated by the caller.
    pub operator_id: Uuid,
    /// From the authenticated context, never from the request body.
    pub tenant_id: Uuid,
    /// From the authenticated context, never from the request body.
    pub engagement_id: Uuid,
}

#[derive(Debug)]
pub enum CreateRunError {
    /// The operator is unknown or deactivated.
    OperatorNotActive,
    /// The deployment has no tenant and engagement configured.
    DeploymentIdentityMissing,
    /// The tenant or engagement is not this deployment's.
    IdentityMismatch,
    /// The deployment has no execution configuration.
    ExecutionConfigMissing,
    /// The run ID is already used by a different request.
    Conflict,
    /// The commit was not acknowledged; retry with the same request.
    Indeterminate(sqlx::Error),
    Database(sqlx::Error),
}

impl std::fmt::Display for CreateRunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OperatorNotActive => f.write_str("operator is not active"),
            Self::DeploymentIdentityMissing => {
                f.write_str("deployment tenant and engagement are not configured")
            }
            Self::IdentityMismatch => {
                f.write_str("tenant or engagement does not match the deployment")
            }
            Self::ExecutionConfigMissing => {
                f.write_str("deployment has no execution configuration")
            }
            Self::Conflict => f.write_str("run ID already used by a different request"),
            Self::Indeterminate(e) => write!(f, "commit outcome unknown: {e}"),
            Self::Database(e) => write!(f, "database error: {e}"),
        }
    }
}

impl std::error::Error for CreateRunError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Indeterminate(e) | Self::Database(e) => Some(e),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for CreateRunError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

/// Creates the run, its capture accounting, and its `run_created` event in one
/// transaction. An identical retry succeeds and writes nothing.
pub async fn create_run(pool: &PgPool, request: &CreateRun) -> Result<(), CreateRunError> {
    let mut tx = begin_write(pool).await?;
    if !lock_active_operator(&mut tx, request.operator_id).await? {
        return Err(CreateRunError::OperatorNotActive);
    }
    // Before any stored run is read, so a mismatched caller learns nothing.
    require_deployment_identity(&mut tx, request).await?;

    lock(&mut tx, LockClass::RunAppend, Some(request.run_id)).await?;
    if let Some(identical) = matches_stored_run(&mut tx, request).await? {
        return if identical {
            Ok(())
        } else {
            Err(CreateRunError::Conflict)
        };
    }

    let ceiling = current_capture_ceiling(&mut tx).await?;
    insert_run(&mut tx, request, ceiling.capture_limit).await?;
    insert_event(&mut tx, request.run_id, 1, &run_created(request, &ceiling)).await?;

    commit(tx, CreateRunError::Database, CreateRunError::Indeterminate).await
}

/// Whether the run can still start: it is `Created` (not aborted) and has no
/// attempt. `None` if it does not exist. Hold the run append lock.
pub(crate) async fn run_eligibility(
    conn: &mut PgConnection,
    run_id: Uuid,
) -> Result<Option<RunEligibility>, sqlx::Error> {
    let eligible: Option<bool> = sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM neoraptor.execution_attempts WHERE run_id = r.id) \
            AND NOT EXISTS (SELECT 1 FROM neoraptor.run_events \
                            WHERE run_id = r.id AND kind = 'run_aborted') \
         FROM neoraptor.runs r WHERE r.id = $1",
    )
    .bind(run_id)
    .fetch_optional(conn)
    .await?;
    Ok(eligible.map(|eligible| {
        if eligible {
            RunEligibility::Eligible
        } else {
            RunEligibility::NotEligible
        }
    }))
}

async fn require_deployment_identity(
    conn: &mut PgConnection,
    request: &CreateRun,
) -> Result<(), CreateRunError> {
    let matches: Option<bool> = sqlx::query_scalar(
        "SELECT tenant_id = $1 AND engagement_id = $2 FROM neoraptor.deployment_identity",
    )
    .bind(request.tenant_id)
    .bind(request.engagement_id)
    .fetch_optional(conn)
    .await?;
    match matches {
        Some(true) => Ok(()),
        Some(false) => Err(CreateRunError::IdentityMismatch),
        None => Err(CreateRunError::DeploymentIdentityMissing),
    }
}

/// Whether the stored run came from an identical request; `None` if the run
/// does not exist. Hold the run append lock.
async fn matches_stored_run(
    conn: &mut PgConnection,
    request: &CreateRun,
) -> Result<Option<bool>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT tenant_id = $2 AND engagement_id = $3 AND created_by = $4 \
         FROM neoraptor.runs WHERE id = $1",
    )
    .bind(request.run_id)
    .bind(request.tenant_id)
    .bind(request.engagement_id)
    .bind(request.operator_id)
    .fetch_optional(conn)
    .await
}

/// The most a run may capture, and the configuration that says so.
#[derive(sqlx::FromRow)]
struct CaptureCeiling {
    execution_config_revision_id: Uuid,
    capture_limit: i64,
}

/// Read from the deployment's newest execution configuration. The caller does
/// not choose one, so an older, larger limit cannot be selected.
async fn current_capture_ceiling(
    conn: &mut PgConnection,
) -> Result<CaptureCeiling, CreateRunError> {
    sqlx::query_as(
        "SELECT c.id AS execution_config_revision_id, l.run_capture_bytes AS capture_limit \
         FROM neoraptor.execution_config_revisions c \
         JOIN neoraptor.resource_limits l ON l.id = c.resource_limits_id \
         ORDER BY c.revision DESC LIMIT 1",
    )
    .fetch_optional(conn)
    .await?
    .ok_or(CreateRunError::ExecutionConfigMissing)
}

/// Stores the run and its capture accounting.
async fn insert_run(
    conn: &mut PgConnection,
    request: &CreateRun,
    capture_limit: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO neoraptor.runs (id, tenant_id, engagement_id, created_by, created_at) \
         VALUES ($1, $2, $3, $4, now())",
    )
    .bind(request.run_id)
    .bind(request.tenant_id)
    .bind(request.engagement_id)
    .bind(request.operator_id)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO neoraptor.run_capture_accounting \
         (run_id, capture_limit, reserved_bytes, retained_bytes, updated_at) \
         VALUES ($1, $2, 0, 0, now())",
    )
    .bind(request.run_id)
    .bind(capture_limit)
    .execute(conn)
    .await?;
    Ok(())
}

fn run_created(request: &CreateRun, ceiling: &CaptureCeiling) -> NewEvent {
    NewEvent {
        id: Uuid::now_v7(),
        kind: "run_created".into(),
        schema_version: 1,
        actor: "operator".into(),
        actor_operator_id: Some(request.operator_id),
        actor_reference: "control_service".into(),
        request_id: None,
        policy_revision_id: None,
        attempt_id: None,
        // A UUID and an integer need no JSON escaping.
        payload: format!(
            r#"{{"execution_config_revision_id":"{}","capture_limit":{}}}"#,
            ceiling.execution_config_revision_id, ceiling.capture_limit
        ),
    }
}
