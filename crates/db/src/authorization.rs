//! Loads an approved request from storage and lets the domain decide whether
//! it is authorized. No authorization rule lives in SQL.

use crate::admission::{StartError, StartRequest};
use neoraptor::domain::*;
use sqlx::PgConnection;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// A completed evaluation of one stored policy revision.
#[derive(Debug)]
pub(crate) struct Evaluation {
    pub policy_id: Uuid,
    pub fixture_config_id: Uuid,
    pub execution_config_id: Uuid,
    /// The evaluation time, in microseconds since the Unix epoch.
    pub evaluated_at_us: i64,
    pub verdict: Result<(), Denial>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Denial {
    Revoked,
    PolicySuperseded,
    FixtureConfigSuperseded,
    ExecutionConfigSuperseded,
    Domain(AuthorizationDenial),
}

impl Denial {
    /// The stored `reason` code. Listed in the payload constraint on
    /// `run_events`.
    pub(crate) fn reason(self) -> &'static str {
        use ApprovalBindingError as Binding;
        match self {
            Self::Revoked => "policy_revoked",
            Self::PolicySuperseded => "policy_superseded",
            Self::FixtureConfigSuperseded => "fixture_config_superseded",
            Self::ExecutionConfigSuperseded => "execution_config_superseded",
            Self::Domain(AuthorizationDenial::PolicyNotYetValid) => "policy_not_yet_valid",
            Self::Domain(AuthorizationDenial::PolicyExpired) => "policy_expired",
            Self::Domain(AuthorizationDenial::Binding(error)) => match error {
                Binding::RunMismatch => "run_mismatch",
                Binding::RequestMismatch => "request_mismatch",
                Binding::PolicyRevisionMismatch => "policy_revision_mismatch",
                Binding::FixtureConfigRevisionMismatch => "fixture_config_mismatch",
                Binding::ExecutionConfigRevisionMismatch => "execution_config_mismatch",
                Binding::FixtureKeyMismatch => "fixture_key_mismatch",
                Binding::ResourceLimitsExceeded => "resource_limits_exceeded",
            },
        }
    }
}

impl From<Denial> for StartError {
    fn from(denial: Denial) -> Self {
        match denial {
            Denial::Revoked => Self::Revoked,
            Denial::PolicySuperseded => Self::PolicySuperseded,
            Denial::FixtureConfigSuperseded => Self::FixtureConfigSuperseded,
            Denial::ExecutionConfigSuperseded => Self::ExecutionConfigSuperseded,
            Denial::Domain(denial) => Self::Denied(denial),
        }
    }
}

