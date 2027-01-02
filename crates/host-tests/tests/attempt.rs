//! Gate B: whole attempts on the supported host (docs/m1-protocol.md#broker-process), with
//! the installed fence, the execution network, the real Docker, and a real database.
//!
//! They need `CAP_NET_ADMIN`, and run one at a time. Stop any other broker first.
//!
//! ```sh
//! cargo test -p neoraptor-host-tests --test attempt --no-run
//! sudo systemd-run --pty --uid="$USER" -p AmbientCapabilities=CAP_NET_ADMIN \
//!     "$PWD/target/debug/deps/attempt-<hash>" --ignored --nocapture
//! ```
//!
//! No test waits for a guessed time to reach a point: the Docker proxy holds a request or
//! an answer, and a trigger that exists only in the test's database holds a write.

mod common;
#[path = "../../db/tests/common/mod.rs"]
mod db;
#[path = "../../broker/tests/common/docker_proxy.rs"]
mod docker_proxy;

use bollard::Docker;
use bollard::models::{ContainerInspectResponse, RestartPolicyNameEnum};
use common::{PROBE, ok, run, sh};
use db::{
    SEEDED_HOST, TestEnv, reserve_claim, seed_attempt_chain, seed_deployment_identity,
    seed_operator, seed_run, start_env,
};
use docker_proxy::{Action, CREATE, DockerProxy, REMOVE, START, STOP};
use neoraptor::domain::{CaptureReasonCode, ExecutionOutcome, NotStartedReason};
use neoraptor_broker::{
    ATTEMPT_LABEL, AttemptError, AttemptReport, Blocker, CleanupProblem, DEPLOYMENT_LABEL,
    EPOCH_LABEL, FenceCounter, NetworkProblem, StartConfig, StartedBroker, StopReason, start,
    worker_name,
};
use neoraptor_db::broker::{BrokerError, RegisterBroker, register_broker};
use neoraptor_db::evidence::{Unavailable, record_unavailable};
use neoraptor_db::slot::{Released, release_slot};
use neoraptor_db::stop::{RevocationReason, RevokePolicy, revoke_policy};
use sqlx::{AssertSqlSafe, ConnectOptions, Connection, PgConnection, PgPool};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;
use tokio::time::sleep;
use uuid::Uuid;

const DOCKER: &str = "/var/run/docker.sock";
const NETWORK: &str = "neoraptor-exec";
const TEST_LABEL: &str = "neoraptor-test";
const ARCHIVE: &str = concat!(env!("CARGO_TARGET_TMPDIR"), "/neoraptor-attempt-image.tar");

const APPROVED: &str = "10.213.77.2:80";
const OTHER_PORT: &str = "10.213.77.2:81";
/// What the probe exits with if nothing answers.
const NO_ANSWER: i32 = 3;

// What the workers do. An image contains its command, because the broker passes none.
const ENDS: &[&str] = &["connect", APPROVED];
const FAILS: &[&str] = &["fail"];
const HOLDS: &[&str] = &["hold", APPROVED];
const ENDS_WHEN_CUT: &[&str] = &["until-cut", APPROVED];

/// For a stop that Docker carries out after the worker ignored the signal.
const STOP_BUDGET: Duration = Duration::from_secs(5);
/// How long a failed check or write may last before the worker is stopped.
const LOST_AFTER: Duration = Duration::from_secs(2);
const WAIT_LIMIT: Duration = Duration::from_secs(30);

const COMPLETED: ExecutionOutcome = ExecutionOutcome::Completed;
const INTERRUPTED: ExecutionOutcome = ExecutionOutcome::Interrupted;
const UNKNOWN: ExecutionOutcome = ExecutionOutcome::Unknown;
const LAUNCH_FAILED: ExecutionOutcome =
    ExecutionOutcome::NotStarted(NotStartedReason::LaunchFailed);

// --- Environment -------------------------------------------------------------

/// The host has one fence and one execution network, so only one test runs at a time, also
/// when this program runs twice.
fn alone() -> File {
    let lock = File::create(concat!(env!("CARGO_TARGET_TMPDIR"), "/attempt.lock"));
    let lock = lock.expect("a lock file");
    lock.lock().expect("take the lock");
    lock
}

/// A test that was killed leaves its fixture, which would keep the fixed address.
fn remove_old_fixtures() {
    let label = format!("label={TEST_LABEL}");
    let network = format!("network={NETWORK}");
    let filters = ["--filter", &label, "--filter", &network];
    let listed = ok(
        "docker",
        &[&["ps", "--all", "--quiet"], &filters[..]].concat(),
    );
    for id in listed.split_whitespace() {
        ok("docker", &["rm", "--force", "--volumes", id]);
    }
}

/// One reserved attempt in a database of its own.
struct Records {
    env: TestEnv,
    operator: Uuid,
    run: Uuid,
    attempt: Uuid,
}

impl Records {
    async fn new() -> Self {
        let env = start_env().await;
        let operator = seed_operator(&env).await;
        let (project, target) = seed_deployment_identity(&env).await;
        let run = seed_run(&env, operator, project, target).await;
        let attempt = seed_attempt_chain(&env, run, operator).await.attempt_id;
        Self {
            env,
            operator,
            run,
            attempt,
        }
    }

    /// Every statement changes the only row: this database has one attempt.
    async fn approve(&self, fixture_image: &str, worker_image: &str) {
        self.sql(
            "UPDATE neoraptor.fixture_config_revisions \
             SET endpoint_ipv4 = '10.213.77.2', endpoint_port = 80",
        )
        .await;
        self.sql(&format!(
            "UPDATE neoraptor.execution_config_revisions \
             SET fixture_image_digest = '{fixture_image}', worker_image_digest = '{worker_image}'"
        ))
        .await;
    }

    /// Returns the name of the worker container.
    async fn reserve(&self) -> String {
        reserve_claim(&self.env, self.attempt).await;
        sqlx::query("UPDATE neoraptor.deployment_execution_slot SET active_attempt_id = $1")
            .bind(self.attempt)
            .execute(&self.env.control)
            .await
            .expect("occupy the slot");
        let identity = sqlx::query_scalar("SELECT worker_identity FROM neoraptor.execution_claims")
            .fetch_one(&self.env.migrator)
            .await
            .expect("the worker's identity");
        worker_name(identity)
    }

