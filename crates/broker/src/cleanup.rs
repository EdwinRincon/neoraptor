//! Finishes the claims that earlier brokers left, and removes their stray containers.
//!
//! Only a container that is exactly ours is touched. Every step is recorded after Docker
//! confirmed it, so a crash here leaves work that the next start finishes.

use crate::docker::{
    ATTEMPT_LABEL, Container, DEPLOYMENT_LABEL, EPOCH_LABEL, Engine, EngineError, Inspected,
    MAX_CONTAINERS, is_worker_name, worker_name,
};
use crate::report::{Blocker, CleanupProblem};
use neoraptor::domain::{ExecutionOutcome, NotStartedReason};
use neoraptor_db::broker::{
    BrokerEpoch, BrokerError, LaunchProgress, UnfinishedClaim, WorkerEnd, confirm_cleanup,
    record_outcome, record_worker_end, unfinished_claims,
};
use sqlx::PgPool;
use uuid::Uuid;

/// Adds what could not be cleaned up to `blockers`. An error ends the start.
pub(crate) async fn run(
    pool: &PgPool,
    engine: &Engine,
    epoch: &BrokerEpoch,
    deployment: Uuid,
    blockers: &mut Vec<Blocker>,
) -> Result<(), BrokerError> {
    let cleanup = Cleanup {
        pool,
        engine,
        epoch,
        deployment,
    };
    let claims = unfinished_claims(pool, epoch).await?;
    // Before any claim is finished, because one that is finished no longer protects the
    // containers that refer to it.
    let containers = match engine.labelled(deployment).await {
        Ok(containers) => containers,
        Err(error) => {
            let detail = CleanupProblem::from(error).to_string();
            blockers.push(Blocker::ContainersUnknown(detail));
            return Ok(());
        }
    };
    if containers.len() > MAX_CONTAINERS {
        blockers.push(Blocker::TooManyContainers);
        return Ok(());
    }
    // The containers that the claims account for, so they are not reported twice.
    let mut seen = Vec::new();
    for claim in &claims {
        match cleanup.finish(claim, &containers, &mut seen).await {
            Ok(()) => {}
            Err(Failure::Broker(error)) => return Err(error),
            Err(Failure::Problem(problem)) => blockers.push(Blocker::Claim {
                attempt_id: claim.attempt_id,
                problem,
            }),
        }
    }
    for container in containers {
        if seen.contains(&container.id) {
            continue;
        }
        if let Err(problem) = cleanup.remove_stray(&container, &claims).await {
            blockers.push(Blocker::Container {
                id: container.id,
                problem,
            });
        }
    }
    Ok(())
}

enum Failure {
    /// The database refused. This broker may be replaced, so it must stop.
    Broker(BrokerError),
    /// Only this claim stays unfinished.
    Problem(CleanupProblem),
}

impl From<BrokerError> for Failure {
    fn from(error: BrokerError) -> Self {
        Self::Broker(error)
    }
}

impl From<EngineError> for Failure {
    fn from(error: EngineError) -> Self {
        Self::Problem(error.into())
    }
}

struct Cleanup<'a> {
    pool: &'a PgPool,
    engine: &'a Engine,
    epoch: &'a BrokerEpoch,
    deployment: Uuid,
}

