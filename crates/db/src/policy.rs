//! Creating a policy revision (docs/m1-protocol.md, "Preparing a start").

use crate::authorization::unix_micros;
use crate::limits::StoredLimits;
use crate::locks::{LockClass, lock};
use crate::runs::run_eligibility;
use crate::stop::record_revocation;
use crate::transaction::{begin_write, commit, lock_active_operator};
use neoraptor::domain::{FixtureKey, ResourceLimitsError, ResourceLimitsInput, RunEligibility};
use sqlx::{PgConnection, PgPool};
use std::time::SystemTime;
use uuid::Uuid;

/// What an operator allows in one run, and when.
#[derive(Debug, Clone)]
pub struct CreatePolicy {
    /// Made once by the caller and reused on retry: it identifies the request.
    pub policy_revision_id: Uuid,
    pub run_id: Uuid,
    /// Already authenticated by the caller.
    pub operator_id: Uuid,
    pub fixture_key: FixtureKey,
    /// Stored in whole microseconds, like `valid_until`.
    pub valid_from: SystemTime,
    /// The first moment at which the policy no longer allows anything.
    pub valid_until: SystemTime,
    /// Durations are stored in whole milliseconds.
    pub limits: ResourceLimitsInput,
}

#[derive(Debug)]
pub enum CreatePolicyError {
    /// The operator is unknown or deactivated.
    OperatorNotActive,
    /// No such run.
    NotFound,
    /// The run already has an attempt or was aborted.
    RunNotOpen,
    /// `valid_from` is not before `valid_until`, or a time cannot be stored.
    InvalidWindow,
    InvalidLimits(ResourceLimitsError),
    /// A limit is above the deployment's current execution configuration.
    LimitsExceedDeployment,
    /// The deployment has no configuration for the fixture key.
    FixtureNotConfigured,
    /// The deployment has no execution configuration.
    ExecutionConfigMissing,
    /// The policy revision ID is already used by a different request.
    Conflict,
    /// Stored state is unreadable.
    Inconsistent,
    /// The commit was not acknowledged; retry with the same request.
    Indeterminate(sqlx::Error),
    Database(sqlx::Error),
}

impl std::fmt::Display for CreatePolicyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OperatorNotActive => f.write_str("operator is not active"),
            Self::NotFound => f.write_str("run not found"),
            Self::RunNotOpen => f.write_str("the run already started or ended"),
            Self::InvalidWindow => f.write_str("invalid validity window"),
            Self::InvalidLimits(e) => write!(f, "invalid resource limits: {e}"),
            Self::LimitsExceedDeployment => {
                f.write_str("resource limits exceed the deployment's configuration")
            }
            Self::FixtureNotConfigured => f.write_str("fixture is not configured"),
            Self::ExecutionConfigMissing => {
                f.write_str("deployment has no execution configuration")
            }
            Self::Conflict => f.write_str("policy revision ID already used by a different request"),
            Self::Inconsistent => f.write_str("stored state is inconsistent"),
            Self::Indeterminate(e) => write!(f, "commit outcome unknown: {e}"),
            Self::Database(e) => write!(f, "database error: {e}"),
        }
    }
}

impl std::error::Error for CreatePolicyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidLimits(e) => Some(e),
            Self::Indeterminate(e) | Self::Database(e) => Some(e),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for CreatePolicyError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

/// `valid_from` and `valid_until`, in microseconds since the Unix epoch.
#[derive(Clone, Copy)]
struct Window {
    from: i64,
    until: i64,
}

impl Window {
    fn try_new(request: &CreatePolicy) -> Option<Self> {
        let from = unix_micros(request.valid_from)?;
        let until = unix_micros(request.valid_until)?;
        (from < until).then_some(Self { from, until })
    }
}

/// The configuration in force, which the new policy names.
struct Configuration {
    fixture_config_id: Uuid,
    execution_config_id: Uuid,
}

/// Stores the run's next policy revision, bound to the deployment's current
/// configuration, and revokes the revision before it in the same commit. An
/// identical retry succeeds and writes nothing. Runs as the control role.
pub async fn create_policy(pool: &PgPool, request: &CreatePolicy) -> Result<(), CreatePolicyError> {
    let window = Window::try_new(request).ok_or(CreatePolicyError::InvalidWindow)?;
    // A value too large to store is above every stored ceiling.
    let limits = StoredLimits::from_input(&request.limits)
        .ok_or(CreatePolicyError::LimitsExceedDeployment)?;

    let run_id = request.run_id;
    let mut tx = begin_write(pool).await?;
    if !lock_active_operator(&mut tx, request.operator_id).await? {
        return Err(CreatePolicyError::OperatorNotActive);
    }
    lock(&mut tx, LockClass::RunAuthorization, Some(run_id)).await?;
    lock(&mut tx, LockClass::RunAppend, Some(run_id)).await?;
    if let Some(identical) = matches_stored(&mut tx, request, window, &limits).await? {
        return if identical {
            Ok(())
        } else {
            Err(CreatePolicyError::Conflict)
        };
    }
    match run_eligibility(&mut tx, run_id).await? {
        None => return Err(CreatePolicyError::NotFound),
        Some(RunEligibility::NotEligible) => return Err(CreatePolicyError::RunNotOpen),
        Some(RunEligibility::Eligible) => {}
    }

    let configuration = current_configuration(&mut tx, request, &limits).await?;
    let previous = latest_revision(&mut tx, run_id).await?;
    let revision = previous.as_ref().map_or(1, |p| p.revision + 1);
    insert_policy(&mut tx, request, window, &limits, &configuration, revision).await?;
    // The run has no attempt, so no launch can need cancelling.
    if let Some(previous) = previous.filter(|p| !p.revoked) {
        let reason = "superseded_by_new_revision";
        record_revocation(&mut tx, run_id, previous.id, request.operator_id, reason).await?;
    }
    commit(
        tx,
        CreatePolicyError::Database,
        CreatePolicyError::Indeterminate,
    )
    .await
}

