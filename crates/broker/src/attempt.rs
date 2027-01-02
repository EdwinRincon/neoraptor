//! One attempt, from its claim to its confirmed cleanup (docs/m1-protocol.md#broker-process).
//!
//! The order matters: each step is recorded before Docker is asked, and the fence is closed
//! before the worker is stopped.

use crate::cleanup::Cleanup;
use crate::deadline::Deadline;
use crate::docker::{EngineError, Inspected, worker_name};
use crate::fence::{self, Counters};
use crate::report::{
    AttemptReport, Blocker, DATABASE_LIMIT, DatabaseFailure, Failure, StopReason, in_time,
};
use crate::{network, worker};
use neoraptor::domain::{ExecutionOutcome, NotStartedReason};
use neoraptor_db::broker::{
    BrokerError, LaunchProgress, PendingAttempt, Recorded, authorize_launch,
    cancellation_requested, claim_attempt, record_created, record_launch_failed, record_started,
    request_create, request_start,
};
use std::future::{pending, poll_fn};
use std::pin::{Pin, pin};
use std::task::Poll;
use std::time::{Duration, Instant, SystemTime};
use tokio::time::{sleep, timeout};

const CHECK_EVERY: Duration = Duration::from_millis(500);
/// How long the database, Docker, or the fence may be unreadable before the worker is
/// stopped.
const LOST_AFTER: Duration = Duration::from_secs(2);
/// For a database write between the request to start and the closing of the fence.
const WATCH_WRITE_LIMIT: Duration = Duration::from_secs(2);
/// For creating and starting the container together.
const LAUNCH_LIMIT: Duration = Duration::from_secs(5);

const LAUNCH_FAILED: ExecutionOutcome =
    ExecutionOutcome::NotStarted(NotStartedReason::LaunchFailed);

/// Launches a reserved attempt at most once, and returns when it is finished and removed.
/// Adds to `blockers` what is wrong with the host.
pub(crate) async fn run(
    cleanup: Cleanup<'_>,
    pending: &PendingAttempt,
    blockers: &mut Vec<Blocker>,
) -> Result<AttemptReport, Failure> {
    let attempt = Attempt { cleanup, pending };
    if let Some(reason) = attempt.refusal().await? {
        let outcome = ExecutionOutcome::NotStarted(reason);
        return attempt.finish(outcome, None, None).await;
    }
    // After the claim, because an attempt that is not claimed could not be ended.
    let problems = attempt.host_problems().await?;
    if !problems.is_empty() {
        blockers.extend(problems);
        return attempt.finish(LAUNCH_FAILED, None, None).await;
    }
    match attempt.launch(blockers).await {
        Ok(Launch::Watched(watched)) => attempt.conclude(watched, blockers).await,
        Ok(Launch::NotStarted(reason)) => {
            close_fence(blockers).await;
            let outcome = ExecutionOutcome::NotStarted(reason);
            attempt.finish(outcome, None, None).await
        }
        Err(failure) => {
            close_fence(blockers).await;
            if may_finish_after(&failure) {
                // The first failure is the one to report.
                let _ = attempt.finish(LAUNCH_FAILED, None, None).await;
            }
            Err(failure)
        }
    }
}

enum Launch {
    /// Docker was never asked to start the worker.
    NotStarted(NotStartedReason),
    Watched(Watched),
}

/// A worker whose watch ended. It may still run, and the fence is still open.
struct Watched {
    container: String,
    deadline: Deadline,
    /// Read before the fence was opened.
    counters: Counters,
    start: Start,
    end: End,
}

/// What is known about the request to start the worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Start {
    NotSent,
    Refused,
    /// The worker may have run, or may still start.
    Unanswered,
    Confirmed,
}

/// Why the watch ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// The worker ended while the fence was still open.
    Itself {
        /// With exit code 0, and not because it ran out of memory.
        clean: bool,
    },
    Stopped(StopReason),
}

type Ended = Result<End, DatabaseFailure>;

struct Attempt<'a> {
    cleanup: Cleanup<'a>,
    pending: &'a PendingAttempt,
}

