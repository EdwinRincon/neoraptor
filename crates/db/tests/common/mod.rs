//! Shared test fixtures. Every test file starts its own disposable
//! PostgreSQL 18 (alpine, pinned by digest; docs/m1-protocol.md's recorded
//! image) container, applies the real migration, and connects as the
//! actual application roles with real logins — never as a superuser once
//! assertions begin.
#![allow(dead_code)]

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgConnection, PgPool, Transaction};
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use testcontainers_modules::{
    postgres::Postgres,
    testcontainers::{ContainerAsync, ImageExt, core::IntoContainerPort, runners::AsyncRunner},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

pub const TEST_PASSWORD: &str = "neoraptor-test-only";
/// The broker that every environment starts with.
pub const SEEDED_EPOCH: &str = "1";
pub const SEEDED_HOST: &str = "test-host";

/// Held for the test's lifetime; the container is removed on drop.
pub struct TestEnv {
    pub container: ContainerAsync<Postgres>,
    pub control: PgPool,
    /// Connects as the seeded broker, epoch [`SEEDED_EPOCH`], for tests that write with
    /// their own SQL.
    pub broker: PgPool,
    pub ingestion: PgPool,
    /// The container's own superuser connection. Stands in for the
    /// migration/owner role: use it only for setup (migrations, test-only
    /// role passwords, seeding bootstrap-only rows), never for an assertion
    /// under test.
    pub migrator: PgPool,
}

/// Containers tried before a test gives up on getting a database.
const CONTAINER_ATTEMPTS: usize = 3;

/// Starts a container that answers on its published port, and returns it with that
/// host and port.
///
/// Docker Desktop occasionally publishes no port, or one that refuses every
/// connection for the container's whole life, while the server inside is healthy.
/// Waiting does not help, so the container is replaced. Nothing under test has run yet, so this
/// cannot hide a failure of the code.
async fn start_reachable_postgres() -> (ContainerAsync<Postgres>, String) {
    let mut failures = Vec::new();
    for _ in 0..CONTAINER_ATTEMPTS {
        let started = Postgres::default()
            .with_tag_and_digest(
                "18-alpine",
                "sha256:5a7b763f3942d5a6fb42d1d966db8b86de69dfb6ebe7a95670231bc110622a9d",
            )
            .start()
            .await;
        let container = match started {
            Ok(container) => container,
            Err(e) => {
                failures.push(format!("start: {e:?}"));
                continue;
            }
        };
        let host = container.get_host().await.expect("container host");
        let port = match container.get_host_port_ipv4(5432.tcp()).await {
            Ok(port) => port,
            Err(e) => {
                failures.push(format!("port: {e:?}"));
                continue;
            }
        };
        let address = format!("{host}:{port}");
        // The pool retries a refused connection until this timeout.
        let answered = PgPoolOptions::new()
            .acquire_timeout(Duration::from_secs(5))
            .connect(&superuser_url(&address))
            .await;
        match answered {
            Ok(pool) => {
                pool.close().await;
                return (container, address);
            }
            Err(e) => failures.push(format!("connect to {address}: {e:?}")),
        }
    }
    panic!("no reachable postgres:18-alpine container: {failures:#?}");
}

fn superuser_url(address: &str) -> String {
    format!("postgres://postgres:postgres@{address}/postgres")
}

/// An environment whose roles default to `REPEATABLE READ`, under which reading
/// after a lock wait is stale. A command must pass whatever the default is.
pub async fn start_env() -> TestEnv {
    start_env_with_isolation("repeatable read").await
}

/// An environment for tests that write with their own SQL, under PostgreSQL's
/// usual default.
pub async fn start_raw_sql_env() -> TestEnv {
    start_env_with_isolation("read committed").await
}

async fn start_env_with_isolation(default_isolation: &str) -> TestEnv {
    let (container, address) = start_reachable_postgres().await;
    let migrator = PgPool::connect(&superuser_url(&address))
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
        // ALTER ROLE takes no bind parameters; both values are constants.
        let stmt = format!("ALTER ROLE {role} WITH LOGIN PASSWORD '{TEST_PASSWORD}'");
        sqlx::query(AssertSqlSafe(stmt))
            .execute(&migrator)
            .await
            .unwrap_or_else(|e| panic!("set test password for {role}: {e}"));
    }

    let connect_as = |role: &str, default_isolation: &str| {
        let options: PgConnectOptions =
            format!("postgres://{role}:{TEST_PASSWORD}@{address}/postgres")
                .parse()
                .expect("parse per-role URL");
        PgPool::connect_lazy_with(options.options([
            ("default_transaction_isolation", default_isolation),
            ("neoraptor.broker_epoch", SEEDED_EPOCH),
        ]))
    };

    // Broker writes are refused at any stricter level.
    let broker = connect_as(neoraptor_db::roles::BROKER, "read committed");
    sqlx::query(
        "INSERT INTO neoraptor.broker_instances (id, deployment_id, host_identity, started_at) \
         VALUES ($1, $2, $3, now())",
    )
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7())
    .bind(SEEDED_HOST)
    .execute(&broker)
    .await
    .expect("seed a broker");

    TestEnv {
        control: connect_as(neoraptor_db::roles::CONTROL, default_isolation),
        broker,
        ingestion: connect_as(neoraptor_db::roles::INGESTION, default_isolation),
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

/// Capture limit of a run stored by [`seed_run`].
pub const SEEDED_CAPTURE_LIMIT: i64 = 100;

/// A run with its accounting and `run_created` at sequence 1, inserted through
/// `neoraptor_control`, the role the privilege matrix actually grants INSERT
/// to — this is also this helper's own positive control.
pub async fn seed_run(
    env: &TestEnv,
    operator_id: Uuid,
    tenant_id: Uuid,
    engagement_id: Uuid,
) -> Uuid {
    let id = Uuid::now_v7();
    let mut tx = env.control.begin().await.expect("begin");
    insert_run_row(&mut tx, id, operator_id, tenant_id, engagement_id).await;
    insert_accounting_row(&mut tx, id).await;
    insert_first_event(&mut tx, id, operator_id, "run_created")
        .await
        .expect("seed run_created");
    tx.commit().await.expect("seed run as neoraptor_control");
    id
}

/// Only the `runs` row, which cannot be committed on its own.
pub async fn insert_run_row(
    conn: &mut PgConnection,
    id: Uuid,
    operator_id: Uuid,
    tenant_id: Uuid,
    engagement_id: Uuid,
) {
    sqlx::query(
        "INSERT INTO neoraptor.runs (id, tenant_id, engagement_id, created_by, created_at) \
         VALUES ($1, $2, $3, $4, now())",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(engagement_id)
    .bind(operator_id)
    .execute(conn)
    .await
    .expect("insert run row");
}

pub async fn insert_accounting_row(conn: &mut PgConnection, run_id: Uuid) {
    sqlx::query(
        "INSERT INTO neoraptor.run_capture_accounting \
         (run_id, capture_limit, reserved_bytes, retained_bytes, updated_at) \
         VALUES ($1, $2, 0, 0, now())",
    )
    .bind(run_id)
    .bind(SEEDED_CAPTURE_LIMIT)
    .execute(conn)
    .await
    .expect("insert accounting row");
}

/// Records operator event `kind` at sequence 1.
pub async fn insert_first_event(
    conn: &mut PgConnection,
    run_id: Uuid,
    operator_id: Uuid,
    kind: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO neoraptor.run_events \
         (id, run_id, event_sequence, schema_version, kind, actor, actor_operator_id, \
          actor_reference, payload, recorded_at) \
         VALUES ($1, $2, 1, 1, $3::neoraptor.event_kind, 'operator', $4, 'test', \
                 '{}'::jsonb, now())",
    )
    .bind(Uuid::now_v7())
    .bind(run_id)
    .bind(kind)
    .bind(operator_id)
    .execute(conn)
    .await
    .map(|_| ())
}

/// Valid limits, by `resource_limits` column.
pub const LIMITS: [(&str, i64); 9] = [
    ("execution_runtime_ms", 30_000),
    ("connect_timeout_ms", 5_000),
    ("response_header_bytes", 16_384),
    ("artifact_capture_bytes", 1_048_576),
    ("run_capture_bytes", 4_194_304),
    ("worker_memory_bytes", 268_435_456),
    ("worker_cpu_cores", 1),
    ("worker_processes", 16),
    ("writable_temp_bytes", 1_048_576),
];

/// Stores [`LIMITS`] with `overrides` applied by column; `None` is NULL.
pub async fn insert_limits(
    pool: &PgPool,
    overrides: &[(&str, Option<i64>)],
) -> Result<Uuid, sqlx::Error> {
    let columns = LIMITS.map(|(column, _)| column).join(", ");
    let sql = format!(
        "INSERT INTO neoraptor.resource_limits (id, {columns}) \
         VALUES ($1, $2::bigint, $3::bigint, $4::bigint, $5::bigint, $6::bigint, $7::bigint, \
                 $8::bigint, $9::bigint, $10::bigint)"
    );
    let id = Uuid::now_v7();
    // Only the constant column names of `LIMITS` are formatted in; values are bound.
    let mut query = sqlx::query(AssertSqlSafe(sql)).bind(id);
    for (column, default) in LIMITS {
        let value = overrides
            .iter()
            .find(|(name, _)| *name == column)
            .map_or(Some(default), |(_, value)| *value);
        query = query.bind(value);
    }
    query.execute(pool).await?;
    Ok(id)
}

/// Stores an execution configuration that references `limits_id`.
pub async fn seed_execution_config(env: &TestEnv, operator_id: Uuid, limits_id: Uuid) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO neoraptor.execution_config_revisions \
         (id, revision, worker_image_digest, fixture_image_digest, firewall_profile, \
          resource_limits_id, created_by, created_at) \
         VALUES ($1, $2, 'sha256:' || repeat('0', 64), 'sha256:' || repeat('0', 64), \
                 'default', $3, $4, now())",
    )
    .bind(id)
    .bind(rand_revision())
    .bind(limits_id)
    .bind(operator_id)
    .execute(&env.control)
    .await
    .expect("seed execution_config_revision");
    id
}

