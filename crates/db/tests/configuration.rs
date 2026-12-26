//! Gate A: recording the deployment's configuration
//! (docs/m1-protocol.md#recording-configuration).

mod common;

use common::{
    Phases, TestEnv, commit_acknowledgement_losing_control_pool, insert_limits,
    seed_deployment_identity, seed_operator, sqlstate, start_env, until_waiting,
};
use neoraptor::config::{FirewallProfile, FixtureEndpoint, ImageDigest};
use neoraptor::domain::{FixtureKey, ResourceLimitsError, ResourceLimitsInput};
use neoraptor_db::StorageError;
use neoraptor_db::admission::{StartRequest, StartResult, start_run};
use neoraptor_db::approval::{ApproveRequest, ProposeRequest, approve_request, propose_request};
use neoraptor_db::configuration::{
    ConfigureError, ConfigureExecution, ConfigureFixture, configure_execution, configure_fixture,
};
use neoraptor_db::policy::{CreatePolicy, create_policy};
use neoraptor_db::runs::{CreateRun, create_run};
use sqlx::AssertSqlSafe;
use std::net::Ipv4Addr;
use std::time::{Duration, SystemTime};
use uuid::Uuid;

struct Ctx {
    env: TestEnv,
    operator_id: Uuid,
}

fn endpoint(last: u8, port: u16) -> FixtureEndpoint {
    FixtureEndpoint::try_new(Ipv4Addr::new(10, 0, 0, last), port).expect("endpoint")
}

fn image(digit: char) -> ImageDigest {
    ImageDigest::try_new(format!("sha256:{}", digit.to_string().repeat(64))).expect("digest")
}

fn profile(name: &str) -> FirewallProfile {
    FirewallProfile::try_new(name).expect("profile")
}

fn key(name: &str) -> FixtureKey {
    FixtureKey::try_new(name).expect("key")
}

const LIMITS: ResourceLimitsInput = ResourceLimitsInput {
    execution_runtime: Duration::from_secs(15),
    connect_timeout: Duration::from_secs(2),
    response_header_bytes: 32 * 1024,
    artifact_capture_bytes: 10 * 1024 * 1024,
    run_capture_bytes: 100 * 1024 * 1024,
    worker_memory_bytes: 256 * 1024 * 1024,
    worker_cpu_cores: 1,
    worker_processes: 32,
    writable_temp_bytes: 16 * 1024 * 1024,
};

type StoredFixture = (i32, String, String, i32, Uuid);
type StoredExecution = (i32, String, String, String, i32, Uuid);

impl Ctx {
    async fn new() -> Self {
        let env = start_env().await;
        let operator_id = seed_operator(&env).await;
        Self { env, operator_id }
    }

    fn fixture(&self) -> ConfigureFixture {
        ConfigureFixture {
            revision_id: Uuid::now_v7(),
            operator_id: self.operator_id,
            fixture_key: key("shop"),
            endpoint: endpoint(5, 8080),
        }
    }

    fn execution(&self) -> ConfigureExecution {
        ConfigureExecution {
            revision_id: Uuid::now_v7(),
            operator_id: self.operator_id,
            worker_image: image('a'),
            fixture_image: image('b'),
            firewall_profile: profile("default"),
            limits: LIMITS,
        }
    }

    async fn store_fixture(&self, request: &ConfigureFixture) -> Result<(), ConfigureError> {
        configure_fixture(&self.env.control, request).await
    }

    async fn store_execution(&self, request: &ConfigureExecution) -> Result<(), ConfigureError> {
        configure_execution(&self.env.control, request).await
    }

    async fn fixtures(&self) -> Vec<StoredFixture> {
        sqlx::query_as(
            "SELECT revision, fixture_key, host(endpoint_ipv4), endpoint_port, created_by \
             FROM neoraptor.fixture_config_revisions ORDER BY revision",
        )
        .fetch_all(&self.env.control)
        .await
        .expect("fixtures")
    }

