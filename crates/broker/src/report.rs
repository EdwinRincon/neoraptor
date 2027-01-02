//! How an attempt ended, why a start or an attempt failed, and why no new work may start.

use crate::docker::{EngineError, MAX_CONTAINERS};
use crate::fence::CounterRise;
use crate::host::HostProblem;
use crate::network::NetworkProblem;
use neoraptor::domain::ExecutionOutcome;
use neoraptor_db::broker::BrokerError;
use std::fmt;
use std::time::Duration;
use tokio::time::timeout;
use uuid::Uuid;

/// For a database call. Longer than the 10 seconds that a transaction waits for a lock.
pub(crate) const DATABASE_LIMIT: Duration = Duration::from_secs(15);

/// The start stopped. Nothing may run.
#[derive(Debug)]
pub enum StartError {
    /// Another broker runs on this host.
    AlreadyRunning,
    LockFile(std::io::Error),
    /// Docker failed before the registration, so nothing was changed.
    Docker(String),
    DockerTimedOut,
    DatabaseTimedOut,
    /// Includes [`BrokerError::Superseded`] and [`BrokerError::UnfinishedElsewhere`].
    Broker(BrokerError),
}

/// A finished attempt: its worker is removed, and its outcome and cleanup are recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptReport {
    pub attempt_id: Uuid,
    pub outcome: ExecutionOutcome,
    /// Why the broker stopped the worker. `None` if it ended by itself or never started.
    pub stopped: Option<StopReason>,
    /// Fence counters that must not rise and did. `None` if they could not be read while
    /// the fence entry still existed: a later reading proves nothing.
    pub suspicious: Option<Vec<CounterRise>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    Deadline,
    PolicyEnded,
    CancellationRequested,
    /// The database could not be read for 2 seconds.
    DatabaseLost,
    /// Docker could not be asked about the worker for 2 seconds.
    DockerLost,
    /// The fence differs from the expected one, or could not be read for 2 seconds.
    FenceChanged,
    /// Docker did not confirm the start, but the worker may run.
    StartUnconfirmed,
}

#[derive(Debug)]
pub enum AttemptError {
    /// See [`StartedBroker::blockers`](crate::StartedBroker::blockers). Nothing was done.
    DispatchDisabled,
    /// The attempt's end is not fully recorded. Its claim stays unfinished.
    Unfinished {
        attempt_id: Uuid,
        problem: CleanupProblem,
    },
    /// A database call did not answer in time, so it may or may not have been recorded.
    DatabaseTimedOut,
    /// After [`BrokerError::Superseded`], exit: another broker is registered.
    Broker(BrokerError),
}

/// A reason why no new work may start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Blocker {
    Host(HostProblem),
    /// The network, the fixture, or its configured address is not as required.
    Network(NetworkProblem),
    /// The fence changed during an attempt, or could not be read, opened, or closed.
    FenceChanged,
    /// Set before the attempt is claimed, and removed when its cleanup is confirmed. If it
    /// stays, restart the broker to clean up.
    Attempt {
        attempt_id: Uuid,
    },
    /// The claim stays unfinished, and its slot stays taken.
    Claim {
        attempt_id: Uuid,
        problem: CleanupProblem,
    },
    /// A container with this deployment's label that belongs to no unfinished claim.
    Container {
        id: String,
        problem: CleanupProblem,
    },
    /// More than [`MAX_CONTAINERS`]. None was touched.
    TooManyContainers,
    /// Docker could not list the containers. None was touched.
    ContainersUnknown(String),
    CleanupTimedOut,
}

/// Why a container could not be cleaned up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CleanupProblem {
    /// Its name or labels are not exactly ours. Not touched.
    NotOurs,
    /// Not the recorded container, one that was never requested, or a second one for the
    /// same attempt. Not touched.
    DifferentContainer,
    /// The database does not say that it was started, but it ran. Stopped and kept as
    /// evidence.
    RanWithoutStart,
    /// Docker failed or did not answer in time, so the last step was not recorded.
    Unconfirmed(String),
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRunning => f.write_str("another broker runs on this host"),
            Self::LockFile(error) => write!(f, "the lock file cannot be used: {error}"),
            Self::Docker(detail) => write!(f, "Docker failed: {detail}"),
            Self::DockerTimedOut => f.write_str("Docker did not answer in time"),
            Self::DatabaseTimedOut => f.write_str("the database did not answer in time"),
            Self::Broker(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for StartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::LockFile(error) => Some(error),
            Self::Broker(error) => Some(error),
            Self::AlreadyRunning
            | Self::Docker(_)
            | Self::DockerTimedOut
            | Self::DatabaseTimedOut => None,
        }
    }
}