/// Returns once `count` backends wait on a lock, or `done` already holds.
pub async fn until_waiting(env: &TestEnv, count: i64, done: impl Fn() -> bool) {
    while !done() {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock'",
        )
        .fetch_one(&env.migrator)
        .await
        .expect("read pg_stat_activity");
        if waiting >= count {
            return;
        }
    }
}

/// Holds one advisory lock (docs/m1-protocol.md, lock classes). `key` is `None` for a
/// deployment-wide lock.
pub async fn hold_lock(
    env: &TestEnv,
    class: i32,
    key: Option<Uuid>,
) -> Transaction<'static, sqlx::Postgres> {
    let mut hold = env.migrator.begin().await.expect("begin");
    sqlx::query("SELECT pg_advisory_xact_lock($1, coalesce(hashtext($2::text), 0))")
        .bind(class)
        .bind(key)
        .execute(&mut *hold)
        .await
        .expect("hold an advisory lock");
    hold
}

/// Stops every write to `table`, for writes that take no advisory lock.
pub async fn hold_table(
    env: &TestEnv,
    table: &'static str,
) -> Transaction<'static, sqlx::Postgres> {
    let mut hold = env.migrator.begin().await.expect("begin");
    // A table name cannot be a bind parameter; `'static` keeps it a literal.
    sqlx::query(AssertSqlSafe(format!(
        "LOCK TABLE neoraptor.{table} IN SHARE MODE"
    )))
    .execute(&mut *hold)
    .await
    .expect("hold a table");
    hold
}

