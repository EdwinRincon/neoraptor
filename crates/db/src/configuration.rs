//! Recording the deployment's configuration (docs/m1-protocol.md, "Recording
//! configuration").

use crate::limits::StoredLimits;
use crate::locks::{LockClass, lock};
use crate::transaction::{begin_write, commit, lock_active_operator};
use neoraptor::config::{FirewallProfile, FixtureEndpoint, ImageDigest};
use neoraptor::domain::{FixtureKey, ResourceLimitsError, ResourceLimitsInput};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

/// Where the fixture with this key is.
#[derive(Debug, Clone)]
pub struct ConfigureFixture {
    /// Made once by the caller and reused on retry: it identifies the request.
    pub revision_id: Uuid,
    /// Already authenticated by the caller.
    pub operator_id: Uuid,
    pub fixture_key: FixtureKey,
    pub endpoint: FixtureEndpoint,
}

/// What runs, behind which firewall policy, and the most it may use.
#[derive(Debug, Clone)]
pub struct ConfigureExecution {
    /// Made once by the caller and reused on retry: it identifies the request.
    pub revision_id: Uuid,
    /// Already authenticated by the caller.
    pub operator_id: Uuid,
    pub worker_image: ImageDigest,
    pub fixture_image: ImageDigest,
    pub firewall_profile: FirewallProfile,
    /// The ceiling of every policy. Durations are stored in whole milliseconds.
    pub limits: ResourceLimitsInput,
}

#[derive(Debug)]
pub enum ConfigureError {
    /// The operator is unknown or deactivated.
    OperatorNotActive,
    InvalidLimits(ResourceLimitsError),
    /// A limit is larger than the database can store.
    LimitsTooLarge,
    /// The revision ID is already used by a different request.
    Conflict,
    /// The commit was not acknowledged; retry with the same request.
    Indeterminate(sqlx::Error),
    Database(sqlx::Error),
}

impl std::fmt::Display for ConfigureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OperatorNotActive => f.write_str("operator is not active"),
            Self::InvalidLimits(e) => write!(f, "invalid resource limits: {e}"),
            Self::LimitsTooLarge => f.write_str("a resource limit is too large to store"),
            Self::Conflict => f.write_str("revision ID already used by a different request"),
            Self::Indeterminate(e) => write!(f, "commit outcome unknown: {e}"),
            Self::Database(e) => write!(f, "database error: {e}"),
        }
    }
}

impl std::error::Error for ConfigureError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidLimits(e) => Some(e),
            Self::Indeterminate(e) | Self::Database(e) => Some(e),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for ConfigureError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

/// Makes this the current configuration of its fixture. An identical retry succeeds
/// and writes nothing. Runs as the control role.
///
/// Every approval of an earlier configuration that has not started stops being valid.
pub async fn configure_fixture(
    pool: &PgPool,
    request: &ConfigureFixture,
) -> Result<(), ConfigureError> {
    let mut tx = begin(pool, request.operator_id).await?;
    match fixture_matches_stored(&mut tx, request).await? {
        Some(true) => return Ok(()),
        Some(false) => return Err(ConfigureError::Conflict),
        None => {}
    }
    sqlx::query(
        "INSERT INTO neoraptor.fixture_config_revisions \
         (id, revision, fixture_key, endpoint_ipv4, endpoint_port, created_by, created_at) \
         SELECT $1, coalesce(max(revision), 0) + 1, $2, $3::inet, $4, $5, now() \
         FROM neoraptor.fixture_config_revisions",
    )
    .bind(request.revision_id)
    .bind(request.fixture_key.as_str())
    .bind(request.endpoint.address().to_string())
    .bind(i32::from(request.endpoint.port()))
    .bind(request.operator_id)
    .execute(&mut *tx)
    .await?;
    commit(tx, ConfigureError::Database, ConfigureError::Indeterminate).await
}

/// Makes this the deployment's current execution configuration. An identical retry
/// succeeds and writes nothing. Runs as the control role.
///
/// Every approval of an earlier configuration that has not started stops being valid.
pub async fn configure_execution(
    pool: &PgPool,
    request: &ConfigureExecution,
) -> Result<(), ConfigureError> {
    let limits = StoredLimits::from_input(&request.limits).ok_or(ConfigureError::LimitsTooLarge)?;
    limits.validate().map_err(ConfigureError::InvalidLimits)?;

    let mut tx = begin(pool, request.operator_id).await?;
    match execution_matches_stored(&mut tx, request, &limits).await? {
        Some(true) => return Ok(()),
        Some(false) => return Err(ConfigureError::Conflict),
        None => {}
    }
    let limits_id = limits.insert(&mut tx).await?;
    sqlx::query(
        "INSERT INTO neoraptor.execution_config_revisions \
         (id, revision, worker_image_digest, fixture_image_digest, firewall_profile, \
          resource_limits_id, created_by, created_at) \
         SELECT $1, coalesce(max(revision), 0) + 1, $2, $3, $4, $5, $6, now() \
         FROM neoraptor.execution_config_revisions",
    )
    .bind(request.revision_id)
    .bind(request.worker_image.as_str())
    .bind(request.fixture_image.as_str())
    .bind(request.firewall_profile.as_str())
    .bind(limits_id)
    .bind(request.operator_id)
    .execute(&mut *tx)
    .await?;
    commit(tx, ConfigureError::Database, ConfigureError::Indeterminate).await
}

/// Starts a transaction for an active operator. Configurations are recorded one at a
/// time, so each gets the next revision.
async fn begin(
    pool: &PgPool,
    operator_id: Uuid,
) -> Result<Transaction<'static, Postgres>, ConfigureError> {
    let mut tx = begin_write(pool).await?;
    if !lock_active_operator(&mut tx, operator_id).await? {
        return Err(ConfigureError::OperatorNotActive);
    }
    lock(&mut tx, LockClass::Configuration, None).await?;
    Ok(tx)
}

/// Whether the stored revision is identical; `None` if the ID is unused.
async fn fixture_matches_stored(
    conn: &mut PgConnection,
    request: &ConfigureFixture,
) -> Result<Option<bool>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT fixture_key = $2 AND endpoint_ipv4 = $3::inet AND endpoint_port = $4 \
                AND created_by = $5 \
         FROM neoraptor.fixture_config_revisions WHERE id = $1",
    )
    .bind(request.revision_id)
    .bind(request.fixture_key.as_str())
    .bind(request.endpoint.address().to_string())
    .bind(i32::from(request.endpoint.port()))
    .bind(request.operator_id)
    .fetch_optional(conn)
    .await
}

/// Whether the stored revision is identical; `None` if the ID is unused.
async fn execution_matches_stored(
    conn: &mut PgConnection,
    request: &ConfigureExecution,
    limits: &StoredLimits,
) -> Result<Option<bool>, sqlx::Error> {
    let stored: Option<(bool, Uuid)> = sqlx::query_as(
        "SELECT worker_image_digest = $2 AND fixture_image_digest = $3 \
                AND firewall_profile = $4 AND created_by = $5, resource_limits_id \
         FROM neoraptor.execution_config_revisions WHERE id = $1",
    )
    .bind(request.revision_id)
    .bind(request.worker_image.as_str())
    .bind(request.fixture_image.as_str())
    .bind(request.firewall_profile.as_str())
    .bind(request.operator_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((same, limits_id)) = stored else {
        return Ok(None);
    };
    Ok(Some(
        same && StoredLimits::load(conn, limits_id).await? == *limits,
    ))
}