/// Whether the stored policy came from an identical request; `None` if the ID is
/// unused. The configuration is not compared: the caller did not choose it.
async fn matches_stored(
    conn: &mut PgConnection,
    request: &CreatePolicy,
    window: Window,
    limits: &StoredLimits,
) -> Result<Option<bool>, sqlx::Error> {
    let stored: Option<(bool, Uuid)> = sqlx::query_as(
        "SELECT p.run_id = $2 AND p.created_by = $3 AND f.fixture_key = $4 \
                AND p.valid_from = to_timestamp(0) + $5 * interval '1 microsecond' \
                AND p.valid_until = to_timestamp(0) + $6 * interval '1 microsecond', \
                p.resource_limits_id \
         FROM neoraptor.scope_policies p \
         JOIN neoraptor.fixture_config_revisions f ON f.id = p.fixture_config_revision_id \
         WHERE p.id = $1",
    )
    .bind(request.policy_revision_id)
    .bind(request.run_id)
    .bind(request.operator_id)
    .bind(request.fixture_key.as_str())
    .bind(window.from)
    .bind(window.until)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((same, limits_id)) = stored else {
        return Ok(None);
    };
    Ok(Some(
        same && StoredLimits::load(conn, limits_id).await? == *limits,
    ))
}

/// Reads the newest configuration, and requires the limits to fit it. The caller
/// does not choose one, so an older, larger ceiling cannot be selected.
async fn current_configuration(
    conn: &mut PgConnection,
    request: &CreatePolicy,
    limits: &StoredLimits,
) -> Result<Configuration, CreatePolicyError> {
    let fixture_config_id = sqlx::query_scalar(
        "SELECT id FROM neoraptor.fixture_config_revisions \
         WHERE fixture_key = $1 ORDER BY revision DESC LIMIT 1",
    )
    .bind(request.fixture_key.as_str())
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(CreatePolicyError::FixtureNotConfigured)?;
    let (execution_config_id, ceiling_id): (Uuid, Uuid) = sqlx::query_as(
        "SELECT id, resource_limits_id FROM neoraptor.execution_config_revisions \
         ORDER BY revision DESC LIMIT 1",
    )
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(CreatePolicyError::ExecutionConfigMissing)?;

    let limits = limits
        .validate()
        .map_err(CreatePolicyError::InvalidLimits)?;
    let ceiling = StoredLimits::load(conn, ceiling_id)
        .await?
        .validate()
        .map_err(|_| CreatePolicyError::Inconsistent)?;
    if !limits.is_within(&ceiling) {
        return Err(CreatePolicyError::LimitsExceedDeployment);
    }
    Ok(Configuration {
        fixture_config_id,
        execution_config_id,
    })
}

#[derive(sqlx::FromRow)]
struct Revision {
    id: Uuid,
    revision: i32,
    revoked: bool,
}

async fn latest_revision(
    conn: &mut PgConnection,
    run_id: Uuid,
) -> Result<Option<Revision>, sqlx::Error> {
    sqlx::query_as(
        "SELECT p.id, p.revision, \
                EXISTS (SELECT 1 FROM neoraptor.policy_revocations r \
                        WHERE r.run_id = p.run_id AND r.policy_revision_id = p.id) AS revoked \
         FROM neoraptor.scope_policies p \
         WHERE p.run_id = $1 ORDER BY p.revision DESC LIMIT 1",
    )
    .bind(run_id)
    .fetch_optional(conn)
    .await
}

async fn insert_policy(
    conn: &mut PgConnection,
    request: &CreatePolicy,
    window: Window,
    limits: &StoredLimits,
    configuration: &Configuration,
    revision: i32,
) -> Result<(), sqlx::Error> {
    let limits_id = limits.insert(&mut *conn).await?;
    sqlx::query(
        "INSERT INTO neoraptor.scope_policies \
         (id, run_id, revision, fixture_config_revision_id, execution_config_revision_id, \
          resource_limits_id, valid_from, valid_until, created_by, created_at) \
         VALUES ($1, $2, $3, $4, $5, $6, \
                 to_timestamp(0) + $7 * interval '1 microsecond', \
                 to_timestamp(0) + $8 * interval '1 microsecond', $9, now())",
    )
    .bind(request.policy_revision_id)
    .bind(request.run_id)
    .bind(revision)
    .bind(configuration.fixture_config_id)
    .bind(configuration.execution_config_id)
    .bind(limits_id)
    .bind(window.from)
    .bind(window.until)
    .bind(request.operator_id)
    .execute(conn)
    .await?;
    Ok(())
}