    async fn sql(&self, statement: &str) {
        sqlx::raw_sql(AssertSqlSafe(statement.to_owned()))
            .execute(&self.env.migrator)
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }

    async fn limit_runtime(&self, milliseconds: u32) {
        self.sql(&format!(
            "UPDATE neoraptor.resource_limits SET execution_runtime_ms = {milliseconds}, \
             connect_timeout_ms = LEAST(connect_timeout_ms, {milliseconds})"
        ))
        .await;
    }

    async fn revoke(&self) {
        let policy_revision_id =
            sqlx::query_scalar("SELECT policy_revision_id FROM neoraptor.approvals")
                .fetch_one(&self.env.migrator)
                .await
                .expect("the policy");
        let request = RevokePolicy {
            run_id: self.run,
            policy_revision_id,
            operator_id: self.operator,
            reason: RevocationReason::OperatorRequested,
        };
        let revoked = revoke_policy(&self.env.control, &request).await;
        revoked.expect("revoke");
    }

    async fn progress(&self) -> String {
        sqlx::query_scalar("SELECT launch_progress::text FROM neoraptor.execution_claims")
            .fetch_one(&self.env.migrator)
            .await
            .expect("the progress")
    }

    async fn is_cleaned_up(&self) -> bool {
        sqlx::query_scalar(
            "SELECT cleanup_confirmed_at IS NOT NULL FROM neoraptor.execution_claims",
        )
        .fetch_one(&self.env.migrator)
        .await
        .expect("the cleanup")
    }

    /// As recorded.
    async fn outcome(&self) -> Option<String> {
        sqlx::query_scalar(
            "SELECT concat_ws(' ', payload ->> 'outcome', payload ->> 'reason') \
             FROM neoraptor.run_events WHERE kind = 'attempt_outcome_recorded'",
        )
        .fetch_optional(&self.env.migrator)
        .await
        .expect("the outcome")
    }

    async fn hold_write(&self, write: Write) -> HeldWrite {
        HeldWrite::start(self, write).await
    }
}

/// A reserved attempt, and everything on the host that it needs.
struct Ctx {
    records: Records,
    /// Not through the proxy.
    docker: Docker,
    proxy: DockerProxy,
    deployment: Uuid,
    /// The worker container's name.
    worker: String,
    fixture: String,
    images: [String; 2],
    directory: PathBuf,
    // Last, so that the next test starts after everything else is gone.
    _alone: File,
}

impl Drop for Ctx {
    fn drop(&mut self) {
        let labels = [
            format!("label={TEST_LABEL}={}", self.deployment),
            format!("label={DEPLOYMENT_LABEL}={}", self.deployment),
        ];
        for label in labels {
            let listed = run("docker", &["ps", "--all", "--quiet", "--filter", &label]);
            let ids = common::text(&listed.stdout);
            for id in ids.split_whitespace() {
                let _ = run("docker", &["rm", "--force", "--volumes", id]);
            }
        }
        let _ = run(
            "nft",
            &["flush", "set", "bridge", "neoraptor_fence", "open"],
        );
        for image in &self.images {
            let _ = run("docker", &["image", "rm", "--force", image]);
        }
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

impl Ctx {
    async fn new(worker: &[&str]) -> Self {
        let alone = alone();
        assert!(
            run("nft", &["list", "table", "bridge", "neoraptor_fence"])
                .status
                .success(),
            "no CAP_NET_ADMIN (see the top of attempt.rs), or the fence is not loaded"
        );
        assert!(
            run("docker", &["network", "inspect", NETWORK])
                .status
                .success(),
            "the network {NETWORK} does not exist: install the host setup"
        );
        sh("nft flush set bridge neoraptor_fence open");
        remove_old_fixtures();

        let deployment = Uuid::now_v7();
        let directory = std::env::temp_dir().join(format!("neoraptor-test-{deployment}"));
        std::fs::create_dir(&directory).expect("a directory");
        let proxy = DockerProxy::start(&directory.join("proxy.sock"));
        let docker = Docker::connect_with_unix(DOCKER, 60, bollard::API_DEFAULT_VERSION)
            .expect("connect to Docker");

        let records = Records::new().await;
        let images = ["fixture", "worker"].map(|role| format!("neoraptor-test-{role}:local"));
        let fixture = format!("neoraptor-test-fixture-{deployment}");
        let mut ctx = Self {
            records,
            docker,
            proxy,
            deployment,
            worker: String::new(),
            fixture,
            images,
            directory,
            _alone: alone,
        };
        write_archive();
        let fixture_image = import(&ctx.images[0], &["echo", "80", "81"]);
        let worker_image = import(&ctx.images[1], worker);
        ctx.start_fixture().await;
        ctx.records.approve(&fixture_image, &worker_image).await;
        ctx.worker = ctx.records.reserve().await;
        ctx
    }

    async fn start_fixture(&self) {
        ok(
            "docker",
            &[
                "run",
                "--detach",
                "--name",
                &self.fixture,
                "--label",
                &format!("{TEST_LABEL}={}", self.deployment),
                "--read-only",
                "--cap-drop=ALL",
                "--security-opt=no-new-privileges",
                "--network",
                &format!("name={NETWORK},ip=10.213.77.2,mac-address=02:6e:65:6f:00:02"),
                &self.images[0],
            ],
        );
        until("the fixture is ready", async || {
            ok("docker", &["logs", &self.fixture]).contains("ready")
        })
        .await;
    }

    /// A started broker without a blocker. It reaches Docker through the proxy.
    async fn broker(&self) -> StartedBroker {
        let broker = start_broker(
            &self.records.env.broker,
            self.deployment,
            &self.directory.join("lock"),
            self.proxy.socket(),
        )
        .await;
        assert_eq!(broker.blockers(), [], "the host is not ready");
        broker
    }

    /// Runs the attempt beside the test, which may then block its own thread.
    async fn launch(&self) -> Attempt {
        let broker = self.broker().await;
        self.launch_with(broker)
    }

    fn launch_with(&self, mut broker: StartedBroker) -> Attempt {
        let pool = self.records.env.broker.clone();
        Attempt(tokio::spawn(async move {
            let result = broker.run_next(&pool).await;
            (broker, result)
        }))
    }

    async fn inspect(&self) -> Option<ContainerInspectResponse> {
        match self.docker.inspect_container(&self.worker, None).await {
            Ok(found) => Some(found),
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 404, ..
            }) => None,
            Err(error) => panic!("inspect: {error}"),
        }
    }

