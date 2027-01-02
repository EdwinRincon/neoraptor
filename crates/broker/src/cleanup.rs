//! Finishes claims, and removes containers that no claim accounts for: at the start, what
//! earlier brokers left, and after an attempt, its own.
//!
//! Only a container that is exactly ours is touched. Every step is recorded after Docker
//! confirmed it, so a crash here leaves work that the next start finishes.

use crate::docker::{
    ATTEMPT_LABEL, Container, DEPLOYMENT_LABEL, EPOCH_LABEL, Engine, Inspected, MAX_CONTAINERS,
    is_worker_name, worker_name,
};
use crate::report::{Blocker, CleanupProblem, DATABASE_LIMIT, DatabaseFailure, Failure, in_time};
use neoraptor::domain::{ExecutionOutcome, NotStartedReason};
use neoraptor_db::broker::{
    BrokerEpoch, LaunchProgress, UnfinishedClaim, WorkerEnd, confirm_cleanup, record_outcome,
    record_worker_end, unfinished_claims,
};
use sqlx::PgPool;
use uuid::Uuid;

/// Adds what could not be cleaned up to `blockers`. An error ends the start.
pub(crate) async fn run(
    cleanup: &Cleanup<'_>,
    blockers: &mut Vec<Blocker>,
) -> Result<(), DatabaseFailure> {
    let claims = cleanup.claims().await?;
    // Before any claim is finished, because one that is finished no longer protects the
    // containers that refer to it.
    let containers = match cleanup.containers().await {
        Ok(containers) => containers,
        Err(blocker) => {
            blockers.push(blocker);
            return Ok(());
        }
    };
    // The containers that the claims account for, so they are not reported twice.
    let mut seen = Vec::new();
    for claim in &claims {
        let outcome = unwatched_outcome(claim);
        match cleanup.finish(claim, &containers, &mut seen, outcome).await {
            Ok(()) => {}
            Err(Failure::Database(failure)) => return Err(failure),
            Err(Failure::Problem(problem)) => blockers.push(Blocker::Claim {
                attempt_id: claim.attempt_id,
                problem,
            }),
        }
    }
    let strays = containers
        .into_iter()
        .filter(|container| !seen.contains(&container.id));
    blockers.extend(cleanup.remove_strays(strays, &claims).await);
    Ok(())
}

/// What every step needs: the broker's connections, and what makes a container its own.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Cleanup<'a> {
    pub(crate) pool: &'a PgPool,
    pub(crate) engine: &'a Engine,
    pub(crate) epoch: &'a BrokerEpoch,
    pub(crate) deployment: Uuid,
}

impl Cleanup<'_> {
    pub(crate) async fn claims(&self) -> Result<Vec<UnfinishedClaim>, DatabaseFailure> {
        in_time(DATABASE_LIMIT, unfinished_claims(self.pool, self.epoch)).await
    }

    /// All containers of the deployment, or why none of them may be touched.
    pub(crate) async fn containers(&self) -> Result<Vec<Container>, Blocker> {
        match self.engine.labelled(self.deployment).await {
            Ok(containers) if containers.len() > MAX_CONTAINERS => Err(Blocker::TooManyContainers),
            Ok(containers) => Ok(containers),
            Err(error) => Err(Blocker::ContainersUnknown(error.to_string())),
        }
    }

    /// Ends and removes the claim's container, and records the end, `outcome`, and the
    /// cleanup. Adds the containers that the claim accounts for to `seen`.
    pub(crate) async fn finish(
        &self,
        claim: &UnfinishedClaim,
        containers: &[Container],
        seen: &mut Vec<String>,
        outcome: ExecutionOutcome,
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
            let record = record_worker_end(pool, epoch, attempt, end, id);
            in_time(DATABASE_LIMIT, record).await?;
        }
        if let Some(id) = id {
            self.engine.remove(id).await?;
        }
        if !claim.outcome_recorded {
            let record = record_outcome(pool, epoch, attempt, outcome);
            in_time(DATABASE_LIMIT, record).await?;
        }
        in_time(DATABASE_LIMIT, confirm_cleanup(pool, epoch, attempt)).await?;
        Ok(())
    }

    /// Removes the claim's container, if it has one, and records nothing.
    pub(crate) async fn discard(&self, claim: &UnfinishedClaim) -> Result<(), Failure> {
        if let Some(found) = self.find(claim, &[], &mut Vec::new()).await? {
            self.engine.stop(&found.container.id).await?;
            self.engine.remove(&found.container.id).await?;
        }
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

    /// Returns what could not be removed.
    pub(crate) async fn remove_strays(
        &self,
        strays: impl Iterator<Item = Container>,
        claims: &[UnfinishedClaim],
    ) -> Vec<Blocker> {
        let mut blockers = Vec::new();
        for stray in strays {
            if let Err(problem) = self.remove_stray(&stray, claims).await {
                blockers.push(Blocker::Container {
                    id: stray.id,
                    problem,
                });
            }
        }
        blockers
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
const fn unwatched_outcome(claim: &UnfinishedClaim) -> ExecutionOutcome {
    if may_have_run(claim.progress) {
        ExecutionOutcome::Unknown
    } else if claim.denied {
        ExecutionOutcome::NotStarted(NotStartedReason::Denied)
    } else {
        ExecutionOutcome::NotStarted(NotStartedReason::LaunchFailed)
    }
}
