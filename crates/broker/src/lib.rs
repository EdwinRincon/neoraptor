//! The broker: one for each host, on a host that is set up safely, with nothing left from an
//! earlier broker (docs/m1-protocol.md#claim-fencing). It launches one attempt at a time.

mod attempt;
mod cleanup;
mod command;
mod deadline;
mod docker;
mod fence;
mod host;
mod lock;
mod network;
mod report;
mod worker;

pub use docker::{ATTEMPT_LABEL, DEPLOYMENT_LABEL, EPOCH_LABEL, MAX_CONTAINERS, worker_name};
pub use fence::{CounterRise, FenceCounter};
pub use host::{HostIdentityError, HostPart, HostProblem, read_host_identity};
pub use network::NetworkProblem;
pub use report::{AttemptError, AttemptReport, Blocker, CleanupProblem, StartError, StopReason};

use cleanup::Cleanup;
use docker::Engine;
use lock::HostLock;
use neoraptor_db::broker::{BrokerEpoch, RegisterBroker, next_attempt, register_broker};
use report::{DATABASE_LIMIT, DatabaseFailure, in_time};
use sqlx::PgPool;
use std::path::Path;
use std::time::Duration;
use tokio::time::timeout;
use uuid::Uuid;

const CLEANUP_LIMIT: Duration = Duration::from_secs(60);

/// What a broker needs to start. Nothing is read from the environment.
#[derive(Debug, Clone, Copy)]
pub struct StartConfig<'a> {
    pub deployment_id: Uuid,
    /// From [`read_host_identity`].
    pub host_identity: &'a str,
    /// In a directory that only the broker writes and that outlives it. Never delete the
    /// file: a second one with the same name would be a second lock.
    pub lock_path: &'a Path,
    pub docker_socket: &'a str,
}

/// A registered broker. It holds the host lock until it is dropped.
#[derive(Debug)]
pub struct StartedBroker {
    epoch: BrokerEpoch,
    deployment: Uuid,
    engine: Engine,
    blockers: Vec<Blocker>,
    _lock: HostLock,
}

impl StartedBroker {
    pub const fn epoch(&self) -> &BrokerEpoch {
        &self.epoch
    }

    /// Every reason why no new work may start. Empty means that it may.
    pub fn blockers(&self) -> &[Blocker] {
        &self.blockers
    }

    /// Launches the attempt that waits in the execution slot, if there is one, and watches
    /// it to its end.
    ///
    /// Until the cleanup is confirmed, `blockers` contains the attempt. So after an error,
    /// or if this future is dropped, every later call is refused. A drop acts like a crash:
    /// the fence entry expires by the deadline, and the next [`start`] removes the worker.
    pub async fn run_next(&mut self, pool: &PgPool) -> Result<Option<AttemptReport>, AttemptError> {
        if !self.blockers.is_empty() {
            return Err(AttemptError::DispatchDisabled);
        }
        let Some(pending) = in_time(DATABASE_LIMIT, next_attempt(pool)).await? else {
            return Ok(None);
        };
        let attempt_id = pending.attempt_id;
        self.blockers.push(Blocker::Attempt { attempt_id });
        let cleanup = Cleanup {
            pool,
            engine: &self.engine,
            epoch: &self.epoch,
            deployment: self.deployment,
        };
        let report = attempt::run(cleanup, &pending, &mut self.blockers)
            .await
            .map_err(|failure| AttemptError::new(attempt_id, failure))?;
        self.blockers
            .retain(|blocker| !matches!(blocker, Blocker::Attempt { .. }));
        Ok(Some(report))
    }
}

/// Locks the host, closes the fence, checks the host, registers, and finishes what earlier
/// brokers left.
///
/// A failed check does not stop the cleanup, because removing a leftover worker makes the
/// host safer. It is returned as a blocker. After an error, drop everything and start again:
/// each step can be repeated.
pub async fn start(pool: &PgPool, config: &StartConfig<'_>) -> Result<StartedBroker, StartError> {
    let lock = HostLock::acquire(config.lock_path)?;
    let engine = Engine::connect(config.docker_socket).await?;
    let mut blockers: Vec<Blocker> = host::check(engine.info().await?)
        .await
        .into_iter()
        .map(Blocker::Host)
        .collect();

    let request = RegisterBroker {
        deployment_id: config.deployment_id,
        host_identity: config.host_identity,
    };
    let epoch = in_time(DATABASE_LIMIT, register_broker(pool, &request)).await?;

    let cleanup = Cleanup {
        pool,
        engine: &engine,
        epoch: &epoch,
        deployment: config.deployment_id,
    };
    match timeout(CLEANUP_LIMIT, cleanup::run(&cleanup, &mut blockers)).await {
        Ok(Ok(())) => {}
        Ok(Err(DatabaseFailure::TimedOut)) | Err(_) => blockers.push(Blocker::CleanupTimedOut),
        Ok(Err(failure)) => return Err(failure.into()),
    }
    Ok(StartedBroker {
        epoch,
        deployment: config.deployment_id,
        engine,
        blockers,
        _lock: lock,
    })
}
