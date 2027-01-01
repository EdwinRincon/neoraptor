//! Gate B: what a broker does before it may launch anything
//! (docs/m1-protocol.md#claim-fencing), with a real database and the real Docker.
//!
//! Every test has a deployment ID of its own, so it never finds another test's containers.
//! The machine may be an unsupported host, for example in CI, so only one test looks at
//! [`Blocker::Host`].

#[path = "../../db/tests/common/mod.rs"]
mod common;

use bollard::Docker;
use bollard::models::{ContainerCreateBody, ContainerInspectResponse};
use bollard::query_parameters::{
    CreateContainerOptions, ListContainersOptions, RemoveContainerOptions,
};
use common::{
    SEEDED_HOST, TestEnv, reserve_claim, seed_attempt_chain, seed_deployment_identity,
    seed_operator, seed_run, start_env,
};
use neoraptor::domain::ExecutionOutcome;
use neoraptor_broker::{
    ATTEMPT_LABEL, Blocker, CleanupProblem, DEPLOYMENT_LABEL, EPOCH_LABEL, MAX_CONTAINERS,
    StartConfig, StartError, StartedBroker, start, worker_name,
};
use neoraptor_db::broker::{
    BrokerEpoch, BrokerError, LaunchProgress, Recorded, RegisterBroker, WorkerEnd,
    authorize_launch, claim_attempt, record_created, record_launch_failed, record_outcome,
    record_started, record_worker_end, register_broker, request_create, request_start,
};
use neoraptor_db::stop::{RevocationReason, RevokePolicy, revoke_policy};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use uuid::Uuid;

const DOCKER: &str = "/var/run/docker.sock";
/// The image that the database of every test already uses.
const IMAGE: &str =
    "postgres@sha256:5a7b763f3942d5a6fb42d1d966db8b86de69dfb6ebe7a95670231bc110622a9d";
/// On every container of a test, whatever its other labels say.
const TEST_LABEL: &str = "neoraptor-test";
const LAUNCH_FAILED: &str = "not_started launch_failed";

// --- Environment -------------------------------------------------------------

struct Ctx {
    env: TestEnv,
    docker: Docker,
    deployment: Uuid,
    operator: Uuid,
    tenant: (Uuid, Uuid),
    directory: PathBuf,
}