/// Runs two commands that certainly overlap: `hold` is released only once both wait
/// for it. Joining them alone is not enough, because the first can finish while the
/// second is still connecting.
pub async fn overlapping<A, B>(
    env: &TestEnv,
    hold: Transaction<'static, sqlx::Postgres>,
    a: impl Future<Output = A>,
    b: impl Future<Output = B>,
) -> (A, B) {
    let mut both = pin!(async { tokio::join!(a, b) });
    tokio::select! {
        _ = &mut both => panic!("the commands did not wait"),
        waiting = tokio::time::timeout(Duration::from_secs(30), until_waiting(env, 2, || false)) => {
            waiting.expect("only one command waited");
        }
    }
    hold.rollback().await.expect("release");
    both.await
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

/// A request with its approval, ready to start.
pub struct ApprovedRequest {
    pub request_id: Uuid,
    pub approval_id: Uuid,
}

pub async fn seed_approved_request(
    env: &TestEnv,
    run_id: Uuid,
    operator_id: Uuid,
) -> ApprovedRequest {
    seed_approved_request_with(env, run_id, operator_id, &[]).await
}

/// `approved` overrides the approval's limits; the policy and configuration
/// keep the defaults.
pub async fn seed_approved_request_with(
    env: &TestEnv,
    run_id: Uuid,
    operator_id: Uuid,
    approved: &[(&str, Option<i64>)],
) -> ApprovedRequest {
    let limits_id = insert_limits(&env.control, &[]).await.expect("seed limits");
    let approved_limits_id = insert_limits(&env.control, approved)
        .await
        .expect("seed approved limits");
    let fixture_config_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO neoraptor.fixture_config_revisions \
         (id, revision, fixture_key, endpoint_ipv4, endpoint_port, created_by, created_at) \
         VALUES ($1, $2, 'fixture', '10.0.0.5', 8080, $3, now())",
    )
    .bind(fixture_config_id)
    .bind(rand_revision())
    .bind(operator_id)
    .execute(&env.control)
    .await
    .expect("seed fixture_config_revision");

    let execution_config_id = seed_execution_config(env, operator_id, limits_id).await;

    let policy_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO neoraptor.scope_policies \
         (id, run_id, revision, fixture_config_revision_id, execution_config_revision_id, \
          resource_limits_id, valid_from, valid_until, created_by, created_at) \
         VALUES ($1, $2, 1, $3, $4, $5, now() - interval '1 minute', now() + interval '1 hour', $6, now())",
    )
    .bind(policy_id)
    .bind(run_id)
    .bind(fixture_config_id)
    .bind(execution_config_id)
    .bind(limits_id)
    .bind(operator_id)
    .execute(&env.control)
    .await
    .expect("seed scope_policy");

    let request_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO neoraptor.probe_requests \
         (id, run_id, schema_version, fixture_key, created_by, created_at) \
         VALUES ($1, $2, 1, 'fixture', $3, now())",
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
          execution_config_revision_id, operator_id, approved_at, resource_limits_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, now(), $8)",
    )
    .bind(approval_id)
    .bind(run_id)
    .bind(request_id)
    .bind(policy_id)
    .bind(fixture_config_id)
    .bind(execution_config_id)
    .bind(operator_id)
    .bind(approved_limits_id)
    .execute(&env.control)
    .await
    .expect("seed approval");

    ApprovedRequest {
        request_id,
        approval_id,
    }
}

