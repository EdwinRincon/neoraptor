//! Run creation (docs/m1-protocol.md, "Run creation").

use crate::events::{EventKind, NewEvent, append_next};
use crate::locks::{RunAppendLock, lock_run_append};
use crate::payload::Payload;
use crate::storage::{StorageError, storage_variant};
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
    Storage(StorageError),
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
            Self::Storage(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for CreateRunError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(e) => std::error::Error::source(e),
            _ => None,
        }
    }
}

storage_variant!(CreateRunError);

/// Creates the run, its capture accounting, and its `run_created` event in one
/// transaction. An identical retry succeeds and writes nothing.
pub async fn create_run(pool: &PgPool, request: &CreateRun) -> Result<(), CreateRunError> {
    let mut tx = begin_write(pool).await?;
    if !lock_active_operator(&mut tx, request.operator_id).await? {
        return Err(CreateRunError::OperatorNotActive);
    }
    // Before any stored run is read, so a mismatched caller learns nothing.
    require_deployment_identity(&mut tx, request).await?;

    let lock = lock_run_append(&mut tx, request.run_id).await?;
    if let Some(identical) = matches_stored_run(&mut tx, &lock, request).await? {
        return if identical {
            Ok(())
        } else {
            Err(CreateRunError::Conflict)
        };
    }

    let ceiling = current_capture_ceiling(&mut tx).await?;
    insert_run(&mut tx, request, ceiling.capture_limit).await?;
    append_next(&mut tx, &lock, &run_created(request, &ceiling)).await?;

    commit(tx).await?;
    Ok(())
}

/// Whether the run can still start: it is `Created` (not aborted) and has no
/// attempt. `None` if it does not exist.
pub(crate) async fn run_eligibility(
    conn: &mut PgConnection,
    lock: &RunAppendLock,
) -> Result<Option<RunEligibility>, sqlx::Error> {
    let eligible: Option<bool> = sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM neoraptor.execution_attempts WHERE run_id = r.id) \
            AND NOT EXISTS (SELECT 1 FROM neoraptor.run_events \
                            WHERE run_id = r.id AND kind = 'run_aborted') \
         FROM neoraptor.runs r WHERE r.id = $1",
    )
    .bind(lock.run_id())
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
/// does not exist.
async fn matches_stored_run(
    conn: &mut PgConnection,
    lock: &RunAppendLock,
    request: &CreateRun,
) -> Result<Option<bool>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT tenant_id = $2 AND engagement_id = $3 AND created_by = $4 \
         FROM neoraptor.runs WHERE id = $1",
    )
    .bind(lock.run_id())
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
    let payload = Payload::new()
        .id(
            "execution_config_revision_id",
            ceiling.execution_config_revision_id,
        )
        .integer("capture_limit", ceiling.capture_limit);
    NewEvent {
        actor_reference: "control_service".into(),
        ..NewEvent::by_operator(EventKind::RunCreated, request.operator_id, payload)
    }
}
