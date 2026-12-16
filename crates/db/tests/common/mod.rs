//! Shared test fixtures. Every test file starts its own disposable
//! PostgreSQL 18 (alpine, pinned by digest; docs/m1-protocol.md's recorded
//! image) container, applies the real migration, and connects as the
//! actual application roles with real logins — never as a superuser once
//! assertions begin.
#![allow(dead_code)]

use sqlx::PgPool;
use testcontainers_modules::{
    postgres::Postgres,
    testcontainers::{ContainerAsync, ImageExt, core::IntoContainerPort, runners::AsyncRunner},
};
use uuid::Uuid;

pub const TEST_PASSWORD: &str = "neoraptor-test-only";

/// Held for the test's lifetime; the container is removed on drop.
pub struct TestEnv {
    pub container: ContainerAsync<Postgres>,
    pub control: PgPool,
    pub broker: PgPool,
    pub ingestion: PgPool,
    /// The container's own superuser connection. Stands in for the
    /// migration/owner role: use it only for setup (migrations, test-only
    /// role passwords, seeding bootstrap-only rows), never for an assertion
    /// under test.
    pub migrator: PgPool,
}

pub async fn start_env() -> TestEnv {
    let container = Postgres::default()
        .with_tag_and_digest(
            "18-alpine",
            "sha256:5a7b763f3942d5a6fb42d1d966db8b86de69dfb6ebe7a95670231bc110622a9d",
        )
        .start()
        .await
        .expect("start disposable postgres:18-alpine container");
    let host = container.get_host().await.expect("container host");
    let port = container
        .get_host_port_ipv4(5432.tcp())
        .await
        .expect("container port");
    let base = format!("postgres://postgres:postgres@{host}:{port}/postgres");

    let migrator = PgPool::connect(&base)
        .await
        .expect("connect as migrator (container superuser)");

    sqlx::migrate!("./migrations")
        .run(&migrator)
        .await
        .expect("run neoraptor migrations");

    for role in [
        neoraptor_db::roles::CONTROL,
        neoraptor_db::roles::BROKER,
        neoraptor_db::roles::INGESTION,
    ] {
        let stmt = format!("ALTER ROLE {role} WITH LOGIN PASSWORD '{TEST_PASSWORD}'");
        sqlx::query(&stmt)
            .execute(&migrator)
            .await
            .unwrap_or_else(|e| panic!("set test password for {role}: {e}"));
    }

    let connect_as = |role: &str| {
        let url = format!("postgres://{role}:{TEST_PASSWORD}@{host}:{port}/postgres");
        PgPool::connect_lazy(&url).expect("build lazy per-role pool")
    };

    TestEnv {
        control: connect_as(neoraptor_db::roles::CONTROL),
        broker: connect_as(neoraptor_db::roles::BROKER),
        ingestion: connect_as(neoraptor_db::roles::INGESTION),
        migrator,
        container,
    }
}

/// Bootstrap tooling's job in production, under its own administrative
/// role; a test fixture here via the migrator connection, since no
/// application role is ever granted INSERT on `operators`.
pub async fn seed_operator(env: &TestEnv) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO neoraptor.operators (id, identity_name, active, created_at) \
         VALUES ($1, $2, true, now())",
    )
    .bind(id)
    .bind(format!("operator-{id}"))
    .execute(&env.migrator)
    .await
    .expect("seed operator");
    id
}

/// Bootstrap tooling's job in production; a test fixture here via the
/// migrator connection, since no application role is ever granted INSERT on
/// `deployment_identity`.
pub async fn seed_deployment_identity(env: &TestEnv) -> (Uuid, Uuid) {
    let tenant_id = Uuid::now_v7();
    let engagement_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO neoraptor.deployment_identity (id, tenant_id, engagement_id, created_at) \
         VALUES (1, $1, $2, now())",
    )
    .bind(tenant_id)
    .bind(engagement_id)
    .execute(&env.migrator)
    .await
    .expect("seed deployment_identity");
    (tenant_id, engagement_id)
}

/// Inserted through `neoraptor_control`, the role the privilege matrix
/// actually grants INSERT on `runs` to — this is also this helper's own
/// positive control.
pub async fn seed_run(
    env: &TestEnv,
    operator_id: Uuid,
    tenant_id: Uuid,
    engagement_id: Uuid,
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO neoraptor.runs (id, tenant_id, engagement_id, created_by, created_at) \
         VALUES ($1, $2, $3, $4, now())",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(engagement_id)
    .bind(operator_id)
    .execute(&env.control)
    .await
    .expect("seed run as neoraptor_control");
    id
}