impl Attempt<'_> {
    /// Claims the attempt and decides for the last time whether it may launch.
    async fn refusal(&self) -> Result<Option<NotStartedReason>, DatabaseFailure> {
        let (pool, epoch) = (self.cleanup.pool, self.cleanup.epoch);
        let id = self.pending.attempt_id;
        in_time(DATABASE_LIMIT, claim_attempt(pool, epoch, id)).await?;
        let authorize = authorize_launch(pool, epoch, id, SystemTime::now);
        match in_time(DATABASE_LIMIT, authorize).await {
            Ok(_) => Ok(None),
            Err(DatabaseFailure::Broker(BrokerError::Denied)) => Ok(Some(NotStartedReason::Denied)),
            Err(DatabaseFailure::Broker(BrokerError::Cancelled)) => {
                Ok(Some(NotStartedReason::Cancelled))
            }
            Err(failure) => Err(failure),
        }
    }

    /// Checks what the start checked, as far as it can change, and the approved fixture.
    async fn host_problems(&self) -> Result<Vec<Blocker>, DatabaseFailure> {
        let Self { cleanup, pending } = self;
        let mut problems = Vec::new();
        if fence::check_closed().await.is_err() {
            problems.push(Blocker::FenceChanged);
        }
        let address = pending.endpoint.address();
        let network = network::check(cleanup.engine, address, &pending.fixture_image).await;
        problems.extend(network.err().map(Blocker::Network));

        let claims = cleanup.claims().await?;
        match cleanup.containers().await {
            Ok(strays) => {
                problems.extend(cleanup.remove_strays(strays.into_iter(), &claims).await);
            }
            Err(blocker) => problems.push(blocker),
        }
        Ok(problems)
    }

    /// Creates the container, opens the fence, and starts and watches the worker.
    async fn launch(&self, blockers: &mut Vec<Blocker>) -> Result<Launch, Failure> {
        let (pool, epoch) = (self.cleanup.pool, self.cleanup.epoch);
        let id = self.pending.attempt_id;
        let cancelled = Launch::NotStarted(NotStartedReason::Cancelled);
        let failed = Launch::NotStarted(NotStartedReason::LaunchFailed);

        let request = in_time(DATABASE_LIMIT, request_create(pool, epoch, id)).await;
        if !is_permitted(request, LaunchProgress::CreateRequested)? {
            return Ok(cancelled);
        }
        let asked = Instant::now();
        let Some(container) = self.create().await? else {
            return Ok(failed);
        };
        let start_limit = LAUNCH_LIMIT.saturating_sub(asked.elapsed());
        let record = record_created(pool, epoch, id, &container);
        in_time(DATABASE_LIMIT, record).await?;

        let runtime = self.pending.limits.execution_runtime();
        let policy_ends = self.pending.policy_ends;
        let deadline = Deadline::new(Instant::now(), SystemTime::now(), runtime, policy_ends);
        let request = in_time(WATCH_WRITE_LIMIT, request_start(pool, epoch, id)).await;
        if !is_permitted(request, LaunchProgress::StartRequested)? {
            return Ok(cancelled);
        }
        let Some(counters) = self.open_fence(&deadline, blockers).await else {
            return Ok(failed);
        };
        let (start, end) = self.watch(&container, deadline, start_limit).await?;
        Ok(Launch::Watched(Watched {
            container,
            deadline,
            counters,
            start,
            end,
        }))
    }

    /// The new container's ID. `None` if the launch failed and can be recorded as failed.
    async fn create(&self) -> Result<Option<String>, Failure> {
        let Cleanup {
            engine,
            epoch,
            deployment,
            ..
        } = self.cleanup;
        let name = worker_name(self.pending.worker_identity);
        let body = worker::configuration(deployment, epoch, self.pending);
        let error = match engine.create(&name, body, LAUNCH_LIMIT).await {
            Ok(created) if !created.warnings.is_empty() => return Ok(None),
            Ok(created) => {
                let found = engine.inspect(&created.id).await?;
                let is_restricted = found.is_some_and(|found| !found.has_volume);
                return Ok(is_restricted.then_some(created.id));
            }
            Err(error) => error,
        };
        if matches!(error, EngineError::Refused(_)) && engine.inspect(&name).await?.is_none() {
            return Ok(None);
        }
        // Docker may still create one, so the claim stays unfinished in every case.
        match self.discard().await {
            Err(failure) if !may_finish_after(&failure) => Err(failure),
            Ok(()) | Err(_) => Err(error.into()),
        }
    }

    async fn discard(&self) -> Result<(), Failure> {
        let claim = self.claim().await?;
        self.cleanup.discard(&claim).await
    }

    /// Returns the counters from before. `None` if the worker must not start.
    async fn open_fence(
        &self,
        deadline: &Deadline,
        blockers: &mut Vec<Blocker>,
    ) -> Option<Counters> {
        let port = self.pending.endpoint.port();
        let Ok(counters) = fence::counters().await else {
            add(blockers, Blocker::FenceChanged);
            return None;
        };
        let lasts = deadline.entry_lasts(Instant::now(), SystemTime::now())?;
        if fence::open(port, lasts).await.is_err() {
            add(blockers, Blocker::FenceChanged);
            return None;
        }
        let as_expected = self.fence_is_as_expected().await;
        // The commands above may have used up the time, and then nothing may start.
        if deadline.time_left(Instant::now()).is_zero() {
            return None;
        }
        if !as_expected {
            add(blockers, Blocker::FenceChanged);
            return None;
        }
        Some(counters)
    }

    /// Whether the only open entry is the approved one. `false` if the rules cannot be read.
    async fn fence_is_as_expected(&self) -> bool {
        let port = self.pending.endpoint.port();
        let rules = fence::rules().await;
        rules.is_ok_and(|found| fence::open_problem(&found, port).is_none())
    }

    /// Starts the worker, and returns when it ended or must be stopped. All checks run at
    /// the same time, so one that hangs delays no other, and nothing delays the deadline.
    async fn watch(
        &self,
        container: &str,
        deadline: Deadline,
        start_limit: Duration,
    ) -> Result<(Start, End), DatabaseFailure> {
        let Cleanup { pool, engine, .. } = self.cleanup;
        let attempt_id = self.pending.attempt_id;
        let port = self.pending.endpoint.port();
        let mut start = Start::NotSent;

        let end = {
            let timer = pin!(async {
                sleep(deadline.time_left(Instant::now())).await;
                Ok(End::Stopped(StopReason::Deadline))
            });
            let policy = pin!(async {
                while !deadline.policy_has_ended(SystemTime::now()) {
                    sleep(CHECK_EVERY).await;
                }
                Ok(End::Stopped(StopReason::PolicyEnded))
            });
            let cancellation = pin!(repeat(StopReason::DatabaseLost, || async move {
                let requested = cancellation_requested(pool, attempt_id).await;
                let stop = End::Stopped(StopReason::CancellationRequested);
                requested.map(|requested| requested.then_some(stop))
            }));
            let docker = pin!(repeat(StopReason::DockerLost, || async move {
                let found = engine.inspect(container).await?;
                let missing = || EngineError::Failed("the container is missing".to_owned());
                found.as_ref().map(own_end).ok_or_else(missing)
            }));
            let fence = pin!(repeat(StopReason::FenceChanged, || async move {
                let problem = fence::open_problem(&fence::rules().await?, port);
                let stop = |_| End::Stopped(fence_stop(&deadline, Instant::now()));
                Ok::<_, String>(problem.map(stop))
            }));
            let worker = pin!(self.start(container, start_limit, &mut start));
            first(&mut [timer, policy, cancellation, docker, fence, worker]).await?
        };
        Ok((start, end))
    }

    /// Starts the worker once. Returns only if the start was not confirmed or not recorded.
    async fn start(&self, container: &str, limit: Duration, start: &mut Start) -> Ended {
        let Cleanup {
            pool,
            engine,
            epoch,
            ..
        } = self.cleanup;
        *start = Start::Unanswered;
        match engine.start(container, limit).await {
            Ok(()) => *start = Start::Confirmed,
            Err(EngineError::Refused(_)) => *start = Start::Refused,
            Err(EngineError::TimedOut | EngineError::Failed(_)) => {}
        }
        if *start != Start::Confirmed {
            let found = engine.inspect(container).await;
            let end = found.ok().flatten().as_ref().and_then(own_end);
            return Ok(end.unwrap_or(End::Stopped(StopReason::StartUnconfirmed)));
        }
        let record = record_started(pool, epoch, self.pending.attempt_id);
        match in_time(WATCH_WRITE_LIMIT, record).await {
            Ok(_) => pending().await,
            Err(DatabaseFailure::Broker(BrokerError::Superseded)) => {
                Err(DatabaseFailure::Broker(BrokerError::Superseded))
            }
            Err(_) => Ok(End::Stopped(StopReason::DatabaseLost)),
        }
    }

    /// Cuts the worker off, stops it, and records what happened to it.
    async fn conclude(
        &self,
        watched: Watched,
        blockers: &mut Vec<Blocker>,
    ) -> Result<AttemptReport, Failure> {
        let suspicious = match fence::counters().await {
            Ok(later) if watched.deadline.entry_existed(Instant::now()) => {
                watched.counters.rises(&later)
            }
            Ok(_) | Err(_) => None,
        };
        let end = match watched.end {
            End::Itself { .. } => {
                let as_expected = self.fence_is_as_expected().await;
                own_or_cut(watched.end, as_expected, &watched.deadline, Instant::now())
            }
            End::Stopped(_) => watched.end,
        };
        if end == End::Stopped(StopReason::FenceChanged) {
            add(blockers, Blocker::FenceChanged);
        }
        close_fence(blockers).await;

        let found = self.cleanup.engine.stop(&watched.container).await?;
        let outcome = outcome(watched.start, end, found.map(|found| found.ran));
        let stopped = match (end, outcome) {
            (End::Stopped(reason), ExecutionOutcome::Interrupted | ExecutionOutcome::Unknown) => {
                Some(reason)
            }
            _ => None,
        };
        self.finish(outcome, stopped, suspicious).await
    }

    /// Removes the container, and records the outcome and the cleanup.
    async fn finish(
        &self,
        outcome: ExecutionOutcome,
        stopped: Option<StopReason>,
        suspicious: Option<Vec<fence::CounterRise>>,
    ) -> Result<AttemptReport, Failure> {
        let Cleanup {
            pool,
            engine,
            epoch,
            deployment,
        } = self.cleanup;
        let attempt_id = self.pending.attempt_id;
        match outcome {
            ExecutionOutcome::NotStarted(NotStartedReason::LaunchFailed) => {
                let record = record_launch_failed(pool, epoch, attempt_id);
                in_time(DATABASE_LIMIT, record).await?;
            }
            // Missing if Docker did not confirm the start, or if it could not be recorded.
            ExecutionOutcome::Completed | ExecutionOutcome::Interrupted => {
                let record = record_started(pool, epoch, attempt_id);
                in_time(DATABASE_LIMIT, record).await?;
            }
            ExecutionOutcome::NotStarted(
                NotStartedReason::Denied | NotStartedReason::Cancelled,
            )
            | ExecutionOutcome::Unknown => {}
        }
        let claim = self.claim().await?;
        let containers = engine.labelled(deployment).await?;
        self.cleanup
            .finish(&claim, &containers, &mut Vec::new(), outcome)
            .await?;
        Ok(AttemptReport {
            attempt_id,
            outcome,
            stopped,
            suspicious,
        })
    }

    async fn claim(&self) -> Result<neoraptor_db::broker::UnfinishedClaim, DatabaseFailure> {
        let claims = self.cleanup.claims().await?;
        claims
            .into_iter()
            .find(|claim| claim.attempt_id == self.pending.attempt_id)
            .ok_or(DatabaseFailure::Broker(BrokerError::NotFound))
    }
}