pub async fn seed_attempt_chain(env: &TestEnv, run_id: Uuid, operator_id: Uuid) -> AttemptChain {
    seed_attempt_chain_with(env, run_id, operator_id, &[]).await
}

/// `approved` overrides the approval's limits.
pub async fn seed_attempt_chain_with(
    env: &TestEnv,
    run_id: Uuid,
    operator_id: Uuid,
    approved: &[(&str, Option<i64>)],
) -> AttemptChain {
    let ApprovedRequest {
        request_id,
        approval_id,
    } = seed_approved_request_with(env, run_id, operator_id, approved).await;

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

/// Records everything that must accompany a finalized artifact: its event at
/// `sequence`, the link to it, and the attempt's observation with its event.
pub async fn record_finalization(
    conn: &mut PgConnection,
    artifact_id: Uuid,
    sequence: i64,
) -> Result<(), sqlx::Error> {
    let (finalized, observed) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO neoraptor.run_events \
         (id, run_id, event_sequence, schema_version, kind, actor, actor_reference, attempt_id, \
          payload, recorded_at) \
         SELECT $1, run_id, $3, 1, 'artifact_finalized', 'worker_report', 'test', attempt_id, \
                jsonb_strip_nulls(jsonb_build_object( \
                  'artifact_id', id, 'completeness', capture_completeness, \
                  'reason', capture_reason_code, 'http_status', http_status, \
                  'retained_bytes', retained_bytes, 'max_retained_bytes', max_retained_bytes, \
                  'digest', retained_digest)), now() \
         FROM neoraptor.evidence_artifacts WHERE id = $2",
    )
    .bind(finalized)
    .bind(artifact_id)
    .bind(sequence)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO neoraptor.artifact_event_links \
         (run_id, artifact_id, event_id, link_kind, created_at) \
         SELECT run_id, id, $1, 'artifact_finalized', now() \
         FROM neoraptor.evidence_artifacts WHERE id = $2",
    )
    .bind(finalized)
    .bind(artifact_id)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO neoraptor.run_events \
         (id, run_id, event_sequence, schema_version, kind, actor, actor_reference, attempt_id, \
          payload, recorded_at) \
         SELECT $1, run_id, $3, 1, 'observation_recorded', 'worker_report', 'test', attempt_id, \
                jsonb_strip_nulls(jsonb_build_object( \
                  'availability', capture_completeness, 'reason', capture_reason_code, \
                  'artifact_id', id)), now() \
         FROM neoraptor.evidence_artifacts WHERE id = $2",
    )
    .bind(observed)
    .bind(artifact_id)
    .bind(sequence + 1)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO neoraptor.attempt_observations \
         (id, run_id, attempt_id, availability, reason_code, artifact_id, event_id, recorded_at) \
         SELECT $1, run_id, attempt_id, capture_completeness::text::neoraptor.observation_availability, \
                capture_reason_code, id, $3, now() \
         FROM neoraptor.evidence_artifacts WHERE id = $2",
    )
    .bind(Uuid::now_v7())
    .bind(artifact_id)
    .bind(observed)
    .execute(conn)
    .await
    .map(|_| ())
}