/// Removes the test's containers, also after a failure.
impl Drop for Ctx {
    fn drop(&mut self) {
        let filter = format!("label={TEST_LABEL}={}", self.deployment);
        let listed = Command::new("docker")
            .args(["ps", "--all", "--quiet", "--filter", &filter])
            .output();
        if let Ok(listed) = listed {
            let ids = String::from_utf8_lossy(&listed.stdout);
            if !ids.trim().is_empty() {
                let _ = Command::new("docker")
                    .args(["rm", "--force", "--volumes"])
                    .args(ids.split_whitespace())
                    .stdout(Stdio::null())
                    .status();
            }
        }
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[derive(Clone, Copy)]
struct Attempt {
    run: Uuid,
    id: Uuid,
    worker: Uuid,
}

/// An attempt, and the broker that claimed it and crashed.
struct Left {
    attempt: Attempt,
    epoch: BrokerEpoch,
}

struct Worker {
    name: String,
    deployment: String,
    attempt: String,
    epoch: String,
    script: &'static str,
}

impl Ctx {
    async fn new() -> Self {
        let env = start_env().await;
        let operator = seed_operator(&env).await;
        let tenant = seed_deployment_identity(&env).await;
        let deployment = Uuid::now_v7();
        let directory = std::env::temp_dir().join(format!("neoraptor-test-{deployment}"));
        std::fs::create_dir(&directory).expect("a directory for the lock");
        let docker = Docker::connect_with_unix(DOCKER, 60, bollard::API_DEFAULT_VERSION)
            .expect("connect to Docker")
            .negotiate_version()
            .await
            .expect("Docker answers");
        Self {
            env,
            docker,
            deployment,
            operator,
            tenant,
            directory,
        }
    }

    async fn start(&self) -> Result<StartedBroker, StartError> {
        self.start_with(DOCKER).await
    }

    async fn start_with(&self, docker_socket: &str) -> Result<StartedBroker, StartError> {
        let lock = self.directory.join("lock");
        let config = StartConfig {
            deployment_id: self.deployment,
            host_identity: SEEDED_HOST,
            lock_path: &lock,
            docker_socket,
        };
        start(&self.env.broker, &config).await
    }

    /// Starts a broker, and returns every blocker that is not about the host.
    async fn blockers(&self) -> Vec<Blocker> {
        self.blockers_with(DOCKER).await
    }

    async fn blockers_with(&self, docker_socket: &str) -> Vec<Blocker> {
        let started = self.start_with(docker_socket).await.expect("start");
        started
            .blockers()
            .iter()
            .filter(|blocker| !matches!(blocker, Blocker::Host(_)))
            .cloned()
            .collect()
    }

    /// The real Docker, except that it answers `status` to a request for one of `paths`.
    fn docker_answering(&self, status: u16, paths: Vec<String>) -> String {
        let socket = self.directory.join("proxy.sock");
        let listener = UnixListener::bind(&socket).expect("a socket");
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                tokio::spawn(forward(client, status, paths.clone()));
            }
        });
        socket.to_str().expect("a path").to_owned()
    }

    async fn registrations(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM neoraptor.broker_instances")
            .fetch_one(&self.env.migrator)
            .await
            .expect("count the registrations")
    }

    async fn reserved(&self) -> Attempt {
        let run = seed_run(&self.env, self.operator, self.tenant.0, self.tenant.1).await;
        let id = seed_attempt_chain(&self.env, run, self.operator)
            .await
            .attempt_id;
        reserve_claim(&self.env, id).await;
        let worker = sqlx::query_scalar(
            "SELECT worker_identity FROM neoraptor.execution_claims WHERE attempt_id = $1",
        )
        .bind(id)
        .fetch_one(&self.env.migrator)
        .await
        .expect("the worker's identity");
        Attempt { run, id, worker }
    }

    async fn claimed(&self) -> Left {
        self.claimed_on(SEEDED_HOST).await
    }

    async fn claimed_on(&self, host_identity: &str) -> Left {
        let attempt = self.reserved().await;
        let request = RegisterBroker {
            deployment_id: self.deployment,
            host_identity,
        };
        let epoch = register_broker(&self.env.broker, &request)
            .await
            .expect("register");
        let claimed = claim_attempt(&self.env.broker, &epoch, attempt.id).await;
        assert_eq!(claimed.expect("claim"), Recorded::Now);
        Left { attempt, epoch }
    }

    /// Brings a claimed attempt to `progress`. `container` is the ID to record, if that is
    /// one of the steps.
    async fn advance(&self, left: &Left, progress: LaunchProgress, container: &str) {
        use LaunchProgress as P;
        let (pool, epoch, id) = (&self.env.broker, &left.epoch, left.attempt.id);
        for step in P::ALL.iter().take_while(|s| **s as u8 <= progress as u8) {
            let recorded = match step {
                P::Reserved | P::Claimed => continue,
                P::LaunchAuthorized => authorize_launch(pool, epoch, id, SystemTime::now).await,
                P::CreateRequested => request_create(pool, epoch, id).await,
                P::ContainerCreated => record_created(pool, epoch, id, container).await,
                P::StartRequested => request_start(pool, epoch, id).await,
                P::WorkerStarted => record_started(pool, epoch, id).await,
                P::LaunchFailed => panic!("a launch fails from an earlier step"),
            };
            assert_eq!(recorded.expect("advance"), Recorded::Now, "{step:?}");
        }
    }

    /// The container that the crashed broker would have created.
    fn worker(&self, left: &Left) -> Worker {
        Worker {
            name: worker_name(left.attempt.worker),
            deployment: self.deployment.to_string(),
            attempt: left.attempt.id.to_string(),
            epoch: left.epoch.number().to_string(),
            script: "exec sleep 1000",
        }
    }

    /// A correct worker that no claim knows.
    fn stray(&self) -> Worker {
        Worker {
            name: worker_name(Uuid::now_v7()),
            deployment: self.deployment.to_string(),
            attempt: Uuid::now_v7().to_string(),
            epoch: "1".to_owned(),
            script: "exec sleep 1000",
        }
    }

    async fn create(&self, worker: Worker) -> String {
        let labels = [
            (DEPLOYMENT_LABEL, worker.deployment),
            (ATTEMPT_LABEL, worker.attempt),
            (EPOCH_LABEL, worker.epoch),
            (TEST_LABEL, self.deployment.to_string()),
        ];
        let body = ContainerCreateBody {
            image: Some(IMAGE.to_owned()),
            entrypoint: Some(vec!["sh".to_owned(), "-c".to_owned()]),
            cmd: Some(vec![worker.script.to_owned()]),
            labels: Some(labels.map(|(name, value)| (name.to_owned(), value)).into()),
            network_disabled: Some(true),
            ..ContainerCreateBody::default()
        };
        let options = CreateContainerOptions {
            name: Some(worker.name),
            ..CreateContainerOptions::default()
        };
        self.docker
            .create_container(Some(options), body)
            .await
            .expect("create a container")
            .id
    }

    async fn run(&self, worker: Worker) -> String {
        let id = self.create(worker).await;
        self.docker
            .start_container(&id, None)
            .await
            .expect("start a container");
        id
    }

    /// `None` if Docker says that it does not exist.
    async fn inspect(&self, id: &str) -> Option<ContainerInspectResponse> {
        match self.docker.inspect_container(id, None).await {
            Ok(found) => Some(found),
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 404, ..
            }) => None,
            Err(error) => panic!("inspect {id}: {error}"),
        }
    }

    async fn is_running(&self, id: &str) -> Option<bool> {
        self.inspect(id).await?.state?.running
    }

    async fn remove(&self, id: &str) {
        let options = RemoveContainerOptions {
            force: true,
            v: true,
            ..RemoveContainerOptions::default()
        };
        self.docker
            .remove_container(id, Some(options))
            .await
            .expect("remove a container");
    }

    /// The worker's end, its container, and whether the cleanup is confirmed.
    async fn claim(&self, attempt: Attempt) -> (Option<String>, Option<String>, bool) {
        sqlx::query_as(
            "SELECT worker_end::text, container_id, cleanup_confirmed_at IS NOT NULL \
             FROM neoraptor.execution_claims WHERE attempt_id = $1",
        )
        .bind(attempt.id)
        .fetch_one(&self.env.migrator)
        .await
        .expect("the claim")
    }

    async fn outcome(&self, attempt: Attempt) -> Option<String> {
        sqlx::query_scalar(
            "SELECT concat_ws(' ', payload ->> 'outcome', payload ->> 'reason') \
             FROM neoraptor.run_events \
             WHERE attempt_id = $1 AND kind = 'attempt_outcome_recorded'",
        )
        .bind(attempt.id)
        .fetch_optional(&self.env.migrator)
        .await
        .expect("the outcome")
    }

    async fn events(&self, attempt: Attempt) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM neoraptor.run_events WHERE run_id = $1")
            .bind(attempt.run)
            .fetch_one(&self.env.migrator)
            .await
            .expect("count the events")
    }

    async fn assert_finished(
        &self,
        left: &Left,
        end: &str,
        container: Option<&str>,
        outcome: &str,
    ) {
        let expected = (Some(end.to_owned()), container.map(str::to_owned), true);
        assert_eq!(self.claim(left.attempt).await, expected);
        assert_eq!(self.outcome(left.attempt).await.as_deref(), Some(outcome));
    }

    /// Starting reports `problem`, and the claim stays unfinished.
    async fn assert_kept(&self, left: &Left, problem: CleanupProblem) {
        let blocker = Blocker::Claim {
            attempt_id: left.attempt.id,
            problem,
        };
        assert_eq!(self.blockers().await, [blocker]);
        let (end, _, cleaned_up) = self.claim(left.attempt).await;
        assert_eq!((end, cleaned_up), (None, false));
        assert_eq!(self.outcome(left.attempt).await, None);
    }
}