/// Evaluates `request` against its approval's policy revision at `now`. An
/// error means no evaluation was completed; it is never a denial.
pub(crate) async fn authorize(
    conn: &mut PgConnection,
    request: &StartRequest<'_>,
    now: SystemTime,
) -> Result<Evaluation, StartError> {
    // The stored time is the time evaluated: both have microsecond precision,
    // which is also the precision of the policy's validity bounds.
    let evaluated_at_us = now
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_micros()).ok())
        .ok_or(StartError::Inconsistent)?;
    let evaluated_at = timestamp(evaluated_at_us)?;

    let (policy_id, fixture_id, execution_id, approver, approved_limits_id): (
        Uuid,
        Uuid,
        Uuid,
        Uuid,
        Uuid,
    ) = sqlx::query_as(
        "SELECT policy_revision_id, fixture_config_revision_id, \
                    execution_config_revision_id, operator_id, resource_limits_id \
             FROM neoraptor.approvals WHERE id = $1 AND run_id = $2 AND request_id = $3",
    )
    .bind(request.approval_id)
    .bind(request.run_id)
    .bind(request.request_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(StartError::NotFound)?;
    let evaluation = |verdict| Evaluation {
        policy_id,
        fixture_config_id: fixture_id,
        execution_config_id: execution_id,
        evaluated_at_us,
        verdict,
    };

    let revoked: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM neoraptor.policy_revocations \
         WHERE run_id = $1 AND policy_revision_id = $2)",
    )
    .bind(request.run_id)
    .bind(policy_id)
    .fetch_one(&mut *conn)
    .await?;
    if revoked {
        return Ok(evaluation(Err(Denial::Revoked)));
    }

    if let Some(denial) = superseded(conn, request.run_id, policy_id).await? {
        return Ok(evaluation(Err(denial)));
    }

    let probe = load_probe_request(conn, request).await?;
    let fixture_key: String = sqlx::query_scalar(
        "SELECT fixture_key FROM neoraptor.fixture_config_revisions WHERE id = $1",
    )
    .bind(fixture_id)
    .fetch_one(&mut *conn)
    .await?;
    let fixture_config = FixtureConfigRevision::try_new(domain_id(fixture_id), fixture_key)
        .map_err(|_| StartError::Inconsistent)?;
    let execution_limits_id: Uuid = sqlx::query_scalar(
        "SELECT resource_limits_id FROM neoraptor.execution_config_revisions WHERE id = $1",
    )
    .bind(execution_id)
    .fetch_one(&mut *conn)
    .await?;
    let execution_config = ExecutionConfigRevision::new(
        domain_id(execution_id),
        load_limits(conn, execution_limits_id).await?,
    );
    let policy = load_policy(conn, request.run_id, policy_id).await?;
    let approved_limits = load_limits(conn, approved_limits_id).await?;

    let approval = match ApprovalBinding::try_new(
        domain_id(request.approval_id),
        domain_id(approver),
        &probe,
        &policy,
        &fixture_config,
        &execution_config,
        approved_limits,
    ) {
        Ok(approval) => approval,
        Err(error) => {
            let denial = Denial::Domain(AuthorizationDenial::Binding(error));
            return Ok(evaluation(Err(denial)));
        }
    };
    let decision = AuthorizationDecision::evaluate(
        AuthorizationInput {
            request: &probe,
            policy: &policy,
            fixture_config: &fixture_config,
            execution_config: &execution_config,
            approval: &approval,
        },
        evaluated_at,
    );
    Ok(evaluation(match decision.outcome() {
        AuthorizationOutcome::Allowed => Ok(()),
        AuthorizationOutcome::Denied(denial) => Err(Denial::Domain(denial)),
    }))
}

/// Whether a newer revision replaced the policy or a configuration it names. The
/// current revision is the highest: of the run's policies, of the configurations
/// for the same fixture, and of the execution configurations. An approval of an
/// earlier one no longer authorizes.
async fn superseded(
    conn: &mut PgConnection,
    run_id: Uuid,
    policy_id: Uuid,
) -> Result<Option<Denial>, StartError> {
    let (policy, fixture_config, execution_config): (bool, bool, bool) = sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM neoraptor.scope_policies n \
                        WHERE n.run_id = p.run_id AND n.revision > p.revision), \
                EXISTS (SELECT 1 FROM neoraptor.fixture_config_revisions n \
                        WHERE n.fixture_key = f.fixture_key AND n.revision > f.revision), \
                EXISTS (SELECT 1 FROM neoraptor.execution_config_revisions n \
                        WHERE n.revision > e.revision) \
         FROM neoraptor.scope_policies p \
         JOIN neoraptor.fixture_config_revisions f ON f.id = p.fixture_config_revision_id \
         JOIN neoraptor.execution_config_revisions e ON e.id = p.execution_config_revision_id \
         WHERE p.id = $1 AND p.run_id = $2",
    )
    .bind(policy_id)
    .bind(run_id)
    .fetch_optional(conn)
    .await?
    .ok_or(StartError::Inconsistent)?;
    Ok(if policy {
        Some(Denial::PolicySuperseded)
    } else if fixture_config {
        Some(Denial::FixtureConfigSuperseded)
    } else if execution_config {
        Some(Denial::ExecutionConfigSuperseded)
    } else {
        None
    })
}