/// Records the run's next event.
pub async fn next_event<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    run_id: Uuid,
    kind: &str,
    actor: &str,
    attempt_id: Uuid,
    payload: &str,
) {
    sqlx::query(
        "INSERT INTO neoraptor.run_events \
         (id, run_id, event_sequence, schema_version, kind, actor, actor_reference, \
          attempt_id, payload, recorded_at) \
         SELECT $1, $2, max(event_sequence) + 1, 1, $3::neoraptor.event_kind, \
                $4::neoraptor.actor_kind, 'test', $5, $6::jsonb, now() \
         FROM neoraptor.run_events WHERE run_id = $2",
    )
    .bind(Uuid::now_v7())
    .bind(run_id)
    .bind(kind)
    .bind(actor)
    .bind(attempt_id)
    .bind(payload)
    .execute(executor)
    .await
    .unwrap_or_else(|e| panic!("record {kind}: {e}"));
}

/// The claim that admission creates with an attempt.
pub async fn reserve_claim(env: &TestEnv, attempt_id: Uuid) {
    sqlx::query(
        "INSERT INTO neoraptor.execution_claims \
         (attempt_id, launch_progress, worker_identity, reserved_at, updated_at) \
         VALUES ($1, 'reserved', $2, now(), now())",
    )
    .bind(attempt_id)
    .bind(Uuid::now_v7())
    .execute(&env.control)
    .await
    .expect("reserve a claim");
}