/// Whether Docker may now be asked to do `step`. `false` if the attempt was cancelled.
fn is_permitted(
    request: Result<Recorded, DatabaseFailure>,
    step: LaunchProgress,
) -> Result<bool, DatabaseFailure> {
    match request {
        Ok(Recorded::Now) => Ok(true),
        // Docker may have been asked already, and nothing is asked twice.
        Ok(Recorded::Already) => Err(DatabaseFailure::Broker(BrokerError::OutOfOrder(step))),
        Err(DatabaseFailure::Broker(BrokerError::Cancelled)) => Ok(false),
        Err(failure) => Err(failure),
    }
}

/// Not if another broker is registered, or if Docker may still create the container.
fn may_finish_after(failure: &Failure) -> bool {
    match failure {
        Failure::Database(DatabaseFailure::Broker(error)) => {
            !matches!(error, BrokerError::Superseded)
        }
        Failure::Database(DatabaseFailure::TimedOut) => true,
        Failure::Problem(_) => false,
    }
}

async fn close_fence(blockers: &mut Vec<Blocker>) {
    if fence::close().await.is_err() {
        add(blockers, Blocker::FenceChanged);
    }
}

fn add(blockers: &mut Vec<Blocker>, blocker: Blocker) {
    if !blockers.contains(&blocker) {
        blockers.push(blocker);
    }
}