    async fn executions(&self) -> Vec<StoredExecution> {
        sqlx::query_as(
            "SELECT e.revision, e.worker_image_digest, e.fixture_image_digest, \
                    e.firewall_profile, l.worker_processes, e.created_by \
             FROM neoraptor.execution_config_revisions e \
             JOIN neoraptor.resource_limits l ON l.id = e.resource_limits_id ORDER BY e.revision",
        )
        .fetch_all(&self.env.control)
        .await
        .expect("executions")
    }

    async fn rows(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM neoraptor.fixture_config_revisions) \
                  + (SELECT count(*) FROM neoraptor.execution_config_revisions) \
                  + (SELECT count(*) FROM neoraptor.resource_limits)",
        )
        .fetch_one(&self.env.control)
        .await
        .expect("count rows")
    }
}

/// Everything the control service must record before a start, without a direct
/// insert. Only the operator and the deployment identity come from bootstrap.
#[tokio::test]
async fn commands_alone_take_a_new_deployment_to_an_accepted_start() {
    let ctx = Ctx::new().await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&ctx.env).await;
    let (pool, operator_id) = (&ctx.env.control, ctx.operator_id);
    ctx.store_fixture(&ctx.fixture()).await.expect("fixture");
    ctx.store_execution(&ctx.execution())
        .await
        .expect("execution");

    let [run_id, policy_revision_id, request_id, approval_id] = [(); 4].map(|()| Uuid::now_v7());
    let run = CreateRun {
        run_id,
        operator_id,
        tenant_id,
        engagement_id,
    };
    create_run(pool, &run).await.expect("run");
    let policy = CreatePolicy {
        policy_revision_id,
        run_id,
        operator_id,
        fixture_key: key("shop"),
        valid_from: SystemTime::now() - Duration::from_secs(60),
        valid_until: SystemTime::now() + Duration::from_secs(3600),
        limits: LIMITS,
    };
    create_policy(pool, &policy).await.expect("policy");
    let request = ProposeRequest {
        request_id,
        run_id,
        operator_id,
        fixture_key: key("shop"),
    };
    propose_request(pool, &request).await.expect("request");
    let approval = ApproveRequest {
        approval_id,
        run_id,
        request_id,
        policy_revision_id,
        operator_id,
    };
    approve_request(pool, &approval, SystemTime::now)
        .await
        .expect("approval");
    let start = StartRequest {
        operator_id,
        run_id,
        request_id,
        approval_id,
        idempotency_key: "key",
    };
    let started = start_run(pool, &start, SystemTime::now)
        .await
        .expect("start");
    assert!(matches!(started, StartResult::Accepted { .. }));
}

#[tokio::test]
async fn each_configuration_is_the_next_revision_even_with_earlier_content() {
    let ctx = Ctx::new().await;
    let by = ctx.operator_id;
    for last in [5, 6, 5] {
        let request = ConfigureFixture {
            endpoint: endpoint(last, 8080),
            ..ctx.fixture()
        };
        ctx.store_fixture(&request).await.expect("fixture");
    }
    let stored = |revision, address: &str| {
        let (key, address) = ("shop".to_string(), address.to_string());
        (revision, key, address, 8080, by)
    };
    assert_eq!(
        ctx.fixtures().await,
        [
            stored(1, "10.0.0.5"),
            stored(2, "10.0.0.6"),
            stored(3, "10.0.0.5")
        ]
    );

    for worker in ['a', 'c', 'a'] {
        let request = ConfigureExecution {
            worker_image: image(worker),
            ..ctx.execution()
        };
        ctx.store_execution(&request).await.expect("execution");
    }
    let stored = |revision, worker| {
        let digest = |digit| image(digit).as_str().to_string();
        let profile = "default".to_string();
        (revision, digest(worker), digest('b'), profile, 32, by)
    };
    assert_eq!(
        ctx.executions().await,
        [stored(1, 'a'), stored(2, 'c'), stored(3, 'a')]
    );
}

