//! The calls to Docker, each with a deadline, and the names of worker containers.

use crate::report::brief;
use bollard::errors::Error;
use bollard::models::{ContainerStateStatusEnum as Status, SystemInfo};
use bollard::query_parameters::{
    ListContainersOptions, RemoveContainerOptions, StopContainerOptions,
};
use bollard::{API_DEFAULT_VERSION, Docker};
use std::collections::HashMap;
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
/// For one call, including the whole answer. The client's own limit ends earlier, at the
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

/// An error or a timeout says nothing about the container.
#[derive(Debug)]
pub(crate) enum EngineError {
    TimedOut,
    Failed(String),
}

impl From<Error> for EngineError {
    fn from(error: Error) -> Self {
        match error {
            Error::RequestTimeoutError => Self::TimedOut,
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
}

#[derive(Debug)]
pub(crate) struct Engine(Docker);

impl Engine {
    pub(crate) async fn connect(socket: &str) -> Result<Self, EngineError> {
        let docker = Docker::connect_with_unix(socket, CLIENT_LIMIT_SECONDS, API_DEFAULT_VERSION)?;
        // An older Docker refuses a newer client. It must still be cleaned up and reported.
        Ok(Self(within(docker.negotiate_version()).await?))
    }

    pub(crate) async fn info(&self) -> Result<SystemInfo, EngineError> {
        within(self.0.info()).await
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
        within(self.0.list_containers(Some(options)))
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
        }))
    }

    /// Ends the container, and returns only once an inspection shows that it ended.
    pub(crate) async fn stop(&self, id: &str) -> Result<(), EngineError> {
        let options = StopContainerOptions {
            t: Some(GRACE_SECONDS),
            ..StopContainerOptions::default()
        };
        about_one(self.0.stop_container(id, Some(options))).await?;
        match self.inspect(id).await? {
            Some(found) if !found.has_ended => {
                Err(EngineError::Failed("the container still runs".to_owned()))
            }
            _ => Ok(()),
        }
    }

    /// Removes the container with its unnamed volumes, and returns only once an inspection
    /// finds none.
    pub(crate) async fn remove(&self, id: &str) -> Result<(), EngineError> {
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
async fn within<T>(call: impl Future<Output = Result<T, Error>>) -> Result<T, EngineError> {
    match timeout(CALL_LIMIT, call).await {
        Ok(answer) => Ok(answer?),
        Err(_) => Err(EngineError::TimedOut),
    }
}

/// The same for a call about one container: `None` if Docker says that it does not exist.
async fn about_one<T>(
    call: impl Future<Output = Result<T, Error>>,
) -> Result<Option<T>, EngineError> {
    within(async {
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