/// Repeats `check` until it finds an end, or until it had no answer for [`LOST_AFTER`].
async fn repeat<F, E>(lost: StopReason, check: impl Fn() -> F) -> Ended
where
    F: Future<Output = Result<Option<End>, E>>,
{
    let mut answered = Instant::now();
    loop {
        let asked = Instant::now();
        let left = LOST_AFTER.saturating_sub(asked - answered);
        match timeout(left, check()).await {
            Ok(Ok(Some(end))) => return Ok(end),
            Ok(Ok(None)) => answered = asked,
            Ok(Err(_)) | Err(_) if answered.elapsed() >= LOST_AFTER => {
                return Ok(End::Stopped(lost));
            }
            Ok(Err(_)) | Err(_) => {}
        }
        sleep(CHECK_EVERY.saturating_sub(asked.elapsed())).await;
    }
}

/// The result of the first of `futures` that is ready. An earlier one goes before a later
/// one.
async fn first<T>(futures: &mut [Pin<&mut (dyn Future<Output = T> + Send)>]) -> T {
    poll_fn(|context| {
        for future in futures.iter_mut() {
            if let Poll::Ready(result) = future.as_mut().poll(context) {
                return Poll::Ready(result);
            }
        }
        Poll::Pending
    })
    .await
}

/// How the worker ended by itself. `None` if it runs or never ran.
fn own_end(found: &Inspected) -> Option<End> {
    let clean = found.exit_code == Some(0) && !found.out_of_memory;
    (found.ran && found.has_ended).then_some(End::Itself { clean })
}