#[tokio::test]
async fn an_identical_retry_writes_nothing_and_a_reused_id_conflicts() {
    let ctx = Ctx::new().await;
    let (fixture, execution) = (ctx.fixture(), ctx.execution());
    ctx.store_fixture(&fixture).await.expect("fixture");
    ctx.store_execution(&execution).await.expect("execution");
    ctx.store_fixture(&ctx.fixture()).await.expect("later");
    ctx.store_execution(&ctx.execution()).await.expect("later");
    let operator_id = seed_operator(&ctx.env).await;
    let before = ctx.rows().await;
    ctx.store_fixture(&fixture).await.expect("fixture retry");
    ctx.store_execution(&execution)
        .await
        .expect("execution retry");

    let same = || fixture.clone();
    for request in [
        ConfigureFixture {
            operator_id,
            ..same()
        },
        ConfigureFixture {
            fixture_key: key("other"),
            ..same()
        },
        ConfigureFixture {
            endpoint: endpoint(6, 8080),
            ..same()
        },
        ConfigureFixture {
            endpoint: endpoint(5, 8081),
            ..same()
        },
    ] {
        let err = ctx.store_fixture(&request).await.unwrap_err();
        assert!(matches!(err, ConfigureError::Conflict), "{err}");
    }
    let same = || execution.clone();
    for request in [
        ConfigureExecution {
            operator_id,
            ..same()
        },
        ConfigureExecution {
            worker_image: image('c'),
            ..same()
        },
        ConfigureExecution {
            fixture_image: image('c'),
            ..same()
        },
        ConfigureExecution {
            firewall_profile: profile("other"),
            ..same()
        },
        ConfigureExecution {
            limits: ResourceLimitsInput {
                worker_processes: 31,
                ..LIMITS
            },
            ..same()
        },
    ] {
        let err = ctx.store_execution(&request).await.unwrap_err();
        assert!(matches!(err, ConfigureError::Conflict), "{err}");
    }
    assert_eq!(ctx.rows().await, before);
}

#[tokio::test]
async fn invalid_limits_are_refused() {
    let ctx = Ctx::new().await;
    let with = |limits| ConfigureExecution {
        limits,
        ..ctx.execution()
    };
    let zero = with(ResourceLimitsInput {
        worker_processes: 0,
        ..LIMITS
    });
    let err = ctx.store_execution(&zero).await.unwrap_err();
    assert!(
        matches!(
            err,
            ConfigureError::InvalidLimits(ResourceLimitsError::ZeroWorkerProcesses)
        ),
        "{err}"
    );
    let huge = with(ResourceLimitsInput {
        worker_memory_bytes: u64::MAX,
        ..LIMITS
    });
    let err = ctx.store_execution(&huge).await.unwrap_err();
    assert!(matches!(err, ConfigureError::LimitsTooLarge), "{err}");
    assert_eq!(ctx.rows().await, 0);
}

#[tokio::test]
async fn a_deactivated_operator_can_configure_nothing() {
    let ctx = Ctx::new().await;
    sqlx::query("UPDATE neoraptor.operators SET active = false")
        .execute(&ctx.env.migrator)
        .await
        .expect("deactivate");
    let err = ctx.store_fixture(&ctx.fixture()).await.unwrap_err();
    assert!(matches!(err, ConfigureError::OperatorNotActive), "{err}");
    let err = ctx.store_execution(&ctx.execution()).await.unwrap_err();
    assert!(matches!(err, ConfigureError::OperatorNotActive), "{err}");
    assert_eq!(ctx.rows().await, 0);
}