    async fn is_running(&self) -> bool {
        let found = self.inspect().await.and_then(|found| found.state);
        found.is_some_and(|state| state.running == Some(true))
    }

    async fn until_running(&self) {
        until("the worker runs", async || self.is_running().await).await;
    }

    /// Returns when it was first seen stopped or removed.
    async fn until_stopped(&self) -> Instant {
        until("the worker is stopped", async || !self.is_running().await).await;
        Instant::now()
    }

    /// Running, and recorded as such.
    async fn until_started(&self) {
        self.until_running().await;
        until("the start is recorded", async || {
            self.records.progress().await == "worker_started"
        })
        .await;
    }

    async fn worker_process(&self) -> i64 {
        let found = self.inspect().await.and_then(|found| found.state);
        let process = found.and_then(|state| state.pid).expect("a process");
        assert!(process > 0, "the worker does not run");
        process
    }

    /// Waits for an established connection in the worker's own network.
    async fn until_connected(&self) {
        let connections = format!("/proc/{}/net/tcp", self.worker_process().await);
        until("the worker is connected", async || {
            let listed = std::fs::read_to_string(&connections).unwrap_or_default();
            let mut states = listed
                .lines()
                .filter_map(|line| line.split_whitespace().nth(3));
            states.any(|state| state == "01")
        })
        .await;
    }

    fn has_containers(&self) -> bool {
        let label = format!("label={DEPLOYMENT_LABEL}={}", self.deployment);
        let listed = ok("docker", &["ps", "--all", "--quiet", "--filter", &label]);
        !listed.trim().is_empty()
    }

    /// The recorded outcome, no container, a closed fence, and a finished claim.
    async fn assert_finished(&self, outcome: &str) {
        assert_eq!(self.records.outcome().await.as_deref(), Some(outcome));
        assert!(!self.has_containers(), "a container is left");
        assert!(fence_is_closed(), "the fence is open");
        assert!(
            self.records.is_cleaned_up().await,
            "the claim is unfinished"
        );
    }
}

/// An attempt that runs beside the test.
struct Attempt(JoinHandle<(StartedBroker, Result<Option<AttemptReport>, AttemptError>)>);

impl Drop for Attempt {
    fn drop(&mut self) {
        // After a failed test, the broker must not work on during the cleanup.
        self.0.abort();
    }
}

impl Attempt {
    async fn end(mut self) -> (StartedBroker, Result<Option<AttemptReport>, AttemptError>) {
        (&mut self.0).await.expect("the broker does not panic")
    }

    /// For an attempt that ends with a report and leaves nothing wrong.
    async fn report(self) -> AttemptReport {
        let (broker, result) = self.end().await;
        assert_eq!(broker.blockers(), [], "{result:?}");
        result.expect("no error").expect("an attempt")
    }
}

async fn start_broker(pool: &PgPool, deployment: Uuid, lock: &Path, socket: &str) -> StartedBroker {
    let config = StartConfig {
        deployment_id: deployment,
        host_identity: SEEDED_HOST,
        lock_path: lock,
        docker_socket: socket,
    };
    start(pool, &config).await.expect("start")
}

async fn until(what: &str, condition: impl AsyncFn() -> bool) {
    let asked = Instant::now();
    while !condition().await {
        assert!(asked.elapsed() < WAIT_LIMIT, "not in time: {what}");
        sleep(Duration::from_millis(20)).await;
    }
}

fn fence_is_closed() -> bool {
    !sh("nft list set bridge neoraptor_fence open").contains("elements")
}

async fn assert_refused(broker: &mut StartedBroker, pool: &PgPool) {
    let refused = broker.run_next(pool).await;
    assert!(
        matches!(refused, Err(AttemptError::DispatchDisabled)),
        "{refused:?}"
    );
}

// --- Images ------------------------------------------------------------------

/// Only the probe and its libraries.
fn write_archive() {
    let mut files = vec![PROBE.to_owned()];
    files.extend(
        ok("ldd", &[PROBE])
            .split_whitespace()
            .filter(|word| word.starts_with('/'))
            .map(str::to_owned),
    );
    files.sort();
    files.dedup();
    let mut args = vec![
        "--create",
        "--dereference",
        "--absolute-names",
        "--transform=s|^.*/net-probe$|net-probe|",
        "--transform=s|^/||",
        "--file",
        ARCHIVE,
    ];
    args.extend(files.iter().map(String::as_str));
    ok("tar", &args);
}

/// Returns the digest of an image that runs the probe with `arguments`.
fn import(name: &str, arguments: &[&str]) -> String {
    import_with(name, arguments, &[])
}