/// Every identifier needed to reach a legitimate `execution_attempts` row,
/// chained through the composite foreign keys the migration enforces
/// (probe_requests -> approvals -> execution_attempts, with approvals also
/// bound to a real scope_policies/fixture_config_revisions/
/// execution_config_revisions triple). Seeded through `neoraptor_control`,
/// the role actually granted INSERT on each of these tables.
pub struct AttemptChain {
    pub request_id: Uuid,
    pub approval_id: Uuid,
    pub attempt_id: Uuid,
}

pub async fn seed_attempt_chain(env: &TestEnv, run_id: Uuid, operator_id: Uuid) -> AttemptChain {
    let fixture_config_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO neoraptor.fixture_config_revisions \
         (id, revision, fixture_key, endpoint_ipv4, endpoint_port, config_digest, created_by, created_at) \
         VALUES ($1, $2, 'fixture', '127.0.0.1', 8080, $3, $4, now())",
    )
    .bind(fixture_config_id)
    .bind(rand_revision())
    .bind(Uuid::now_v7().to_string())
    .bind(operator_id)
    .execute(&env.control)
    .await
    .expect("seed fixture_config_revision");

    let execution_config_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO neoraptor.execution_config_revisions \
         (id, revision, worker_image_digest, fixture_image_digest, firewall_profile, \
          resource_limits, config_digest, created_by, created_at) \
         VALUES ($1, $2, 'sha256:0', 'sha256:0', 'default', '{}'::jsonb, $3, $4, now())",
    )
    .bind(execution_config_id)
    .bind(rand_revision())
    .bind(Uuid::now_v7().to_string())
    .bind(operator_id)
    .execute(&env.control)
    .await
    .expect("seed execution_config_revision");

    let policy_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO neoraptor.scope_policies \
         (id, run_id, revision, fixture_config_revision_id, execution_config_revision_id, \
          policy_document, valid_from, valid_until, created_by, created_at) \
         VALUES ($1, $2, 1, $3, $4, '{}'::jsonb, now() - interval '1 minute', now() + interval '1 hour', $5, now())",
    )
    .bind(policy_id)
    .bind(run_id)
    .bind(fixture_config_id)
    .bind(execution_config_id)
    .bind(operator_id)
    .execute(&env.control)
    .await
    .expect("seed scope_policy");

    let request_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO neoraptor.probe_requests \
         (id, run_id, schema_version, fixture_key, normalized_request_data, created_by, created_at) \
         VALUES ($1, $2, 1, 'fixture', '{}'::jsonb, $3, now())",
    )
    .bind(request_id)
    .bind(run_id)
    .bind(operator_id)
    .execute(&env.control)
    .await
    .expect("seed probe_request");

    let approval_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO neoraptor.approvals \
         (id, run_id, request_id, policy_revision_id, fixture_config_revision_id, \
          execution_config_revision_id, operator_id, approved_at, resource_limits) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, now(), '{}'::jsonb)",
    )
    .bind(approval_id)
    .bind(run_id)
    .bind(request_id)
    .bind(policy_id)
    .bind(fixture_config_id)
    .bind(execution_config_id)
    .bind(operator_id)
    .execute(&env.control)
    .await
    .expect("seed approval");

    let attempt_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO neoraptor.execution_attempts \
         (id, run_id, request_id, approval_id, attempt_number, created_by, created_at) \
         VALUES ($1, $2, $3, $4, 1, $5, now())",
    )
    .bind(attempt_id)
    .bind(run_id)
    .bind(request_id)
    .bind(approval_id)
    .bind(operator_id)
    .execute(&env.control)
    .await
    .expect("seed execution_attempt");

    AttemptChain {
        request_id,
        approval_id,
        attempt_id,
    }
}

fn rand_revision() -> i32 {
    (Uuid::now_v7().as_u128() % 1_000_000_000) as i32
}

/// The PostgreSQL SQLSTATE a caller actually got, or `"<no db error>"` if
/// the error was not a database error at all (a distinct failure worth
/// surfacing, not hiding behind a generic message).
pub fn sqlstate(err: &sqlx::Error) -> String {
    match err {
        sqlx::Error::Database(db_err) => db_err
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "<db error with no code>".to_string()),
        other => format!("<not a database error: {other}>"),
    }
}