/// The seeded broker claims the attempt.
pub async fn claim(env: &TestEnv, attempt_id: Uuid) {
    let run_id =
        sqlx::query_scalar("SELECT run_id FROM neoraptor.execution_attempts WHERE id = $1")
            .bind(attempt_id)
            .fetch_one(&env.broker)
            .await
            .expect("the attempt's run");
    next_event(
        &env.broker,
        run_id,
        "execution_claimed",
        "broker",
        attempt_id,
        "{}",
    )
    .await;
    let claimed = sqlx::query(
        "UPDATE neoraptor.execution_claims \
         SET launch_progress = 'claimed', updated_at = now(), \
             broker_instance_id = (SELECT id FROM neoraptor.broker_instances WHERE epoch = 1) \
         WHERE attempt_id = $1",
    )
    .bind(attempt_id)
    .execute(&env.broker)
    .await
    .expect("claim");
    assert_eq!(claimed.rows_affected(), 1);
}

/// A transaction that states the epoch, for a broker's own SQL.
pub async fn begin_as(
    env: &TestEnv,
    epoch: &neoraptor_db::broker::BrokerEpoch,
) -> Transaction<'static, sqlx::Postgres> {
    let mut tx = env.broker.begin().await.expect("begin");
    sqlx::query("SELECT set_config('neoraptor.broker_epoch', $1, true)")
        .bind(epoch.number().to_string())
        .execute(&mut *tx)
        .await
        .expect("state the epoch");
    tx
}

/// Records a permitted launch. Its command belongs to launch authorization.
pub async fn authorize_launch(
    env: &TestEnv,
    epoch: &neoraptor_db::broker::BrokerEpoch,
    run_id: Uuid,
    attempt_id: Uuid,
) {
    let mut tx = begin_as(env, epoch).await;
    next_event(
        &mut *tx,
        run_id,
        "launch_authorized",
        "broker",
        attempt_id,
        "{}",
    )
    .await;
    sqlx::query(
        "UPDATE neoraptor.execution_claims SET launch_progress = 'launch_authorized' \
         WHERE attempt_id = $1",
    )
    .bind(attempt_id)
    .execute(&mut *tx)
    .await
    .expect("authorize the launch");
    tx.commit().await.expect("commit");
}

/// The broker claims the attempt, and finds no worker and nothing left to clean up.
pub async fn confirm_cleanup(env: &TestEnv, attempt_id: Uuid) {
    claim(env, attempt_id).await;
    sqlx::query(
        "UPDATE neoraptor.execution_claims \
         SET worker_end = 'absent', cleanup_confirmed_at = now(), updated_at = now() \
         WHERE attempt_id = $1",
    )
    .bind(attempt_id)
    .execute(&env.broker)
    .await
    .expect("confirm cleanup");
}

/// Ends an attempt that never launched, and releases its slot.
pub async fn end_unlaunched_attempt(env: &TestEnv, run_id: Uuid, attempt_id: Uuid) {
    next_event(
        &env.broker,
        run_id,
        "attempt_outcome_recorded",
        "broker",
        attempt_id,
        r#"{"outcome":"not_started","reason":"cancelled"}"#,
    )
    .await;
    confirm_cleanup(env, attempt_id).await;
    let released = neoraptor_db::slot::release_slot(&env.control, attempt_id).await;
    assert_eq!(
        released.expect("release"),
        neoraptor_db::slot::Released::Now
    );
}

fn rand_revision() -> i32 {
    (Uuid::now_v7().as_u128() % 1_000_000_000) as i32
}

/// A `neoraptor_control` pool whose connections pass through a TCP proxy
/// that loses the commit acknowledgement: once the client sends `COMMIT`,
/// the proxy forwards it, waits for the server's reply, discards it, and
/// closes the client connection. The server has committed; the client only
/// sees the connection drop.
pub async fn commit_acknowledgement_losing_control_pool(env: &TestEnv, t: Phases) -> PgPool {
    commit_acknowledgement_losing_pool(env, neoraptor_db::roles::CONTROL, t).await
}

