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
    Superseded,
    Domain(AuthorizationDenial),
}

impl Denial {
    /// The stored `reason` code. Listed in the payload constraint on
    /// `run_events`.
    pub(crate) fn reason(self) -> &'static str {
        use ApprovalBindingError as Binding;
        match self {
            Self::Revoked => "policy_revoked",
            Self::Superseded => "policy_superseded",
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
            Denial::Superseded => Self::PolicySuperseded,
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

    let (policy_id, fixture_id, execution_id, approver): (Uuid, Uuid, Uuid, Uuid) = sqlx::query_as(
        "SELECT policy_revision_id, fixture_config_revision_id, \
                    execution_config_revision_id, operator_id \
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

    // The current policy is the run's highest revision; an approval of any
    // earlier revision no longer authorizes, revoked or not.
    let current: bool = sqlx::query_scalar(
        "SELECT p.revision = (SELECT max(revision) FROM neoraptor.scope_policies \
                              WHERE run_id = $1) \
         FROM neoraptor.scope_policies p WHERE p.id = $2 AND p.run_id = $1",
    )
    .bind(request.run_id)
    .bind(policy_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(StartError::Inconsistent)?;
    if !current {
        return Ok(evaluation(Err(Denial::Superseded)));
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
    let execution_config = ExecutionConfigRevision::new(
        domain_id(execution_id),
        load_limits(
            conn,
            "SELECT resource_limits AS l FROM neoraptor.execution_config_revisions WHERE id = $1",
            execution_id,
        )
        .await?,
    );
    let policy = load_policy(conn, request.run_id, policy_id).await?;
    let approved_limits = load_limits(
        conn,
        "SELECT resource_limits AS l FROM neoraptor.approvals WHERE id = $1",
        request.approval_id,
    )
    .await?;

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
    let (fixture_id, execution_id, from_us, until_us): (Uuid, Uuid, i64, i64) = sqlx::query_as(
        "SELECT fixture_config_revision_id, execution_config_revision_id, \
                (extract(epoch FROM valid_from) * 1000000)::bigint, \
                (extract(epoch FROM valid_until) * 1000000)::bigint \
         FROM neoraptor.scope_policies WHERE id = $1 AND run_id = $2",
    )
    .bind(policy_id)
    .bind(run_id)
    .fetch_one(&mut *conn)
    .await?;
    let limits = load_limits(
        conn,
        "SELECT policy_document -> 'resource_limits' AS l \
         FROM neoraptor.scope_policies WHERE id = $1",
        policy_id,
    )
    .await?;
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

type LimitColumns = (
    Option<bool>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
);

/// Reads the resource-limit document that `source` selects as `l`. A missing
/// or unknown field fails closed.
async fn load_limits(
    conn: &mut PgConnection,
    source: &'static str,
    id: Uuid,
) -> Result<ResourceLimits, StartError> {
    let sql = format!(
        "SELECT l - ARRAY['execution_runtime_ms', 'connect_timeout_ms', 'response_header_bytes', \
                          'artifact_capture_bytes', 'run_capture_bytes', 'worker_memory_bytes', \
                          'worker_cpu_cores', 'worker_processes', 'writable_temp_bytes'] = '{{}}', \
                (l ->> 'execution_runtime_ms')::bigint, (l ->> 'connect_timeout_ms')::bigint, \
                (l ->> 'response_header_bytes')::bigint, (l ->> 'artifact_capture_bytes')::bigint, \
                (l ->> 'run_capture_bytes')::bigint, (l ->> 'worker_memory_bytes')::bigint, \
                (l ->> 'worker_cpu_cores')::bigint, (l ->> 'worker_processes')::bigint, \
                (l ->> 'writable_temp_bytes')::bigint \
         FROM ({source}) AS document"
    );
    let (no_unknown, runtime, connect, header, artifact, run, memory, cpu, processes, temp): LimitColumns =
        sqlx::query_as(&sql).bind(id).fetch_one(conn).await?;
    if no_unknown != Some(true) {
        return Err(StartError::Inconsistent);
    }
    let number = |v: Option<i64>| {
        v.and_then(|v| u64::try_from(v).ok())
            .ok_or(StartError::Inconsistent)
    };
    let small = |v: Option<i64>| u32::try_from(number(v)?).map_err(|_| StartError::Inconsistent);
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