impl From<DatabaseFailure> for StartError {
    fn from(failure: DatabaseFailure) -> Self {
        match failure {
            DatabaseFailure::TimedOut => Self::DatabaseTimedOut,
            DatabaseFailure::Broker(error) => Self::Broker(error),
        }
    }
}

impl fmt::Display for AttemptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DispatchDisabled => f.write_str("no new work may start"),
            Self::Unfinished {
                attempt_id,
                problem,
            } => write!(f, "attempt {attempt_id} is unfinished: {problem}"),
            Self::DatabaseTimedOut => f.write_str("the database did not answer in time"),
            Self::Broker(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for AttemptError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Broker(error) => Some(error),
            Self::DispatchDisabled | Self::Unfinished { .. } | Self::DatabaseTimedOut => None,
        }
    }
}

impl From<DatabaseFailure> for AttemptError {
    fn from(failure: DatabaseFailure) -> Self {
        match failure {
            DatabaseFailure::TimedOut => Self::DatabaseTimedOut,
            DatabaseFailure::Broker(error) => Self::Broker(error),
        }
    }
}

impl AttemptError {
    pub(crate) fn new(attempt_id: Uuid, failure: Failure) -> Self {
        match failure {
            Failure::Database(failure) => failure.into(),
            Failure::Problem(problem) => Self::Unfinished {
                attempt_id,
                problem,
            },
        }
    }
}

/// A database call that failed.
#[derive(Debug)]
pub(crate) enum DatabaseFailure {
    /// It may or may not have been recorded.
    TimedOut,
    Broker(BrokerError),
}

/// Why a claim could not be finished.
#[derive(Debug)]
pub(crate) enum Failure {
    /// This broker may be replaced, so it must stop.
    Database(DatabaseFailure),
    /// Only this claim stays unfinished.
    Problem(CleanupProblem),
}

impl From<DatabaseFailure> for Failure {
    fn from(failure: DatabaseFailure) -> Self {
        Self::Database(failure)
    }
}

impl From<EngineError> for Failure {
    fn from(error: EngineError) -> Self {
        Self::Problem(error.into())
    }
}

/// One database call, with our deadline.
pub(crate) async fn in_time<T>(
    limit: Duration,
    call: impl Future<Output = Result<T, BrokerError>>,
) -> Result<T, DatabaseFailure> {
    match timeout(limit, call).await {
        Ok(answer) => answer.map_err(DatabaseFailure::Broker),
        Err(_) => Err(DatabaseFailure::TimedOut),
    }
}

impl From<EngineError> for StartError {
    fn from(error: EngineError) -> Self {
        match error {
            EngineError::TimedOut => Self::DockerTimedOut,
            EngineError::Refused(detail) | EngineError::Failed(detail) => Self::Docker(detail),
        }
    }
}

impl From<EngineError> for CleanupProblem {
    fn from(error: EngineError) -> Self {
        Self::Unconfirmed(error.to_string())
    }
}

impl fmt::Display for Blocker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Host(problem) => problem.fmt(f),
            Self::Network(problem) => problem.fmt(f),
            Self::FenceChanged => {
                f.write_str("the fence changed during an attempt, or could not be used")
            }
            Self::Attempt { attempt_id } => {
                write!(f, "attempt {attempt_id} has no confirmed cleanup")
            }
            Self::Claim {
                attempt_id,
                problem,
            } => write!(f, "attempt {attempt_id} is not cleaned up: {problem}"),
            Self::Container { id, problem } => {
                write!(f, "container {id} is not cleaned up: {problem}")
            }
            Self::TooManyContainers => write!(
                f,
                "more than {MAX_CONTAINERS} containers have this deployment's label"
            ),
            Self::ContainersUnknown(detail) => {
                write!(f, "Docker could not list the containers: {detail}")
            }
            Self::CleanupTimedOut => f.write_str("the cleanup did not finish in time"),
        }
    }
}

impl fmt::Display for CleanupProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotOurs => f.write_str("a container's name or labels are not exactly ours"),
            Self::DifferentContainer => f.write_str("a container is not the recorded one"),
            Self::RanWithoutStart => {
                f.write_str("it ran, but no start is recorded; stopped and kept")
            }
            Self::Unconfirmed(detail) => f.write_str(detail),
        }
    }
}

/// Text from outside for one line of a report: short, and without control characters.
pub(crate) fn brief(text: &str) -> String {
    const LONGEST: usize = 200;
    text.trim()
        .chars()
        .take(LONGEST)
        .flat_map(char::escape_debug)
        .collect()
}
