//! The broker's start: one broker for each host, on a host that is set up safely, with
//! nothing left from an earlier broker (docs/m1-protocol.md#claim-fencing).

mod cleanup;
mod docker;
mod host;
mod lock;
mod report;

pub use docker::{ATTEMPT_LABEL, DEPLOYMENT_LABEL, EPOCH_LABEL, MAX_CONTAINERS, worker_name};
pub use host::{HostIdentityError, HostPart, HostProblem, read_host_identity};
pub use report::{Blocker, CleanupProblem, StartError};

use docker::Engine;
use lock::HostLock;
use neoraptor_db::broker::{BrokerEpoch, RegisterBroker, register_broker};
use sqlx::PgPool;
use std::path::Path;
use std::time::Duration;
use tokio::time::timeout;
use uuid::Uuid;

/// Longer than the 10 seconds that a transaction waits for a lock.
const REGISTRATION_LIMIT: Duration = Duration::from_secs(15);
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
    let epoch = timeout(REGISTRATION_LIMIT, register_broker(pool, &request))
        .await
        .map_err(|_| StartError::DatabaseTimedOut)??;

    let cleanup = cleanup::run(pool, &engine, &epoch, config.deployment_id, &mut blockers);
    match timeout(CLEANUP_LIMIT, cleanup).await {
        Ok(finished) => finished?,
        Err(_) => blockers.push(Blocker::CleanupTimedOut),
    }
    Ok(StartedBroker {
        epoch,
        blockers,
        _lock: lock,
    })
}