#[tokio::test]
async fn concurrent_configurations_all_succeed_with_their_own_revision() {
    let ctx = Ctx::new().await;
    let mut hold = ctx.env.control.begin().await.expect("begin");
    sqlx::query("SELECT pg_advisory_xact_lock(8, 0)")
        .execute(&mut *hold)
        .await
        .expect("hold the configuration lock");
    let tasks = [(); 3].map(|()| {
        let (pool, request) = (ctx.env.control.clone(), ctx.fixture());
        tokio::spawn(async move { configure_fixture(&pool, &request).await })
    });
    until_waiting(&ctx.env, 3, || tasks.iter().any(|t| t.is_finished())).await;
    hold.commit().await.expect("release");
    for task in tasks {
        task.await.expect("task").expect("configure");
    }
    let revisions: Vec<_> = ctx.fixtures().await.into_iter().map(|f| f.0).collect();
    assert_eq!(revisions, [1, 2, 3]);
}

#[tokio::test]
async fn a_lost_commit_is_indeterminate_and_a_retry_is_safe() {
    let ctx = Ctx::new().await;
    let lossy =
        async || commit_acknowledgement_losing_control_pool(&ctx.env, Phases::start()).await;
    let fixture = ctx.fixture();
    let err = configure_fixture(&lossy().await, &fixture)
        .await
        .unwrap_err();
    assert!(
        matches!(err, ConfigureError::Storage(StorageError::Indeterminate(_))),
        "{err}"
    );
    ctx.store_fixture(&fixture).await.expect("retry");

    let execution = ctx.execution();
    let err = configure_execution(&lossy().await, &execution)
        .await
        .unwrap_err();
    assert!(
        matches!(err, ConfigureError::Storage(StorageError::Indeterminate(_))),
        "{err}"
    );
    ctx.store_execution(&execution).await.expect("retry");
    assert_eq!(ctx.rows().await, 3);
}

/// The database holds the same rules as the domain, whatever code writes the row.
/// Above all, no public address can become a target.
#[tokio::test]
async fn the_database_refuses_an_invalid_configuration() {
    let ctx = Ctx::new().await;
    let limits_id = insert_limits(&ctx.env.control, &[]).await.expect("limits");
    let fixture = |address: &str, port: &str| {
        format!(
            "INSERT INTO neoraptor.fixture_config_revisions \
             (id, revision, fixture_key, endpoint_ipv4, endpoint_port, created_by, created_at) \
             SELECT gen_random_uuid(), 1, 'shop', '{address}', {port}, id, now() \
             FROM neoraptor.operators"
        )
    };
    let execution = |worker: &str, profile: &str| {
        format!(
            "INSERT INTO neoraptor.execution_config_revisions \
             (id, revision, worker_image_digest, fixture_image_digest, firewall_profile, \
              resource_limits_id, created_by, created_at) \
             SELECT gen_random_uuid(), 1, '{worker}', 'sha256:' || repeat('0', 64), '{profile}', \
                    '{limits_id}', id, now() \
             FROM neoraptor.operators"
        )
    };
    let digest = image('a');
    let mut refused = vec![
        fixture("10.0.0.5", "0"),
        fixture("10.0.0.5", "65536"),
        execution("worker:latest", "default"),
        execution(&digest.as_str().to_uppercase(), "default"),
        execution(digest.as_str(), ""),
        execution(digest.as_str(), "--privileged"),
    ];
    for address in [
        "8.8.8.8",
        "127.0.0.1",
        "169.254.169.254",
        "172.32.0.1",
        "192.169.0.1",
        "0.0.0.0",
        "10.0.0.0/24",
        "::1",
        "::ffff:10.0.0.5",
    ] {
        refused.push(fixture(address, "8080"));
    }
    for sql in refused {
        // Test values only.
        let err = sqlx::query(AssertSqlSafe(sql.clone()))
            .execute(&ctx.env.control)
            .await
            .expect_err(&sql);
        assert_eq!(sqlstate(&err), "23514", "{sql}: {err}");
    }
    for sql in [
        fixture("172.31.255.1", "65535"),
        execution(digest.as_str(), "default"),
    ] {
        sqlx::query(AssertSqlSafe(sql.clone()))
            .execute(&ctx.env.control)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
}