fn domain_id<T: From<[u8; 16]>>(id: Uuid) -> T {
    T::from(id.into_bytes())
}

async fn load_probe_request(
    conn: &mut PgConnection,
    request: &StartRequest<'_>,
) -> Result<ProbeRequest, StartError> {
    let (version, fixture_key, method, fixed_path): (i32, String, String, String) = sqlx::query_as(
        "SELECT schema_version, fixture_key, method, fixed_path \
             FROM neoraptor.probe_requests WHERE id = $1 AND run_id = $2",
    )
    .bind(request.request_id)
    .bind(request.run_id)
    .fetch_one(conn)
    .await?;
    ProbeRequest::try_new(
        domain_id(request.request_id),
        domain_id(request.run_id),
        u32::try_from(version).map_err(|_| StartError::Inconsistent)?,
        fixture_key,
        &method,
        &fixed_path,
    )
    .map_err(|_| StartError::Inconsistent)
}

async fn load_policy(
    conn: &mut PgConnection,
    run_id: Uuid,
    policy_id: Uuid,
) -> Result<ScopePolicy, StartError> {
    let (fixture_id, execution_id, limits_id, from_us, until_us): (Uuid, Uuid, Uuid, i64, i64) =
        sqlx::query_as(
            "SELECT fixture_config_revision_id, execution_config_revision_id, resource_limits_id, \
                (extract(epoch FROM valid_from) * 1000000)::bigint, \
                (extract(epoch FROM valid_until) * 1000000)::bigint \
         FROM neoraptor.scope_policies WHERE id = $1 AND run_id = $2",
        )
        .bind(policy_id)
        .bind(run_id)
        .fetch_one(&mut *conn)
        .await?;
    let limits = load_limits(conn, limits_id).await?;
    ScopePolicy::try_new(
        domain_id(policy_id),
        domain_id(run_id),
        domain_id(fixture_id),
        domain_id(execution_id),
        timestamp(from_us)?,
        timestamp(until_us)?,
        limits,
    )
    .map_err(|_| StartError::Inconsistent)
}

fn timestamp(micros: i64) -> Result<SystemTime, StartError> {
    let micros = u64::try_from(micros).map_err(|_| StartError::Inconsistent)?;
    Ok(UNIX_EPOCH + Duration::from_micros(micros))
}

/// The `resource_limits` columns, in the order `load_limits` selects them.
type LimitColumns = (i64, i64, i64, i64, i64, i64, i32, i32, i64);

async fn load_limits(conn: &mut PgConnection, id: Uuid) -> Result<ResourceLimits, StartError> {
    let (runtime, connect, header, artifact, run, memory, cpu, processes, temp): LimitColumns =
        sqlx::query_as(
            "SELECT execution_runtime_ms, connect_timeout_ms, response_header_bytes, \
                    artifact_capture_bytes, run_capture_bytes, worker_memory_bytes, \
                    worker_cpu_cores, worker_processes, writable_temp_bytes \
             FROM neoraptor.resource_limits WHERE id = $1",
        )
        .bind(id)
        .fetch_one(conn)
        .await?;
    let number = |v: i64| u64::try_from(v).map_err(|_| StartError::Inconsistent);
    let small = |v: i32| u32::try_from(v).map_err(|_| StartError::Inconsistent);
    ResourceLimits::try_new(ResourceLimitsInput {
        execution_runtime: Duration::from_millis(number(runtime)?),
        connect_timeout: Duration::from_millis(number(connect)?),
        response_header_bytes: number(header)?,
        artifact_capture_bytes: number(artifact)?,
        run_capture_bytes: number(run)?,
        worker_memory_bytes: number(memory)?,
        worker_cpu_cores: small(cpu)?,
        worker_processes: small(processes)?,
        writable_temp_bytes: number(temp)?,
    })
    .map_err(|_| StartError::Inconsistent)
}
