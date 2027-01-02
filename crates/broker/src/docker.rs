//! The calls to Docker, each with a deadline, and the names of worker containers.

use crate::report::brief;
use bollard::errors::Error;
use bollard::models::{
    ContainerCreateBody, ContainerStateStatusEnum as Status, MountPoint, NetworkInspect, SystemInfo,
};
use bollard::query_parameters::{
    CreateContainerOptions, ListContainersOptions, RemoveContainerOptions, StopContainerOptions,
};
use bollard::{API_DEFAULT_VERSION, Docker};
use std::collections::HashMap;
use std::fmt;
use std::time::Duration;
use tokio::time::timeout;
use uuid::Uuid;

/// Only worker containers carry these labels.
pub const DEPLOYMENT_LABEL: &str = "neoraptor.deployment";
pub const ATTEMPT_LABEL: &str = "neoraptor.attempt";
pub const EPOCH_LABEL: &str = "neoraptor.epoch";
/// More labelled containers than this are not cleaned up, but reported.
pub const MAX_CONTAINERS: usize = 32;

const NAME_PREFIX: &str = "neoraptor-worker-";
/// For one call, including the whole answer, or for a stop or a removal with the inspection
/// that confirms it. The client's own limit ends earlier, at the
/// first byte of the answer.
const CALL_LIMIT: Duration = Duration::from_secs(5);
const CLIENT_LIMIT_SECONDS: u64 = 10;
/// How long a worker may take to end by itself. Then Docker kills it.
const GRACE_SECONDS: i32 = 2;
const NEVER: &str = "0001-01-01T00:00:00Z";

/// The name of the only container that a claim may have.
pub fn worker_name(worker_identity: Uuid) -> String {
    format!("{NAME_PREFIX}{worker_identity}")
}

/// Whether the name has the exact form of [`worker_name`].
pub(crate) fn is_worker_name(name: &str) -> bool {
    name.strip_prefix(NAME_PREFIX)
        .and_then(|identity| identity.parse().ok())
        .is_some_and(|identity| worker_name(identity) == name)
}

/// Unless Docker refused, the request may still take effect.
#[derive(Debug)]
pub(crate) enum EngineError {
    TimedOut,
    /// Docker answered with an error.
    Refused(String),
    /// The connection or the answer is unusable.
    Failed(String),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TimedOut => "Docker did not answer in time",
            Self::Refused(detail) | Self::Failed(detail) => detail,
        })
    }
}