/// Like [`import`], with more Dockerfile instructions.
fn import_with(name: &str, arguments: &[&str], instructions: &[&str]) -> String {
    let arguments: Vec<String> = arguments.iter().map(|one| format!(r#""{one}""#)).collect();
    let command = format!(r#"CMD ["/net-probe",{}]"#, arguments.join(","));
    let mut import = vec!["import", "--change", &command];
    import.extend(instructions.iter().flat_map(|one| ["--change", *one]));
    import.extend([ARCHIVE, name]);
    ok("docker", &import);
    let digest = ok("docker", &["image", "inspect", "--format", "{{.Id}}", name]);
    digest.trim().to_owned()
}

// --- Held writes -------------------------------------------------------------

/// A write of the broker that the database carries out only when the test lets it.
#[derive(Debug, Clone, Copy)]
enum Write {
    Progress(&'static str),
    WorkerEnd,
    Cleanup,
}

impl Write {
    fn condition(self) -> String {
        match self {
            Self::Progress(step) => format!(
                "NEW.launch_progress = '{step}' AND OLD.launch_progress <> NEW.launch_progress"
            ),
            Self::WorkerEnd => "NEW.worker_end IS NOT NULL AND OLD.worker_end IS NULL".to_owned(),
            Self::Cleanup => {
                "NEW.cleanup_confirmed_at IS NOT NULL AND OLD.cleanup_confirmed_at IS NULL"
                    .to_owned()
            }
        }
    }
}

/// Holds the lock that the write waits for, until it is dropped or released.
struct HeldWrite {
    lock: PgConnection,
}

impl HeldWrite {
    async fn start(records: &Records, write: Write) -> Self {
        records
            .sql(&format!(
                "CREATE FUNCTION neoraptor.test_hold() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN \
                 IF {} THEN PERFORM pg_advisory_xact_lock(7331); END IF; \
                 RETURN NEW; \
             END $$; \
             CREATE TRIGGER test_hold BEFORE UPDATE ON neoraptor.execution_claims \
             FOR EACH ROW EXECUTE FUNCTION neoraptor.test_hold()",
                write.condition()
            ))
            .await;
        let options = records.env.migrator.connect_options();
        let mut lock = PgConnection::connect_with(&options).await.expect("connect");
        sqlx::query("SELECT pg_advisory_lock(7331)")
            .execute(&mut lock)
            .await
            .expect("take the lock");
        Self { lock }
    }

    /// The database process that waits with the write.
    async fn waiting(records: &Records) -> Option<i32> {
        sqlx::query_scalar(
            "SELECT pid FROM pg_locks \
             WHERE locktype = 'advisory' AND objid = 7331 AND NOT granted",
        )
        .fetch_optional(&records.env.migrator)
        .await
        .expect("the locks")
    }

    async fn until_waiting(records: &Records) {
        until("the write waits", async || {
            Self::waiting(records).await.is_some()
        })
        .await;
    }

    async fn release(self) {
        self.lock.close().await.expect("release the lock");
    }

    /// For a write whose client is gone. Without this it could still take effect.
    async fn cancel(self, records: &Records) {
        if let Some(process) = Self::waiting(records).await {
            // With the broker's role, because a role may end its own sessions.
            sqlx::query("SELECT pg_terminate_backend($1)")
                .bind(process)
                .execute(&records.env.broker)
                .await
                .expect("end the session");
        }
        until("the write is gone", async || {
            Self::waiting(records).await.is_none()
        })
        .await;
        self.release().await;
    }
}

// --- The worker's own end ----------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn a_worker_that_ends_is_completed() {
    let ctx = Ctx::new(ENDS).await;
    let report = ctx.launch().await.report().await;
    assert_eq!(report.attempt_id, ctx.records.attempt);
    assert_eq!((report.outcome, report.stopped), (COMPLETED, None));
    assert_eq!(report.suspicious, Some(Vec::new()));
    ctx.assert_finished("completed").await;

    let unavailable = Unavailable {
        run_id: ctx.records.run,
        attempt_id: ctx.records.attempt,
        reason: CaptureReasonCode::SourceUnavailable,
    };
    let recorded = record_unavailable(&ctx.records.env.ingestion, &unavailable).await;
    recorded.expect("ingestion can record the evidence");
    let released = release_slot(&ctx.records.env.control, ctx.records.attempt).await;
    assert_eq!(released.expect("release"), Released::Now);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn a_worker_that_fails_is_interrupted() {
    let ctx = Ctx::new(FAILS).await;
    let report = ctx.launch().await.report().await;
    assert_eq!((report.outcome, report.stopped), (INTERRUPTED, None));
    ctx.assert_finished("interrupted").await;
}

// --- Restrictions ------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn the_worker_has_the_required_restrictions() {
    let ctx = Ctx::new(HOLDS).await;
    let attempt = ctx.launch().await;
    ctx.until_running().await;
    let process = ctx.worker_process().await;
    let status = std::fs::read_to_string(format!("/proc/{process}/status")).expect("its status");
    let found = ctx.inspect().await.expect("the worker");
    ctx.records.revoke().await;
    attempt.report().await;

    let value = |name: &str| {
        let line = status.lines().find_map(|line| line.strip_prefix(name));
        line.expect(name).split_whitespace().collect::<Vec<_>>()
    };
    assert_eq!(value("Uid:"), ["65532"; 4]);
    assert_eq!(value("Gid:"), ["65532"; 4]);
    assert_eq!(value("CapEff:"), ["0000000000000000"]);
    assert_eq!(value("CapPrm:"), ["0000000000000000"]);
    assert_eq!(value("CapBnd:"), ["0000000000000000"]);
    assert_eq!(value("NoNewPrivs:"), ["1"]);
    assert_eq!(value("Seccomp:"), ["2"]);

    let approved = ok(
        "docker",
        &["image", "inspect", "--format", "{{.Id}}", &ctx.images[1]],
    );
    assert_eq!(found.image.as_deref(), Some(approved.trim()));
    let config = found.config.expect("the configuration");
    assert_eq!(config.image.as_deref(), Some(approved.trim()));
    let epoch: i64 = sqlx::query_scalar("SELECT max(epoch) FROM neoraptor.broker_instances")
        .fetch_one(&ctx.records.env.migrator)
        .await
        .expect("the epoch");
    let labels = [
        (DEPLOYMENT_LABEL, ctx.deployment.to_string()),
        (ATTEMPT_LABEL, ctx.records.attempt.to_string()),
        (EPOCH_LABEL, epoch.to_string()),
    ];
    let labels = labels.map(|(name, value)| (name.to_owned(), value));
    assert_eq!(config.labels, Some(labels.into()));
    let environment = config.env.unwrap_or_default();
    assert!(
        environment.iter().all(|one| one.starts_with("PATH=")),
        "{environment:?}"
    );
    assert_eq!(
        config.cmd.unwrap_or_default(),
        ["/net-probe", "hold", APPROVED]
    );
    assert_eq!(config.entrypoint.unwrap_or_default(), Vec::<String>::new());
    let mounts = found.mounts.unwrap_or_default();
    assert!(
        mounts
            .iter()
            .all(|mount| mount.typ.as_deref() == Some("tmpfs")),
        "{mounts:?}"
    );
    let networks = found.network_settings.and_then(|all| all.networks);
    let networks: Vec<String> = networks.unwrap_or_default().into_keys().collect();
    assert_eq!(networks, [NETWORK]);

    let host = found.host_config.expect("the host configuration");
    assert_eq!(host.readonly_rootfs, Some(true));
    assert_eq!(host.privileged, Some(false));
    assert_eq!(host.cap_drop, Some(vec!["ALL".to_owned()]));
    assert_eq!(host.cap_add.unwrap_or_default(), Vec::<String>::new());
    assert_eq!(
        host.security_opt,
        Some(vec!["no-new-privileges".to_owned()])
    );
    assert_eq!(host.network_mode.as_deref(), Some(NETWORK));
    assert_eq!(host.ipc_mode.as_deref(), Some("none"));
    assert_eq!(host.binds.unwrap_or_default(), Vec::<String>::new());
    assert!(host.devices.unwrap_or_default().is_empty());
    assert!(host.port_bindings.unwrap_or_default().is_empty());
    assert_eq!(host.publish_all_ports, Some(false));
    let restart = host.restart_policy.and_then(|policy| policy.name);
    assert_eq!(restart, Some(RestartPolicyNameEnum::NO));
    let log = host.log_config.and_then(|log| log.typ);
    assert_eq!(log.as_deref(), Some("none"));
    assert_eq!(host.auto_remove, Some(false));
    for (namespace, mode) in [
        ("pid", host.pid_mode),
        ("uts", host.uts_mode),
        ("user", host.userns_mode),
    ] {
        assert_eq!(mode.unwrap_or_default(), "", "the {namespace} namespace");
    }
    // The approved limits of the seeded configuration.
    assert_eq!(host.memory, Some(256 * 1024 * 1024));
    assert_eq!(host.memory_swap, host.memory, "no swap");
    assert_eq!(host.nano_cpus, Some(1_000_000_000));
    assert_eq!(host.pids_limit, Some(16));
    let temporary = "rw,noexec,nosuid,nodev,size=1048576".to_owned();
    assert_eq!(host.tmpfs, Some([("/tmp".to_owned(), temporary)].into()));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn the_worker_reaches_only_the_approved_port() {
    let ctx = Ctx::new(HOLDS).await;
    let attempt = ctx.launch().await;
    ctx.until_running().await;
    let connect = |container: &str, address: &str| {
        let command = ["exec", container, "/net-probe", "connect", address];
        run("docker", &command).status.code()
    };
    assert_eq!(connect(&ctx.worker, APPROVED), Some(0));
    assert_eq!(connect(&ctx.worker, OTHER_PORT), Some(NO_ANSWER));
    // So the fence blocked it: the fixture does listen there.
    assert_eq!(connect(&ctx.fixture, OTHER_PORT), Some(0));
    ctx.records.revoke().await;

    let report = attempt.report().await;
    let suspicious = report.suspicious.expect("the counters");
    assert!(
        suspicious
            .iter()
            .any(|rise| rise.counter == FenceCounter::Worker),
        "{suspicious:?}"
    );
}

// --- Stops -------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn the_deadline_stops_the_worker() {
    let ctx = Ctx::new(HOLDS).await;
    ctx.records.limit_runtime(5000).await;
    let attempt = ctx.launch().await;
    ctx.until_running().await;
    let running = Instant::now();
    let lasted = ctx.until_stopped().await - running;
    assert!(lasted > Duration::from_secs(2), "too early: {lasted:?}");
    assert!(
        lasted < Duration::from_secs(5) + STOP_BUDGET,
        "too late: {lasted:?}"
    );

    let report = attempt.report().await;
    let ended = (report.outcome, report.stopped);
    assert_eq!(ended, (INTERRUPTED, Some(StopReason::Deadline)));
    assert_eq!(report.suspicious, Some(Vec::new()));
    ctx.assert_finished("interrupted").await;
}

/// It is known in advance, so it counts as the deadline.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn the_policy_end_stops_the_worker() {
    let ctx = Ctx::new(HOLDS).await;
    ctx.records.limit_runtime(15_000).await;
    let broker = ctx.broker().await;
    ctx.records
        .sql("UPDATE neoraptor.scope_policies SET valid_until = now() + interval '6 seconds'")
        .await;
    let launched = Instant::now();
    let attempt = ctx.launch_with(broker);
    ctx.until_running().await;
    let lasted = ctx.until_stopped().await - launched;
    assert!(
        lasted < Duration::from_secs(6) + STOP_BUDGET,
        "too late: {lasted:?}"
    );
    let report = attempt.report().await;
    let ended = (report.outcome, report.stopped);
    assert_eq!(ended, (INTERRUPTED, Some(StopReason::Deadline)));
    ctx.assert_finished("interrupted").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn a_revocation_stops_the_worker() {
    let ctx = Ctx::new(HOLDS).await;
    let attempt = ctx.launch().await;
    ctx.until_started().await;
    ctx.records.revoke().await;
    let report = attempt.report().await;
    let ended = (report.outcome, report.stopped);
    assert_eq!(
        ended,
        (INTERRUPTED, Some(StopReason::CancellationRequested))
    );
    ctx.assert_finished("interrupted").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn a_worker_that_exits_when_cut_off_is_interrupted() {
    let ctx = Ctx::new(ENDS_WHEN_CUT).await;
    let held = ctx.records.hold_write(Write::WorkerEnd).await;
    let attempt = ctx.launch().await;
    ctx.until_started().await;
    ctx.until_connected().await;
    ctx.records.revoke().await;

    HeldWrite::until_waiting(&ctx.records).await;
    let state = ctx.inspect().await.and_then(|found| found.state);
    let state = state.expect("the stopped worker");
    assert_eq!((state.running, state.exit_code), (Some(false), Some(0)));
    held.release().await;

    let report = attempt.report().await;
    let ended = (report.outcome, report.stopped);
    assert_eq!(
        ended,
        (INTERRUPTED, Some(StopReason::CancellationRequested))
    );
    ctx.assert_finished("interrupted").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn a_slow_database_does_not_delay_a_stop() {
    let ctx = Ctx::new(HOLDS).await;
    let held = ctx
        .records
        .hold_write(Write::Progress("worker_started"))
        .await;
    let attempt = ctx.launch().await;
    HeldWrite::until_waiting(&ctx.records).await;
    let waiting = Instant::now();
    let lasted = ctx.until_stopped().await - waiting;
    assert!(lasted < LOST_AFTER + STOP_BUDGET, "too late: {lasted:?}");
    assert!(fence_is_closed());
    held.release().await;

    let report = attempt.report().await;
    let ended = (report.outcome, report.stopped);
    assert_eq!(ended, (INTERRUPTED, Some(StopReason::DatabaseLost)));
    ctx.assert_finished("interrupted").await;
}

/// Lets the database continue, also after a failure.
struct Paused(String);

impl Paused {
    fn start(pool: &PgPool) -> Self {
        let port = pool.connect_options().get_port();
        let filter = format!("publish={port}");
        let id = ok("docker", &["ps", "--quiet", "--filter", &filter]);
        let id = id.trim().to_owned();
        assert!(!id.is_empty() && !id.contains('\n'), "one database: {id:?}");
        ok("docker", &["pause", &id]);
        Self(id)
    }
}

impl Drop for Paused {
    fn drop(&mut self) {
        let _ = run("docker", &["unpause", &self.0]);
    }
}

/// The report would say `DatabaseLost`, but without a database there is only an error.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn a_lost_database_stops_the_worker() {
    let ctx = Ctx::new(HOLDS).await;
    let attempt = ctx.launch().await;
    ctx.until_started().await;
    let paused = Paused::start(&ctx.records.env.broker);
    let lost = Instant::now();
    let lasted = ctx.until_stopped().await - lost;
    // A check every half second finds the loss.
    let limit = LOST_AFTER + Duration::from_millis(500) + STOP_BUDGET;
    assert!(lasted < limit, "too late: {lasted:?}");
    assert!(fence_is_closed());

    let (mut broker, result) = attempt.end().await;
    assert!(
        matches!(result, Err(AttemptError::DatabaseTimedOut)),
        "{result:?}"
    );
    drop(paused);
    let attempt_id = ctx.records.attempt;
    assert_eq!(broker.blockers(), [Blocker::Attempt { attempt_id }]);
    assert!(!ctx.records.is_cleaned_up().await);
    assert_refused(&mut broker, &ctx.records.env.broker).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn a_changed_fence_stops_the_worker() {
    let ctx = Ctx::new(HOLDS).await;
    let attempt = ctx.launch().await;
    ctx.until_started().await;
    sh("nft add element bridge neoraptor_fence open \
        { 02:6e:65:6f:00:03 . 10.213.77.3 . 10.213.77.2 . 81 timeout 60s }");
    let (mut broker, result) = attempt.end().await;
    let report = result.expect("no error").expect("an attempt");
    let ended = (report.outcome, report.stopped);
    assert_eq!(ended, (INTERRUPTED, Some(StopReason::FenceChanged)));
    assert_eq!(broker.blockers(), [Blocker::FenceChanged]);
    ctx.assert_finished("interrupted").await;
    assert_refused(&mut broker, &ctx.records.env.broker).await;
}

/// Whether the broker sees the end or the missing entry first.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn a_worker_that_ends_after_the_entry_vanished_is_interrupted() {
    let ctx = Ctx::new(ENDS_WHEN_CUT).await;
    let attempt = ctx.launch().await;
    ctx.until_started().await;
    ctx.until_connected().await;
    sh("nft flush set bridge neoraptor_fence open");
    let (broker, result) = attempt.end().await;
    let report = result.expect("no error").expect("an attempt");
    let ended = (report.outcome, report.stopped);
    assert_eq!(ended, (INTERRUPTED, Some(StopReason::FenceChanged)));
    assert_eq!(broker.blockers(), [Blocker::FenceChanged]);
    ctx.assert_finished("interrupted").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn a_superseded_broker_makes_no_docker_call() {
    let ctx = Ctx::new(HOLDS).await;
    let broker = ctx.broker().await;
    ctx.proxy.on(START, Action::HoldAnswer);
    let attempt = ctx.launch_with(broker);
    ctx.proxy.until_held(START).await;
    let request = RegisterBroker {
        deployment_id: ctx.deployment,
        host_identity: SEEDED_HOST,
    };
    let registered = register_broker(&ctx.records.env.broker, &request).await;
    registered.expect("register a second broker");
    ctx.proxy.forward_all();

    let (_broker, result) = attempt.end().await;
    assert!(
        matches!(result, Err(AttemptError::Broker(BrokerError::Superseded))),
        "{result:?}"
    );
    assert!(fence_is_closed());
    let sent = ctx.proxy.sent("");
    sleep(Duration::from_secs(1)).await;
    assert_eq!(ctx.proxy.sent(""), sent, "a request after the end");
    assert_eq!((ctx.proxy.sent(STOP), ctx.proxy.sent(REMOVE)), (0, 0));
    assert!(ctx.inspect().await.is_some(), "the worker was removed");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn a_dropped_call_leaves_dispatch_disabled() {
    let ctx = Ctx::new(HOLDS).await;
    let mut broker = ctx.broker().await;
    tokio::select! {
        ended = broker.run_next(&ctx.records.env.broker) => panic!("it ended: {ended:?}"),
        () = ctx.until_started() => {}
    }
    let attempt_id = ctx.records.attempt;
    assert_eq!(broker.blockers(), [Blocker::Attempt { attempt_id }]);
    assert_refused(&mut broker, &ctx.records.env.broker).await;
    drop(broker);

    ctx.broker().await;
    ctx.assert_finished("unknown").await;
}

// --- Before the start --------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn a_cancellation_before_the_start_prevents_it() {
    let ctx = Ctx::new(ENDS).await;
    ctx.proxy.on(CREATE, Action::HoldAnswer);
    let attempt = ctx.launch().await;
    ctx.proxy.until_held(CREATE).await;
    ctx.records.revoke().await;
    ctx.proxy.forward_all();

    let cancelled = ExecutionOutcome::NotStarted(NotStartedReason::Cancelled);
    assert_eq!(attempt.report().await.outcome, cancelled);
    assert_eq!(ctx.proxy.sent(START), 0);
    ctx.assert_finished("not_started cancelled").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn a_denied_attempt_creates_nothing() {
    let ctx = Ctx::new(ENDS).await;
    ctx.records
        .sql(
            "UPDATE neoraptor.scope_policies \
         SET valid_from = now() - interval '2 hours', valid_until = now() - interval '1 hour'",
        )
        .await;
    let denied = ExecutionOutcome::NotStarted(NotStartedReason::Denied);
    assert_eq!(ctx.launch().await.report().await.outcome, denied);
    assert_eq!(ctx.proxy.sent(CREATE), 0);
    ctx.assert_finished("not_started denied").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn a_wrong_fixture_creates_nothing() {
    let ctx = Ctx::new(ENDS).await;
    ctx.records
        .sql(
            "UPDATE neoraptor.execution_config_revisions \
         SET fixture_image_digest = worker_image_digest",
        )
        .await;
    let (mut broker, result) = ctx.launch().await.end().await;
    let report = result.expect("no error").expect("an attempt");
    assert_eq!(report.outcome, LAUNCH_FAILED);
    let wrong = Blocker::Network(NetworkProblem::FixtureImage);
    assert_eq!(broker.blockers(), [wrong]);
    assert_eq!(ctx.proxy.sent(CREATE), 0);
    ctx.assert_finished("not_started launch_failed").await;
    assert_refused(&mut broker, &ctx.records.env.broker).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn no_time_left_is_a_failed_launch() {
    let ctx = Ctx::new(ENDS).await;
    ctx.records.limit_runtime(1000).await;
    assert_eq!(ctx.launch().await.report().await.outcome, LAUNCH_FAILED);
    assert_eq!(ctx.proxy.sent(START), 0);
    ctx.assert_finished("not_started launch_failed").await;
}

// --- Create ------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn a_refused_create_is_a_failed_launch() {
    let ctx = Ctx::new(ENDS).await;
    let missing = format!("sha256:{}", "0".repeat(64));
    ctx.records
        .sql(&format!(
            "UPDATE neoraptor.execution_config_revisions SET worker_image_digest = '{missing}'"
        ))
        .await;
    assert_eq!(ctx.launch().await.report().await.outcome, LAUNCH_FAILED);
    assert_eq!(ctx.proxy.delivered(CREATE), 1);
    ctx.assert_finished("not_started launch_failed").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn a_create_with_a_warning_is_a_failed_launch() {
    let ctx = Ctx::new(ENDS).await;
    ctx.proxy.on(CREATE, Action::AddWarning);
    assert_eq!(ctx.launch().await.report().await.outcome, LAUNCH_FAILED);
    assert_eq!(ctx.proxy.delivered(CREATE), 1);
    assert_eq!(ctx.proxy.sent(START), 0);
    ctx.assert_finished("not_started launch_failed").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn an_image_with_a_volume_is_a_failed_launch() {
    let ctx = Ctx::new(ENDS).await;
    ok("docker", &["image", "rm", &ctx.images[1]]);
    let image = import_with(&ctx.images[1], ENDS, &["VOLUME /data"]);
    ctx.records
        .sql(&format!(
            "UPDATE neoraptor.execution_config_revisions SET worker_image_digest = '{image}'"
        ))
        .await;
    assert_eq!(ctx.launch().await.report().await.outcome, LAUNCH_FAILED);
    assert_eq!(ctx.proxy.delivered(CREATE), 1);
    assert_eq!(ctx.proxy.sent(START), 0);
    ctx.assert_finished("not_started launch_failed").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn a_refused_create_with_the_name_taken_stays_unfinished() {
    let ctx = Ctx::new(ENDS).await;
    let broker = ctx.broker().await;
    let label = format!("{TEST_LABEL}={}", ctx.deployment);
    let create = ["create", "--name", &ctx.worker, "--label", &label];
    let foreign = ok("docker", &[&create[..], &[&ctx.images[1]]].concat());

    let (mut broker, result) = ctx.launch_with(broker).end().await;
    assert!(
        matches!(
            result,
            Err(AttemptError::Unfinished {
                problem: CleanupProblem::NotOurs,
                ..
            })
        ),
        "{result:?}"
    );
    assert!(!ctx.records.is_cleaned_up().await);
    assert_refused(&mut broker, &ctx.records.env.broker).await;
    let found = ctx.inspect().await.and_then(|found| found.id);
    assert_eq!(found.as_deref(), Some(foreign.trim()));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn a_create_that_times_out_stays_unfinished() {
    let ctx = Ctx::new(ENDS).await;
    ctx.proxy.on(CREATE, Action::HoldAnswer);
    let (mut broker, result) = ctx.launch().await.end().await;
    assert!(
        matches!(result, Err(AttemptError::Unfinished { .. })),
        "{result:?}"
    );
    assert_eq!(ctx.proxy.sent(CREATE), 1);
    assert_eq!(ctx.proxy.sent(START), 0);
    assert!(!ctx.has_containers(), "a container is left");
    assert!(!ctx.records.is_cleaned_up().await);
    assert!(fence_is_closed());
    assert_refused(&mut broker, &ctx.records.env.broker).await;
}

// --- Start -------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn a_refused_start_is_a_failed_launch() {
    let ctx = Ctx::new(ENDS).await;
    ctx.proxy.on(START, Action::Answer(500));
    assert_eq!(ctx.launch().await.report().await.outcome, LAUNCH_FAILED);
    assert_eq!(ctx.proxy.sent(START), 1);
    ctx.assert_finished("not_started launch_failed").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn a_start_without_an_answer_is_not_repeated() {
    let unconfirmed = Some(StopReason::StartUnconfirmed);
    // What the worker does, what is held, and the outcome.
    let cases = [
        (HOLDS, Action::HoldRequest, UNKNOWN, unconfirmed, "unknown"),
        (
            HOLDS,
            Action::HoldAnswer,
            INTERRUPTED,
            unconfirmed,
            "interrupted",
        ),
        (ENDS, Action::HoldAnswer, COMPLETED, None, "completed"),
    ];
    for (worker, action, outcome, stopped, recorded) in cases {
        let ctx = Ctx::new(worker).await;
        ctx.proxy.on(START, action);
        let report = ctx.launch().await.report().await;
        assert_eq!((report.outcome, report.stopped), (outcome, stopped));
        assert_eq!(ctx.proxy.sent(START), 1, "{recorded}");
        ctx.assert_finished(recorded).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn a_revocation_before_the_start_is_answered_is_unknown() {
    let ctx = Ctx::new(HOLDS).await;
    ctx.proxy.on(START, Action::HoldRequest);
    let attempt = ctx.launch().await;
    ctx.proxy.until_held(START).await;
    ctx.records.revoke().await;
    let report = attempt.report().await;
    let ended = (report.outcome, report.stopped);
    assert_eq!(ended, (UNKNOWN, Some(StopReason::CancellationRequested)));
    assert_eq!(ctx.proxy.delivered(START), 0);
    ctx.assert_finished("unknown").await;
}

// --- Crash -------------------------------------------------------------------

/// Where a broker is when it is killed.
#[derive(Debug, Clone, Copy)]
enum Hold {
    Write(Write),
    Docker(&'static str, Action),
    /// The worker runs, and the broker watches it.
    Nothing,
}

#[derive(Debug)]
struct CrashPoint {
    worker: &'static [&'static str],
    hold: Hold,
    /// The last recorded step.
    progress: &'static str,
    /// How many create and start requests Docker got.
    delivered: (usize, usize),
    /// What the next broker records, or finds.
    outcome: &'static str,
}

const FAILED: &str = "not_started launch_failed";

const CRASH_POINTS: [CrashPoint; 11] = [
    CrashPoint {
        worker: HOLDS,
        hold: Hold::Write(Write::Progress("launch_authorized")),
        progress: "claimed",
        delivered: (0, 0),
        outcome: FAILED,
    },
    CrashPoint {
        worker: HOLDS,
        hold: Hold::Write(Write::Progress("create_requested")),
        progress: "launch_authorized",
        delivered: (0, 0),
        outcome: FAILED,
    },
    CrashPoint {
        worker: HOLDS,
        hold: Hold::Docker(CREATE, Action::HoldRequest),
        progress: "create_requested",
        delivered: (0, 0),
        outcome: FAILED,
    },
    CrashPoint {
        worker: HOLDS,
        hold: Hold::Docker(CREATE, Action::HoldAnswer),
        progress: "create_requested",
        delivered: (1, 0),
        outcome: FAILED,
    },
    CrashPoint {
        worker: HOLDS,
        hold: Hold::Write(Write::Progress("start_requested")),
        progress: "container_created",
        delivered: (1, 0),
        outcome: FAILED,
    },
    CrashPoint {
        worker: HOLDS,
        hold: Hold::Docker(START, Action::HoldRequest),
        progress: "start_requested",
        delivered: (1, 0),
        outcome: "unknown",
    },
    CrashPoint {
        worker: HOLDS,
        hold: Hold::Docker(START, Action::HoldAnswer),
        progress: "start_requested",
        delivered: (1, 1),
        outcome: "unknown",
    },
    CrashPoint {
        worker: HOLDS,
        hold: Hold::Nothing,
        progress: "worker_started",
        delivered: (1, 1),
        outcome: "unknown",
    },
    CrashPoint {
        worker: ENDS,
        hold: Hold::Write(Write::WorkerEnd),
        progress: "worker_started",
        delivered: (1, 1),
        outcome: "unknown",
    },
    CrashPoint {
        worker: ENDS,
        hold: Hold::Docker(REMOVE, Action::HoldRequest),
        progress: "worker_started",
        delivered: (1, 1),
        outcome: "unknown",
    },
    CrashPoint {
        worker: ENDS,
        hold: Hold::Write(Write::Cleanup),
        progress: "worker_started",
        delivered: (1, 1),
        outcome: "completed",
    },
];

// Given to the process that is killed.
const CRASH_DATABASE: &str = "NEORAPTOR_TEST_DATABASE";
const CRASH_DEPLOYMENT: &str = "NEORAPTOR_TEST_DEPLOYMENT";
const CRASH_LOCK: &str = "NEORAPTOR_TEST_LOCK";
const CRASH_DOCKER: &str = "NEORAPTOR_TEST_DOCKER";

/// The broker of this test in a process of its own. Dropping it kills it.
struct Broker(Child);

impl Broker {
    fn start(ctx: &Ctx) -> Self {
        let program = std::env::current_exe().expect("this program");
        let database = ctx.records.env.broker.connect_options().to_url_lossy();
        let child = Command::new(program)
            .args(["--ignored", "--exact", "--nocapture"])
            .arg("a_crash_after_each_step_leaves_no_worker")
            .env(CRASH_DATABASE, database.as_str())
            .env(CRASH_DEPLOYMENT, ctx.deployment.to_string())
            .env(CRASH_LOCK, ctx.directory.join("lock"))
            .env(CRASH_DOCKER, ctx.proxy.socket())
            .spawn()
            .expect("start the broker");
        Self(child)
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        // `SIGKILL`, so nothing of the broker's own cleanup runs.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// What the killed process does.
async fn run_broker(database: &str) {
    let given = |name: &str| std::env::var(name).expect(name);
    let pool = PgPool::connect(database).await.expect("the database");
    let deployment = given(CRASH_DEPLOYMENT).parse().expect("an ID");
    let lock = PathBuf::from(given(CRASH_LOCK));
    let mut broker = start_broker(&pool, deployment, &lock, &given(CRASH_DOCKER)).await;
    let ended = broker.run_next(&pool).await;
    panic!(
        "the broker was not killed: {ended:?}, {:?}",
        broker.blockers()
    );
}

async fn crash_at(point: &CrashPoint) {
    let ctx = Ctx::new(point.worker).await;
    let held = match point.hold {
        Hold::Write(write) => Some(ctx.records.hold_write(write).await),
        Hold::Docker(request, action) => {
            ctx.proxy.on(request, action);
            None
        }
        Hold::Nothing => None,
    };
    let broker = Broker::start(&ctx);
    match point.hold {
        Hold::Write(_) => HeldWrite::until_waiting(&ctx.records).await,
        Hold::Docker(request, _) => ctx.proxy.until_held(request).await,
        Hold::Nothing => ctx.until_started().await,
    }
    // Many points have the same outcome, so a kill at a wrong one would not be noticed.
    let delivered = || (ctx.proxy.delivered(CREATE), ctx.proxy.delivered(START));
    assert_eq!(ctx.records.progress().await, point.progress, "{point:?}");
    assert_eq!(delivered(), point.delivered, "{point:?}");
    drop(broker);

    if let Some(held) = held {
        held.cancel(&ctx.records).await;
    }
    until("the proxy drops what it held", async || {
        !ctx.proxy.holds("")
    })
    .await;
    ctx.proxy.forward_all();
    assert_eq!(ctx.records.progress().await, point.progress, "{point:?}");

    let next = ctx.broker().await;
    ctx.assert_finished(point.outcome).await;
    drop(next);
    let (creates, starts) = (ctx.proxy.sent(CREATE), ctx.proxy.sent(START));
    assert!(creates <= 1 && starts <= 1, "{creates} {starts} {point:?}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the supported host and CAP_NET_ADMIN"]
async fn a_crash_after_each_step_leaves_no_worker() {
    if let Ok(database) = std::env::var(CRASH_DATABASE) {
        return run_broker(&database).await;
    }
    for point in &CRASH_POINTS {
        println!("killed at {:?}", point.hold);
        crash_at(point).await;
    }
}