/// The same for any role.
pub async fn commit_acknowledgement_losing_pool(env: &TestEnv, role: &str, t: Phases) -> PgPool {
    let host = env.container.get_host().await.expect("container host");
    let port = env
        .container
        .get_host_port_ipv4(5432.tcp())
        .await
        .expect("container port");
    let proxy_port = spawn_commit_dropping_proxy(format!("{host}:{port}"), t).await;
    let url = format!(
        "postgres://{role}:{TEST_PASSWORD}@127.0.0.1:{proxy_port}/postgres?sslmode=disable"
    );
    PgPoolOptions::new()
        .max_connections(1)
        .connect_lazy(&url)
        .expect("build proxied pool")
}

/// Starts the commit-acknowledgement-losing proxy in front of `upstream` and
/// returns its local port. A failed upstream connect closes only that client
/// connection and is logged; the proxy keeps accepting, so the client's own
/// retry behavior decides the outcome and the failure stays visible.
pub async fn spawn_commit_dropping_proxy(upstream: String, t: Phases) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test proxy");
    let port = listener.local_addr().expect("proxy address").port();
    tokio::spawn(async move {
        let mut connection = 0_u32;
        loop {
            let client = match listener.accept().await {
                Ok((client, _)) => client,
                Err(e) => {
                    t.mark(format!("proxy: accept failed, accept loop ends: {e}"));
                    return;
                }
            };
            connection += 1;
            t.mark(format!("proxy #{connection}: client accepted"));
            let server = match TcpStream::connect(&upstream).await {
                Ok(server) => server,
                Err(e) => {
                    t.mark(format!(
                        "proxy #{connection}: upstream connect failed, closing client: {e}"
                    ));
                    continue;
                }
            };
            t.mark(format!("proxy #{connection}: upstream connected"));
            tokio::spawn(relay_losing_commit_acknowledgement(
                client, server, t, connection,
            ));
        }
    });
    port
}

/// Elapsed-time marks on stderr, to tell a slow or failing harness phase from
/// a failing proxy or a failing query. Shown for failures and with
/// `--nocapture`.
#[derive(Clone, Copy)]
pub struct Phases(std::time::Instant);

impl Phases {
    pub fn start() -> Self {
        Self(std::time::Instant::now())
    }

    pub fn mark(&self, what: impl std::fmt::Display) {
        eprintln!(
            "[{:>9.1} ms] {what}",
            self.0.elapsed().as_secs_f64() * 1000.0
        );
    }
}

async fn relay_losing_commit_acknowledgement(
    client: TcpStream,
    server: TcpStream,
    t: Phases,
    connection: u32,
) {
    // The whole statement with its terminator, so `READ COMMITTED` is not a match.
    const COMMIT: &[u8] = b"COMMIT\0";
    let (mut client_rx, mut client_tx) = client.into_split();
    let (mut server_rx, mut server_tx) = server.into_split();
    let commit_sent = Arc::new(AtomicBool::new(false));
    let marker = Arc::clone(&commit_sent);
    let upward = tokio::spawn(async move {
        let mut buf = [0_u8; 8192];
        // The last bytes of the previous read, so a marker split across two
        // reads is still found.
        let mut window: Vec<u8> = Vec::new();
        loop {
            let n = match client_rx.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => n,
            };
            window.extend_from_slice(&buf[..n]);
            if window.windows(COMMIT.len()).any(|w| w == COMMIT) {
                // Set before forwarding, so the reply is always discarded.
                marker.store(true, Ordering::SeqCst);
                t.mark(format!("proxy #{connection}: COMMIT seen, forwarding"));
            }
            let keep_from = window.len().saturating_sub(COMMIT.len() - 1);
            window.drain(..keep_from);
            if server_tx.write_all(&buf[..n]).await.is_err() {
                return;
            }
        }
    });
    let mut buf = [0_u8; 8192];
    loop {
        let n = match server_rx.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        if commit_sent.load(Ordering::SeqCst) {
            t.mark(format!(
                "proxy #{connection}: dropped {n}-byte server reply after COMMIT, closing client"
            ));
            break;
        }
        if client_tx.write_all(&buf[..n]).await.is_err() {
            t.mark(format!("proxy #{connection}: client write failed"));
            break;
        }
    }
    t.mark(format!("proxy #{connection}: relay ends"));
    upward.abort();
    drop(client_tx);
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