async fn forward(mut client: UnixStream, status: u16, paths: Vec<String>) -> std::io::Result<()> {
    let mut docker = UnixStream::connect(DOCKER).await?;
    let (mut request, mut answer) = (vec![0; 16 * 1024], vec![0; 16 * 1024]);
    loop {
        tokio::select! {
            read = client.read(&mut request) => {
                let request = &request[..read?];
                if request.is_empty() {
                    return Ok(());
                }
                let text = String::from_utf8_lossy(request);
                let line = text.lines().next().unwrap_or_default();
                if paths.iter().any(|path| line.contains(path)) {
                    let body = r#"{"message":"from the test"}"#;
                    let answer = format!(
                        "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\n\
                         Content-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    client.write_all(answer.as_bytes()).await?;
                } else {
                    docker.write_all(request).await?;
                }
            }
            read = docker.read(&mut answer) => {
                let answer = &answer[..read?];
                if answer.is_empty() {
                    return Ok(());
                }
                client.write_all(answer).await?;
            }
        }
    }
}

// --- Lock and registration ---------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn a_second_broker_on_the_host_is_refused() {
    let ctx = Ctx::new().await;
    let _first = ctx.start().await.expect("start");
    let before = ctx.registrations().await;
    let second = ctx.start().await;
    assert!(
        matches!(second, Err(StartError::AlreadyRunning)),
        "{second:?}"
    );
    assert_eq!(ctx.registrations().await, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_lock_is_free_after_the_broker_is_dropped() {
    let ctx = Ctx::new().await;
    let first = ctx.start().await.expect("start");
    let older = first.epoch().number();
    let mut child = Command::new("sleep").arg("60").spawn().expect("a child");
    drop(first);
    let second = ctx.start().await;
    child.kill().expect("stop the child");
    child.wait().expect("the child ends");
    assert!(second.expect("start again").epoch().number() > older);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_lock_directory_is_an_error() {
    let ctx = Ctx::new().await;
    let before = ctx.registrations().await;
    std::fs::remove_dir(&ctx.directory).expect("remove the directory");
    let started = ctx.start().await;
    assert!(
        matches!(started, Err(StartError::LockFile(_))),
        "{started:?}"
    );
    assert_eq!(ctx.registrations().await, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn docker_that_does_not_answer_prevents_registration() {
    let ctx = Ctx::new().await;
    let before = ctx.registrations().await;
    let socket = ctx.directory.join("docker.sock");
    // The kernel accepts a connection, and nobody answers it.
    let _silent = std::os::unix::net::UnixListener::bind(&socket).expect("a socket");
    let started = ctx.start_with(socket.to_str().expect("a path")).await;
    assert!(
        matches!(started, Err(StartError::DockerTimedOut)),
        "{started:?}"
    );
    let missing = ctx.start_with("/neoraptor-does-not-exist").await;
    assert!(matches!(missing, Err(StartError::Docker(_))), "{missing:?}");
    assert_eq!(ctx.registrations().await, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unfinished_claim_of_another_host_refuses_registration() {
    let ctx = Ctx::new().await;
    let left = ctx.claimed_on("other-host").await;
    ctx.advance(&left, LaunchProgress::CreateRequested, "")
        .await;
    let id = ctx.run(ctx.worker(&left)).await;
    let started = ctx.start().await;
    assert!(
        matches!(
            started,
            Err(StartError::Broker(BrokerError::UnfinishedElsewhere))
        ),
        "{started:?}"
    );
    assert_eq!(ctx.is_running(&id).await, Some(true));
}

/// A test has no `CAP_NET_ADMIN`, so it cannot read the fence, on any host.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_host_check_does_not_stop_the_cleanup() {
    let ctx = Ctx::new().await;
    let left = ctx.claimed().await;
    ctx.advance(&left, LaunchProgress::CreateRequested, "")
        .await;
    let id = ctx.create(ctx.worker(&left)).await;
    let started = ctx.start().await.expect("start");
    let blockers = started.blockers();
    assert!(
        blockers.iter().any(|b| matches!(b, Blocker::Host(_))),
        "{blockers:?}"
    );
    assert!(ctx.inspect(&id).await.is_none());
    ctx.assert_finished(&left, "stopped", Some(&id), LAUNCH_FAILED)
        .await;
}

// --- Claims ------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn a_reserved_claim_is_left_alone() {
    let ctx = Ctx::new().await;
    let attempt = ctx.reserved().await;
    assert_eq!(ctx.blockers().await, []);
    assert_eq!(ctx.claim(attempt).await, (None, None, false));
    assert_eq!(ctx.outcome(attempt).await, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claim_without_a_container_did_not_start() {
    let ctx = Ctx::new().await;
    let left = ctx.claimed().await;
    ctx.advance(&left, LaunchProgress::CreateRequested, "")
        .await;
    assert_eq!(ctx.blockers().await, []);
    ctx.assert_finished(&left, "absent", None, LAUNCH_FAILED)
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn starting_again_after_cleanup_changes_nothing() {
    let ctx = Ctx::new().await;
    let left = ctx.claimed().await;
    assert_eq!(ctx.blockers().await, []);
    ctx.assert_finished(&left, "absent", None, LAUNCH_FAILED)
        .await;
    let events = ctx.events(left.attempt).await;
    assert_eq!(ctx.blockers().await, []);
    assert_eq!(ctx.events(left.attempt).await, events);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_denied_claim_ends_as_denied() {
    let ctx = Ctx::new().await;
    let left = ctx.claimed().await;
    let policy_revision_id =
        sqlx::query_scalar("SELECT policy_revision_id FROM neoraptor.approvals WHERE run_id = $1")
            .bind(left.attempt.run)
            .fetch_one(&ctx.env.migrator)
            .await
            .expect("the policy");
    let request = RevokePolicy {
        run_id: left.attempt.run,
        policy_revision_id,
        operator_id: ctx.operator,
        reason: RevocationReason::OperatorRequested,
    };
    revoke_policy(&ctx.env.control, &request)
        .await
        .expect("revoke");
    let (pool, epoch) = (&ctx.env.broker, &left.epoch);
    let decision = authorize_launch(pool, epoch, left.attempt.id, SystemTime::now).await;
    assert!(matches!(decision, Err(BrokerError::Denied)), "{decision:?}");

    assert_eq!(ctx.blockers().await, []);
    ctx.assert_finished(&left, "absent", None, "not_started denied")
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_launch_ends_as_launch_failed() {
    let ctx = Ctx::new().await;
    let left = ctx.claimed().await;
    ctx.advance(&left, LaunchProgress::CreateRequested, "")
        .await;
    let id = ctx.create(ctx.worker(&left)).await;
    record_launch_failed(&ctx.env.broker, &left.epoch, left.attempt.id)
        .await
        .expect("record the failure");
    assert_eq!(ctx.blockers().await, []);
    assert!(ctx.inspect(&id).await.is_none());
    ctx.assert_finished(&left, "stopped", Some(&id), LAUNCH_FAILED)
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_created_container_is_removed() {
    let ctx = Ctx::new().await;
    let left = ctx.claimed().await;
    let id = ctx.create(ctx.worker(&left)).await;
    ctx.advance(&left, LaunchProgress::ContainerCreated, &id)
        .await;
    assert_eq!(ctx.blockers().await, []);
    assert!(ctx.inspect(&id).await.is_none());
    ctx.assert_finished(&left, "stopped", Some(&id), LAUNCH_FAILED)
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_worker_is_stopped_and_its_outcome_is_unknown() {
    let ctx = Ctx::new().await;
    for progress in [
        LaunchProgress::StartRequested,
        LaunchProgress::WorkerStarted,
    ] {
        let left = ctx.claimed().await;
        let worker = Worker {
            script: "trap 'exit 0' TERM; sleep 1000 & wait",
            ..ctx.worker(&left)
        };
        let id = ctx.run(worker).await;
        ctx.advance(&left, progress, &id).await;
        assert_eq!(ctx.blockers().await, [], "{progress:?}");
        assert!(ctx.inspect(&id).await.is_none(), "{progress:?}");
        ctx.assert_finished(&left, "stopped", Some(&id), "unknown")
            .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_that_ignores_sigterm_is_killed() {
    let ctx = Ctx::new().await;
    let left = ctx.claimed().await;
    let worker = Worker {
        script: "trap '' TERM; while :; do sleep 1; done",
        ..ctx.worker(&left)
    };
    let id = ctx.run(worker).await;
    ctx.advance(&left, LaunchProgress::WorkerStarted, &id).await;
    let started = Instant::now();
    assert_eq!(ctx.blockers().await, []);
    assert!(started.elapsed() < Duration::from_secs(20));
    assert!(ctx.inspect(&id).await.is_none());
    ctx.assert_finished(&left, "stopped", Some(&id), "unknown")
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recorded_outcome_is_kept() {
    let ctx = Ctx::new().await;
    let left = ctx.claimed().await;
    let id = ctx.create(ctx.worker(&left)).await;
    ctx.advance(&left, LaunchProgress::WorkerStarted, &id).await;
    let (pool, epoch, attempt) = (&ctx.env.broker, &left.epoch, left.attempt.id);
    record_worker_end(pool, epoch, attempt, WorkerEnd::Stopped, Some(&id))
        .await
        .expect("record the end");
    record_outcome(pool, epoch, attempt, ExecutionOutcome::Completed)
        .await
        .expect("record the outcome");
    assert_eq!(ctx.blockers().await, []);
    assert!(ctx.inspect(&id).await.is_none());
    ctx.assert_finished(&left, "stopped", Some(&id), "completed")
        .await;
}

/// The container is gone, but `stopped` is recorded and stands.
#[tokio::test(flavor = "multi_thread")]
async fn cleanup_continues_after_a_recorded_end() {
    let ctx = Ctx::new().await;
    let left = ctx.claimed().await;
    let id = ctx.create(ctx.worker(&left)).await;
    ctx.advance(&left, LaunchProgress::ContainerCreated, &id)
        .await;
    let (pool, epoch) = (&ctx.env.broker, &left.epoch);
    record_worker_end(pool, epoch, left.attempt.id, WorkerEnd::Stopped, Some(&id))
        .await
        .expect("record the end");
    ctx.remove(&id).await;
    assert_eq!(ctx.blockers().await, []);
    ctx.assert_finished(&left, "stopped", Some(&id), LAUNCH_FAILED)
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_container_that_ran_without_a_start_is_kept() {
    let ctx = Ctx::new().await;
    let left = ctx.claimed().await;
    let id = ctx.run(ctx.worker(&left)).await;
    ctx.advance(&left, LaunchProgress::ContainerCreated, &id)
        .await;
    ctx.assert_kept(&left, CleanupProblem::RanWithoutStart)
        .await;
    assert_eq!(ctx.is_running(&id).await, Some(false));
}

/// A launch is recorded as failed only if the worker did not start.
#[tokio::test(flavor = "multi_thread")]
async fn a_container_that_ran_after_a_failed_launch_is_kept() {
    let ctx = Ctx::new().await;
    let left = ctx.claimed().await;
    let id = ctx.run(ctx.worker(&left)).await;
    ctx.advance(&left, LaunchProgress::StartRequested, &id)
        .await;
    record_launch_failed(&ctx.env.broker, &left.epoch, left.attempt.id)
        .await
        .expect("record the failure");
    ctx.assert_kept(&left, CleanupProblem::RanWithoutStart)
        .await;
    assert_eq!(ctx.is_running(&id).await, Some(false));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_container_with_our_name_but_other_labels_is_not_touched() {
    let ctx = Ctx::new().await;
    let left = ctx.claimed().await;
    ctx.advance(&left, LaunchProgress::CreateRequested, "")
        .await;
    let other = Uuid::now_v7().to_string();
    let other_deployment = Worker {
        deployment: other.clone(),
        ..ctx.worker(&left)
    };
    let other_attempt = Worker {
        attempt: other,
        ..ctx.worker(&left)
    };
    let other_epoch = Worker {
        epoch: (left.epoch.number() + 100).to_string(),
        ..ctx.worker(&left)
    };
    for worker in [other_deployment, other_attempt, other_epoch] {
        let id = ctx.run(worker).await;
        ctx.assert_kept(&left, CleanupProblem::NotOurs).await;
        assert_eq!(ctx.is_running(&id).await, Some(true));
        ctx.remove(&id).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_container_that_was_never_requested_is_not_touched() {
    let ctx = Ctx::new().await;
    let left = ctx.claimed().await;
    let id = ctx.run(ctx.worker(&left)).await;
    ctx.assert_kept(&left, CleanupProblem::DifferentContainer)
        .await;
    assert_eq!(ctx.is_running(&id).await, Some(true));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_container_with_another_id_is_not_touched() {
    let ctx = Ctx::new().await;
    let left = ctx.claimed().await;
    let id = ctx.run(ctx.worker(&left)).await;
    ctx.advance(&left, LaunchProgress::WorkerStarted, "another-id")
        .await;
    ctx.assert_kept(&left, CleanupProblem::DifferentContainer)
        .await;
    assert_eq!(ctx.is_running(&id).await, Some(true));
}

/// Nothing has the worker's name, but the recorded container still exists.
#[tokio::test(flavor = "multi_thread")]
async fn a_renamed_container_is_not_absent() {
    let ctx = Ctx::new().await;
    let left = ctx.claimed().await;
    let worker = Worker {
        name: format!("neoraptor-test-renamed-{}", ctx.deployment),
        ..ctx.worker(&left)
    };
    let id = ctx.run(worker).await;
    ctx.advance(&left, LaunchProgress::WorkerStarted, &id).await;
    ctx.assert_kept(&left, CleanupProblem::NotOurs).await;
    assert_eq!(ctx.is_running(&id).await, Some(true));
}

/// It had the worker's name when the containers were listed, and no ID was recorded.
#[tokio::test(flavor = "multi_thread")]
async fn a_container_renamed_after_the_listing_is_not_absent() {
    let ctx = Ctx::new().await;
    let left = ctx.claimed().await;
    ctx.advance(&left, LaunchProgress::CreateRequested, "")
        .await;
    let worker = ctx.worker(&left);
    let by_name = format!("/containers/{}/", worker.name);
    let id = ctx.run(worker).await;
    let docker = ctx.docker_answering(404, vec![by_name]);
    let blocker = Blocker::Claim {
        attempt_id: left.attempt.id,
        problem: CleanupProblem::NotOurs,
    };
    assert_eq!(ctx.blockers_with(&docker).await, [blocker]);
    assert_eq!(ctx.claim(left.attempt).await, (None, None, false));
    assert_eq!(ctx.outcome(left.attempt).await, None);
    assert_eq!(ctx.is_running(&id).await, Some(true));
}

/// For example, because Docker finishes a removal that a crashed broker asked for.
#[tokio::test(flavor = "multi_thread")]
async fn a_container_that_vanishes_after_the_listing_is_absent() {
    let ctx = Ctx::new().await;
    let left = ctx.claimed().await;
    ctx.advance(&left, LaunchProgress::CreateRequested, "")
        .await;
    let worker = ctx.worker(&left);
    let by_name = format!("/containers/{}/", worker.name);
    let id = ctx.create(worker).await;
    let docker = ctx.docker_answering(404, vec![by_name, format!("/containers/{id}/")]);
    assert_eq!(ctx.blockers_with(&docker).await, []);
    ctx.assert_finished(&left, "absent", None, LAUNCH_FAILED)
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_inspection_is_reported_once() {
    let ctx = Ctx::new().await;
    let left = ctx.claimed().await;
    let worker = ctx.worker(&left);
    let by_name = format!("/containers/{}/", worker.name);
    let id = ctx.run(worker).await;
    ctx.advance(&left, LaunchProgress::WorkerStarted, &id).await;
    let docker = ctx.docker_answering(500, vec![by_name]);
    let blockers = ctx.blockers_with(&docker).await;
    assert!(
        matches!(
            blockers.as_slice(),
            [Blocker::Claim {
                problem: CleanupProblem::Unconfirmed(_),
                ..
            }]
        ),
        "{blockers:?}"
    );
    assert_eq!(ctx.claim(left.attempt).await, (None, Some(id), false));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_listing_leaves_every_claim_unfinished() {
    let ctx = Ctx::new().await;
    let left = ctx.claimed().await;
    let docker = ctx.docker_answering(500, vec!["/containers/json".to_owned()]);
    let blockers = ctx.blockers_with(&docker).await;
    assert!(
        matches!(blockers.as_slice(), [Blocker::ContainersUnknown(_)]),
        "{blockers:?}"
    );
    assert_eq!(ctx.claim(left.attempt).await, (None, None, false));
}

// --- Strays ------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn a_stray_container_is_removed() {
    let ctx = Ctx::new().await;
    let created = ctx.create(ctx.stray()).await;
    let running = ctx.run(ctx.stray()).await;
    assert_eq!(ctx.blockers().await, []);
    assert!(ctx.inspect(&created).await.is_none());
    assert!(ctx.inspect(&running).await.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_labelled_container_with_another_name_is_reported() {
    let ctx = Ctx::new().await;
    let other_name = Worker {
        name: format!("neoraptor-test-other-{}", ctx.deployment),
        ..ctx.stray()
    };
    let other_attempt = Worker {
        attempt: "not-an-id".to_owned(),
        ..ctx.stray()
    };
    let other_epoch = Worker {
        epoch: "-1".to_owned(),
        ..ctx.stray()
    };
    for worker in [other_name, other_attempt, other_epoch] {
        let id = ctx.run(worker).await;
        let blocker = Blocker::Container {
            id: id.clone(),
            problem: CleanupProblem::NotOurs,
        };
        assert_eq!(ctx.blockers().await, [blocker]);
        assert_eq!(ctx.is_running(&id).await, Some(true));
        ctx.remove(&id).await;
    }
}

/// It may be evidence about the claim, so the claim stays unfinished, also for the next start.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_container_of_an_unfinished_claim_is_kept() {
    let ctx = Ctx::new().await;
    let left = ctx.claimed().await;
    ctx.advance(&left, LaunchProgress::CreateRequested, "")
        .await;
    let second = Worker {
        name: worker_name(Uuid::now_v7()),
        ..ctx.worker(&left)
    };
    let id = ctx.run(second).await;
    let problem = CleanupProblem::DifferentContainer;
    let expected = [
        Blocker::Claim {
            attempt_id: left.attempt.id,
            problem: problem.clone(),
        },
        Blocker::Container {
            id: id.clone(),
            problem,
        },
    ];
    for _ in 0..2 {
        assert_eq!(ctx.blockers().await, expected);
        assert_eq!(ctx.claim(left.attempt).await, (None, None, false));
        assert_eq!(ctx.outcome(left.attempt).await, None);
        assert_eq!(ctx.is_running(&id).await, Some(true));
    }
}

/// The claim's own worker is still stopped, because that makes the host safer.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_beside_a_second_container_is_stopped_and_kept() {
    let ctx = Ctx::new().await;
    let left = ctx.claimed().await;
    let own = ctx.run(ctx.worker(&left)).await;
    ctx.advance(&left, LaunchProgress::WorkerStarted, &own)
        .await;
    let second = Worker {
        name: worker_name(Uuid::now_v7()),
        ..ctx.worker(&left)
    };
    let second = ctx.run(second).await;
    let blockers = ctx.blockers().await;
    assert_eq!(blockers.len(), 2, "{blockers:?}");
    assert_eq!(
        ctx.claim(left.attempt).await,
        (None, Some(own.clone()), false)
    );
    assert_eq!(ctx.outcome(left.attempt).await, None);
    assert_eq!(ctx.is_running(&own).await, Some(false));
    assert_eq!(ctx.is_running(&second).await, Some(true));
}

#[tokio::test(flavor = "multi_thread")]
async fn containers_of_another_deployment_are_ignored() {
    let ctx = Ctx::new().await;
    let other = Worker {
        deployment: Uuid::now_v7().to_string(),
        ..ctx.stray()
    };
    let id = ctx.run(other).await;
    assert_eq!(ctx.blockers().await, []);
    assert_eq!(ctx.is_running(&id).await, Some(true));
}

#[tokio::test(flavor = "multi_thread")]
async fn too_many_containers_are_not_touched() {
    let ctx = Ctx::new().await;
    let left = ctx.claimed().await;
    for _ in 0..=MAX_CONTAINERS {
        ctx.create(ctx.stray()).await;
    }
    assert_eq!(ctx.blockers().await, [Blocker::TooManyContainers]);
    // One of those that were not listed may belong to the claim.
    assert_eq!(ctx.claim(left.attempt).await, (None, None, false));
    let options = ListContainersOptions {
        all: true,
        filters: Some(HashMap::from([(
            "label".to_owned(),
            vec![format!("{TEST_LABEL}={}", ctx.deployment)],
        )])),
        ..ListContainersOptions::default()
    };
    let remaining = ctx.docker.list_containers(Some(options)).await;
    assert_eq!(remaining.expect("list").len(), MAX_CONTAINERS + 1);
}