/// Why the worker must stop if the fence is not as expected at `now`. The entry ends by
/// itself around the deadline.
fn fence_stop(deadline: &Deadline, now: Instant) -> StopReason {
    if deadline.time_left(now).is_zero() {
        StopReason::Deadline
    } else {
        StopReason::FenceChanged
    }
}

/// `end`, which the worker reached by itself, if the fence was still as expected at `now`. If
/// not, the worker may have ended only because its connection was cut.
fn own_or_cut(end: End, fence_as_expected: bool, deadline: &Deadline, now: Instant) -> End {
    if !fence_as_expected && fence_stop(deadline, now) == StopReason::FenceChanged {
        End::Stopped(StopReason::FenceChanged)
    } else {
        end
    }
}

/// What is certain about the worker. `ran` is what Docker says after the stop, and `None` if
/// it has no such container any more.
fn outcome(start: Start, end: End, ran: Option<bool>) -> ExecutionOutcome {
    match (end, start, ran) {
        (End::Itself { clean: true }, _, _) => ExecutionOutcome::Completed,
        (End::Itself { clean: false }, _, _)
        | (End::Stopped(_), _, Some(true))
        | (End::Stopped(_), Start::Confirmed, None) => ExecutionOutcome::Interrupted,
        (End::Stopped(_), Start::NotSent, Some(false) | None)
        | (End::Stopped(_), Start::Refused, Some(false)) => LAUNCH_FAILED,
        // Docker may still start it, or it is gone and may have run.
        (End::Stopped(_), Start::Refused, None)
        | (End::Stopped(_), Start::Unanswered, Some(false) | None)
        | (End::Stopped(_), Start::Confirmed, Some(false)) => ExecutionOutcome::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docker::Container;
    use std::collections::HashMap;

    const STOPPED: End = End::Stopped(StopReason::Deadline);

    fn inspected(ran: bool, has_ended: bool, exit_code: i64, out_of_memory: bool) -> Inspected {
        Inspected {
            container: Container {
                id: "id".to_owned(),
                name: "name".to_owned(),
                labels: HashMap::new(),
            },
            has_ended,
            ran,
            exit_code: Some(exit_code),
            out_of_memory,
            image: None,
            has_volume: false,
        }
    }

    #[test]
    fn a_missing_entry_after_the_stop_time_is_the_deadline() {
        let (now, wall) = (Instant::now(), SystemTime::now());
        let runtime = Duration::from_secs(10);
        let deadline = Deadline::new(now, wall, runtime, wall + Duration::from_secs(60));
        let stop = now + Duration::from_secs(9);
        let before = stop - Duration::from_millis(1);
        assert_eq!(fence_stop(&deadline, before), StopReason::FenceChanged);
        assert_eq!(fence_stop(&deadline, stop), StopReason::Deadline);
    }

    #[test]
    fn an_end_without_the_expected_fence_is_not_the_workers_own() {
        let (now, wall) = (Instant::now(), SystemTime::now());
        let runtime = Duration::from_secs(10);
        let deadline = Deadline::new(now, wall, runtime, wall + Duration::from_secs(60));
        let clean = End::Itself { clean: true };
        let changed = End::Stopped(StopReason::FenceChanged);
        assert_eq!(own_or_cut(clean, true, &deadline, now), clean);
        assert_eq!(own_or_cut(clean, false, &deadline, now), changed);
        // The entry ends by itself around the deadline.
        let stop = now + Duration::from_secs(9);
        assert_eq!(own_or_cut(clean, false, &deadline, stop), clean);
    }

    #[test]
    fn an_outcome_follows_the_inspection() {
        use ExecutionOutcome::{Completed, Interrupted, Unknown};
        let itself = |found| own_end(&found).expect("it ended by itself");
        let after = |end| outcome(Start::Confirmed, end, Some(true));
        assert_eq!(after(itself(inspected(true, true, 0, false))), Completed);
        assert_eq!(after(itself(inspected(true, true, 1, false))), Interrupted);
        assert_eq!(after(itself(inspected(true, true, 0, true))), Interrupted);
        assert_eq!(own_end(&inspected(true, false, 0, false)), None);
        assert_eq!(own_end(&inspected(false, true, 0, false)), None);

        // The broker stopped it, so its exit code is not asked for.
        for (start, ran, expected) in [
            (Start::NotSent, Some(false), LAUNCH_FAILED),
            (Start::NotSent, None, LAUNCH_FAILED),
            (Start::Refused, Some(false), LAUNCH_FAILED),
            (Start::Refused, Some(true), Interrupted),
            (Start::Refused, None, Unknown),
            (Start::Unanswered, Some(false), Unknown),
            (Start::Unanswered, Some(true), Interrupted),
            (Start::Unanswered, None, Unknown),
            (Start::Confirmed, Some(false), Unknown),
            (Start::Confirmed, Some(true), Interrupted),
            (Start::Confirmed, None, Interrupted),
        ] {
            assert_eq!(outcome(start, STOPPED, ran), expected, "{start:?} {ran:?}");
        }
    }
}