impl Cleanup<'_> {
    async fn finish(
        &self,
        claim: &UnfinishedClaim,
        containers: &[Container],
        seen: &mut Vec<String>,
    ) -> Result<(), Failure> {
        let found = self.find(claim, containers, seen).await?;
        let id = found.as_ref().map(|found| found.container.id.as_str());
        if let Some(found) = &found {
            if !found.has_ended {
                self.engine.stop(&found.container.id).await?;
            }
            if found.ran && !may_have_run(claim.progress) {
                return Err(Failure::Problem(CleanupProblem::RanWithoutStart));
            }
        }
        if containers.iter().any(|other| is_second(other, claim)) {
            return Err(Failure::Problem(CleanupProblem::DifferentContainer));
        }

        let (pool, epoch, attempt) = (self.pool, self.epoch, claim.attempt_id);
        if claim.worker_end.is_none() {
            let end = match id {
                Some(_) => WorkerEnd::Stopped,
                None => WorkerEnd::Absent,
            };
            record_worker_end(pool, epoch, attempt, end, id).await?;
        }
        if let Some(id) = id {
            self.engine.remove(id).await?;
        }
        if !claim.outcome_recorded {
            record_outcome(pool, epoch, attempt, outcome(claim)).await?;
        }
        confirm_cleanup(pool, epoch, attempt).await?;
        Ok(())
    }

    /// The claim's container. `None` only if Docker has neither the worker's name, nor the
    /// recorded ID, nor a container that had the name when they were listed.
    async fn find(
        &self,
        claim: &UnfinishedClaim,
        containers: &[Container],
        seen: &mut Vec<String>,
    ) -> Result<Option<Inspected>, Failure> {
        let recorded = claim.container_id.as_deref();
        let name = worker_name(claim.worker_identity);
        let listed = containers.iter().filter(|other| other.name == name);
        let listed: Vec<&str> = listed.map(|other| other.id.as_str()).collect();
        // First, so that a failed inspection is reported only for the claim.
        seen.extend(listed.iter().map(|&id| id.to_owned()));
        let Some(found) = self.engine.inspect(&name).await? else {
            for id in recorded.into_iter().chain(listed) {
                if let Some(renamed) = self.engine.inspect(id).await? {
                    seen.push(renamed.container.id);
                    return Err(Failure::Problem(CleanupProblem::NotOurs));
                }
            }
            return Ok(None);
        };

        let container = &found.container;
        seen.push(container.id.clone());
        if !self.has_labels(container, claim) {
            return Err(Failure::Problem(CleanupProblem::NotOurs));
        }
        let is_another = recorded.is_some_and(|recorded| recorded != container.id);
        if is_another || !may_have_container(claim.progress) {
            return Err(Failure::Problem(CleanupProblem::DifferentContainer));
        }
        Ok(Some(found))
    }

    fn has_labels(&self, container: &Container, claim: &UnfinishedClaim) -> bool {
        label(container, DEPLOYMENT_LABEL) == Some(self.deployment.to_string().as_str())
            && label(container, ATTEMPT_LABEL) == Some(claim.attempt_id.to_string().as_str())
            && label(container, EPOCH_LABEL) == Some(claim.owner_epoch.to_string().as_str())
    }

    /// Removes a container of the deployment that no unfinished claim accounts for.
    async fn remove_stray(
        &self,
        container: &Container,
        claims: &[UnfinishedClaim],
    ) -> Result<(), CleanupProblem> {
        // It may be evidence about that claim.
        if claims.iter().any(|claim| refers_to(container, claim)) {
            return Err(CleanupProblem::DifferentContainer);
        }
        if !is_worker(container) {
            return Err(CleanupProblem::NotOurs);
        }
        self.engine.stop(&container.id).await?;
        self.engine.remove(&container.id).await?;
        Ok(())
    }
}

fn label<'a>(container: &'a Container, name: &str) -> Option<&'a str> {
    container.labels.get(name).map(String::as_str)
}

fn refers_to(container: &Container, claim: &UnfinishedClaim) -> bool {
    container.name == worker_name(claim.worker_identity)
        || label(container, ATTEMPT_LABEL) == Some(claim.attempt_id.to_string().as_str())
}

/// Whether the container names the claim's attempt, but is not the claim's own.
fn is_second(container: &Container, claim: &UnfinishedClaim) -> bool {
    refers_to(container, claim) && container.name != worker_name(claim.worker_identity)
}

/// Whether the name and labels have exactly the form that a broker writes.
fn is_worker(container: &Container) -> bool {
    let attempt = label(container, ATTEMPT_LABEL).is_some_and(|text| {
        text.parse::<Uuid>()
            .is_ok_and(|attempt| attempt.to_string() == text)
    });
    let epoch = label(container, EPOCH_LABEL).is_some_and(|text| {
        text.parse::<i64>()
            .is_ok_and(|epoch| epoch > 0 && epoch.to_string() == text)
    });
    is_worker_name(&container.name) && attempt && epoch
}

/// Whether Docker may have been asked to create the container.
const fn may_have_container(progress: LaunchProgress) -> bool {
    match progress {
        LaunchProgress::Reserved | LaunchProgress::Claimed | LaunchProgress::LaunchAuthorized => {
            false
        }
        LaunchProgress::CreateRequested
        | LaunchProgress::ContainerCreated
        | LaunchProgress::StartRequested
        | LaunchProgress::WorkerStarted
        | LaunchProgress::LaunchFailed => true,
    }
}

/// Whether the worker may have run. A launch is recorded as failed only if it did not.
const fn may_have_run(progress: LaunchProgress) -> bool {
    match progress {
        LaunchProgress::StartRequested | LaunchProgress::WorkerStarted => true,
        LaunchProgress::Reserved
        | LaunchProgress::Claimed
        | LaunchProgress::LaunchAuthorized
        | LaunchProgress::CreateRequested
        | LaunchProgress::ContainerCreated
        | LaunchProgress::LaunchFailed => false,
    }
}

/// What is known about a worker that no broker watched to its end.
const fn outcome(claim: &UnfinishedClaim) -> ExecutionOutcome {
    if may_have_run(claim.progress) {
        ExecutionOutcome::Unknown
    } else if claim.denied {
        ExecutionOutcome::NotStarted(NotStartedReason::Denied)
    } else {
        ExecutionOutcome::NotStarted(NotStartedReason::LaunchFailed)
    }
}