impl From<Error> for EngineError {
    fn from(error: Error) -> Self {
        match error {
            Error::RequestTimeoutError => Self::TimedOut,
            refusal @ Error::DockerResponseServerError { .. } => {
                Self::Refused(brief(&refusal.to_string()))
            }
            other => Self::Failed(brief(&other.to_string())),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Container {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) labels: HashMap<String, String>,
}

#[derive(Debug)]
pub(crate) struct Inspected {
    pub(crate) container: Container,
    pub(crate) has_ended: bool,
    /// Whether it was ever started.
    pub(crate) ran: bool,
    pub(crate) exit_code: Option<i64>,
    pub(crate) out_of_memory: bool,
    /// The digest that Docker itself reports.
    pub(crate) image: Option<String>,
    /// Whether it can write to storage without a limit. An image can ask for that.
    pub(crate) has_volume: bool,
}

#[derive(Debug)]
pub(crate) struct Created {
    pub(crate) id: String,
    /// Docker may drop a restriction that the host does not support, and only warn.
    pub(crate) warnings: Vec<String>,
}

#[derive(Debug)]
pub(crate) struct Engine(Docker);

impl Engine {
    pub(crate) async fn connect(socket: &str) -> Result<Self, EngineError> {
        let docker = Docker::connect_with_unix(socket, CLIENT_LIMIT_SECONDS, API_DEFAULT_VERSION)?;
        // An older Docker refuses a newer client. It must still be cleaned up and reported.
        Ok(Self(within(CALL_LIMIT, docker.negotiate_version()).await?))
    }

    pub(crate) async fn info(&self) -> Result<SystemInfo, EngineError> {
        within(CALL_LIMIT, self.0.info()).await
    }

    /// The deployment's containers, also stopped ones: at most one more than
    /// [`MAX_CONTAINERS`].
    pub(crate) async fn labelled(&self, deployment: Uuid) -> Result<Vec<Container>, EngineError> {
        let options = ListContainersOptions {
            all: true,
            limit: i32::try_from(MAX_CONTAINERS + 1).ok(),
            filters: Some(HashMap::from([(
                "label".to_owned(),
                vec![format!("{DEPLOYMENT_LABEL}={deployment}")],
            )])),
            ..ListContainersOptions::default()
        };
        within(CALL_LIMIT, self.0.list_containers(Some(options)))
            .await?
            .into_iter()
            .map(|summary| {
                Ok(Container {
                    id: summary.id.ok_or_else(|| incomplete("ID"))?,
                    name: summary
                        .names
                        .and_then(|names| names.into_iter().next())
                        .map(own_name)
                        .ok_or_else(|| incomplete("name"))?,
                    labels: summary.labels.unwrap_or_default(),
                })
            })
            .collect()
    }

    /// `None` only if Docker says that there is no such container.
    pub(crate) async fn inspect(&self, reference: &str) -> Result<Option<Inspected>, EngineError> {
        let Some(found) = about_one(self.0.inspect_container(reference, None)).await? else {
            return Ok(None);
        };
        let state = found.state.ok_or_else(|| incomplete("state"))?;
        let status = state.status.ok_or_else(|| incomplete("status"))?;
        let started_at = state.started_at.ok_or_else(|| incomplete("start time"))?;
        Ok(Some(Inspected {
            container: Container {
                id: found.id.ok_or_else(|| incomplete("ID"))?,
                name: found.name.map(own_name).ok_or_else(|| incomplete("name"))?,
                labels: found
                    .config
                    .and_then(|config| config.labels)
                    .unwrap_or_default(),
            },
            has_ended: matches!(status, Status::CREATED | Status::EXITED | Status::DEAD),
            ran: started_at != NEVER,
            exit_code: state.exit_code,
            // If Docker does not say, this is not a clean end.
            out_of_memory: state.oom_killed.unwrap_or(true),
            image: found.image,
            has_volume: has_volume(&found.mounts.unwrap_or_default()),
        }))
    }

    /// `None` only if Docker says that there is no such network.
    pub(crate) async fn network(&self, name: &str) -> Result<Option<NetworkInspect>, EngineError> {
        about_one(self.0.inspect_network(name, None)).await
    }

    /// Nothing is pulled: a missing image is refused.
    pub(crate) async fn create(
        &self,
        name: &str,
        body: ContainerCreateBody,
        limit: Duration,
    ) -> Result<Created, EngineError> {
        let options = CreateContainerOptions {
            name: Some(name.to_owned()),
            ..CreateContainerOptions::default()
        };
        let created = within(limit, self.0.create_container(Some(options), body)).await?;
        Ok(Created {
            id: created.id,
            warnings: created.warnings,
        })
    }

    pub(crate) async fn start(&self, id: &str, limit: Duration) -> Result<(), EngineError> {
        let start = self.0.start_container(id, None);
        within(limit, start).await.map(|_| ())
    }

    /// Ends the container, and returns the inspection that shows its end. `None` if Docker
    /// has no such container.
    pub(crate) async fn stop(&self, id: &str) -> Result<Option<Inspected>, EngineError> {
        in_total(self.stop_and_inspect(id)).await
    }

    async fn stop_and_inspect(&self, id: &str) -> Result<Option<Inspected>, EngineError> {
        let options = StopContainerOptions {
            t: Some(GRACE_SECONDS),
            ..StopContainerOptions::default()
        };
        let stop = async {
            match self.0.stop_container(id, Some(options)).await {
                // It does not run, for example because it ended just before.
                Err(Error::DockerResponseServerError {
                    status_code: 304, ..
                }) => Ok(()),
                answer => answer.map(|_| ()),
            }
        };
        about_one(stop).await?;
        let found = self.inspect(id).await?;
        if found.as_ref().is_some_and(|found| !found.has_ended) {
            return Err(EngineError::Failed("the container still runs".to_owned()));
        }
        Ok(found)
    }

    /// Removes the container with its unnamed volumes, and returns only once an inspection
    /// finds none.
    pub(crate) async fn remove(&self, id: &str) -> Result<(), EngineError> {
        in_total(self.remove_and_inspect(id)).await
    }

    async fn remove_and_inspect(&self, id: &str) -> Result<(), EngineError> {
        let options = RemoveContainerOptions {
            v: true,
            ..RemoveContainerOptions::default()
        };
        about_one(self.0.remove_container(id, Some(options))).await?;
        match self.inspect(id).await? {
            Some(_) => Err(EngineError::Failed(
                "the container is not removed yet".to_owned(),
            )),
            None => Ok(()),
        }
    }
}

/// One call to Docker, with our deadline.
async fn within<T>(
    limit: Duration,
    call: impl Future<Output = Result<T, Error>>,
) -> Result<T, EngineError> {
    match timeout(limit, call).await {
        Ok(answer) => Ok(answer?),
        Err(_) => Err(EngineError::TimedOut),
    }
}

/// Several calls that together may take as long as one.
async fn in_total<T>(
    calls: impl Future<Output = Result<T, EngineError>>,
) -> Result<T, EngineError> {
    timeout(CALL_LIMIT, calls)
        .await
        .unwrap_or(Err(EngineError::TimedOut))
}

/// The same for a call about one container: `None` if Docker says that it does not exist.
async fn about_one<T>(
    call: impl Future<Output = Result<T, Error>>,
) -> Result<Option<T>, EngineError> {
    within(CALL_LIMIT, async {
        match call.await {
            Ok(answer) => Ok(Some(answer)),
            Err(Error::DockerResponseServerError {
                status_code: 404, ..
            }) => Ok(None),
            Err(error) => Err(error),
        }
    })
    .await
}

fn incomplete(what: &str) -> EngineError {
    EngineError::Failed(format!("Docker gives a container without its {what}"))
}

/// Docker writes a slash before a container's own name.
fn own_name(name: String) -> String {
    match name.strip_prefix('/') {
        Some(own) => own.to_owned(),
        None => name,
    }
}

/// Everything but temporary storage in memory, which has a size limit.
fn has_volume(mounts: &[MountPoint]) -> bool {
    let is_temporary = |mount: &MountPoint| mount.typ.as_deref() == Some("tmpfs");
    !mounts.iter().all(is_temporary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_temporary_storage_is_no_volume() {
        let mount = |typ: Option<&str>| MountPoint {
            typ: typ.map(str::to_owned),
            ..MountPoint::default()
        };
        assert!(!has_volume(&[]));
        assert!(!has_volume(&[mount(Some("tmpfs"))]));
        for other in [Some("volume"), Some("bind"), None] {
            assert!(
                has_volume(&[mount(Some("tmpfs")), mount(other)]),
                "{other:?}"
            );
        }
    }
}
