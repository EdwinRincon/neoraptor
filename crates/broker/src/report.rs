//! Why a start failed, or why no new work may start.

use crate::docker::{EngineError, MAX_CONTAINERS};
use crate::host::HostProblem;
use neoraptor_db::broker::BrokerError;
use std::fmt;
use uuid::Uuid;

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

/// A reason why no new work may start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Blocker {
    Host(HostProblem),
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

impl From<BrokerError> for StartError {
    fn from(error: BrokerError) -> Self {
        Self::Broker(error)
    }
}

impl From<EngineError> for StartError {
    fn from(error: EngineError) -> Self {
        match error {
            EngineError::TimedOut => Self::DockerTimedOut,
            EngineError::Failed(detail) => Self::Docker(detail),
        }
    }
}

impl From<EngineError> for CleanupProblem {
    fn from(error: EngineError) -> Self {
        Self::Unconfirmed(match error {
            EngineError::TimedOut => "Docker did not answer in time".to_owned(),
            EngineError::Failed(detail) => detail,
        })
    }
}

impl fmt::Display for Blocker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Host(problem) => problem.fmt(f),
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
