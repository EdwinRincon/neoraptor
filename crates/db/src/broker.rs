//! What the broker records about a launch (docs/m1-protocol.md, "Claim fencing").
//! Runs as the broker role.
//!
//! The database refuses a broker that was replaced and a step out of order, however it
//! is written. These commands ask first, so the broker learns why.

use crate::authorization::{
    Evaluation, EvaluationError, StartIdentity, authorize, load_limits, timestamp,
};
use crate::events::{EventKind, NewEvent, append_next};
use crate::labels::labels;
use crate::locks::{RunAppendLock, lock_run_append, lock_run_authorization};
use crate::payload::Payload;
use crate::replay::{outcome_codes, parse_outcome};
use crate::storage::{StorageError, storage_source};
use crate::transaction::{begin_write, commit, lock_active_operator};
use neoraptor::config::{FixtureEndpoint, ImageDigest};
use neoraptor::domain::{ExecutionOutcome, NotStartedReason, ResourceLimits};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use std::net::Ipv4Addr;
use std::time::SystemTime;
use uuid::Uuid;

labels! {
    /// How far a launch got. The owning broker moves it one step at a time.
    LaunchProgress {
        Reserved => "reserved",
        Claimed => "claimed",
        LaunchAuthorized => "launch_authorized",
        CreateRequested => "create_requested",
        ContainerCreated => "container_created",
        StartRequested => "start_requested",
        WorkerStarted => "worker_started",
        LaunchFailed => "launch_failed",
    }
}

impl LaunchProgress {
    /// Whether `step` was recorded at or before this one. A failed launch does not say
    /// how far it got.
    fn includes(self, step: Self) -> bool {
        self == step || (self != Self::LaunchFailed && self as u8 > step as u8)
    }
}

/// The denials that are not about the approved request, so admission never records them.
const OPERATOR_NOT_ACTIVE: &str = "operator_not_active";
const DISPATCH_EXPIRED: &str = "dispatch_expired";

/// How long after its admission an attempt may still launch.
const DISPATCH_WINDOW_US: i64 = 30_000_000;

labels! {
    /// How the broker found that a worker is gone.
    WorkerEnd {
        Stopped => "stopped",
        Absent => "absent",
    }
}

/// Proof that this process registered as the deployment's broker. It stops working when
/// another broker registers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrokerEpoch {
    instance_id: Uuid,
    number: i64,
}

impl BrokerEpoch {
    /// Increases with each registration.
    pub const fn number(&self) -> i64 {
        self.number
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RegisterBroker<'a> {
    pub deployment_id: Uuid,
    /// Identifies the machine whose containers this broker can inspect.
    pub host_identity: &'a str,
}

/// The fact is durable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recorded {
    /// This request recorded it. Only this permits the Docker call that follows a step.
    Now,
    /// It was recorded before, so whether Docker was called is unknown: inspect.
    Already,
}

/// A claim whose container is not confirmed removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnfinishedClaim {
    pub attempt_id: Uuid,
    pub run_id: Uuid,
    /// The broker that claimed the attempt, and labelled the container.
    pub owner_epoch: i64,
    pub progress: LaunchProgress,
    /// Names the container.
    pub worker_identity: Uuid,
    pub container_id: Option<String>,
    pub worker_end: Option<WorkerEnd>,
    /// The final permission check refused the launch, so the outcome is
    /// [`NotStartedReason::Denied`].
    pub denied: bool,
    /// Whether an outcome is recorded. It stands: a later broker knows less.
    pub outcome_recorded: bool,
}

/// What the broker needs to launch an admitted attempt. All of it is immutable.
#[derive(Debug, Clone)]
pub struct PendingAttempt {
    pub attempt_id: Uuid,
    /// Names the container.
    pub worker_identity: Uuid,
    pub worker_image: ImageDigest,
    pub fixture_image: ImageDigest,
    pub endpoint: FixtureEndpoint,
    /// The approved ones.
    pub limits: ResourceLimits,
    pub policy_ends: SystemTime,
}

#[derive(Debug)]
pub enum BrokerError {
    /// Another broker registered. Make no further Docker call, and exit.
    Superseded,
    /// Another host has unfinished claims, which only that host can finish.
    UnfinishedElsewhere,
    /// The attempt has no claim.
    NotFound,
    /// An earlier broker claimed the attempt, so it can be finished but not launched.
    NotOwner,
    /// The step does not follow the one that is recorded.
    OutOfOrder(LaunchProgress),
    /// The final permission check refused the launch, for good. The run's history says why.
    Denied,
    /// Cancellation was requested, so nothing more may be created or started.
    Cancelled,
    /// The worker is recorded as gone, so nothing more may be created or started. After
    /// cleanup, no step can be recorded at all.
    WorkerEnded,
    /// The worker is not recorded as gone.
    WorkerNotEnded,
    /// The outcome contradicts what is recorded about the launch.
    OutcomeUnsupported,
    /// A different value is already recorded.
    Conflict,
    /// Stored state is missing or unreadable. Names what.
    Inconsistent(&'static str),
    Storage(StorageError),
}

impl std::fmt::Display for BrokerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Superseded => f.write_str("another broker replaced this one"),
            Self::UnfinishedElsewhere => f.write_str("another host has unfinished claims"),
            Self::NotFound => f.write_str("the attempt has no claim"),
            Self::NotOwner => f.write_str("an earlier broker claimed the attempt"),
            Self::OutOfOrder(progress) => {
                write!(f, "the launch is at step {}", progress.label())
            }
            Self::Denied => f.write_str("the launch is no longer permitted"),
            Self::Cancelled => f.write_str("cancellation was requested"),
            Self::WorkerEnded => f.write_str("the worker is recorded as gone"),
            Self::WorkerNotEnded => f.write_str("the worker is not recorded as gone"),
            Self::OutcomeUnsupported => f.write_str("the outcome contradicts the launch"),
            Self::Conflict => f.write_str("a different value is already recorded"),
            Self::Inconsistent(what) => write!(f, "stored state is inconsistent: {what}"),
            Self::Storage(e) => write!(f, "{e}"),
        }
    }
}

storage_source!(BrokerError);

impl From<EvaluationError> for BrokerError {
    fn from(error: EvaluationError) -> Self {
        match error {
            EvaluationError::NotFound => Self::Inconsistent("the attempt's approval"),
            EvaluationError::Inconsistent(what) => Self::Inconsistent(what),
            EvaluationError::Storage(e) => Self::Storage(e),
        }
    }
}

/// The two codes are raised by the triggers that fence brokers.
impl From<sqlx::Error> for BrokerError {
    fn from(error: sqlx::Error) -> Self {
        let code = error.as_database_error().and_then(|e| e.code());
        match code.as_deref() {
            Some("NR001") => Self::Superseded,
            Some("NR002") => Self::UnfinishedElsewhere,
            _ => Self::Storage(error.into()),
        }
    }
}

impl From<StorageError> for BrokerError {
    fn from(error: StorageError) -> Self {
        Self::Storage(error)
    }
}

/// Makes this process the deployment's broker and refuses every earlier one. Call it
/// once, while holding the host lock. After a lost commit, register again.
pub async fn register_broker(
    pool: &PgPool,
    request: &RegisterBroker<'_>,
) -> Result<BrokerEpoch, BrokerError> {
    let instance_id = Uuid::now_v7();
    let mut tx = begin_write(pool).await?;
    let number = sqlx::query_scalar(
        "INSERT INTO neoraptor.broker_instances (id, deployment_id, host_identity, started_at) \
         VALUES ($1, $2, $3, now()) RETURNING epoch",
    )
    .bind(instance_id)
    .bind(request.deployment_id)
    .bind(request.host_identity)
    .fetch_one(&mut *tx)
    .await?;
    commit(tx).await?;
    Ok(BrokerEpoch {
        instance_id,
        number,
    })
}

/// What a starting broker must finish before it launches anything. The execution slot
/// bounds how many there are.
pub async fn unfinished_claims(
    pool: &PgPool,
    epoch: &BrokerEpoch,
) -> Result<Vec<UnfinishedClaim>, BrokerError> {
    let mut tx = begin(pool, epoch).await?;
    let claims: Vec<ListedClaim> = sqlx::query_as(
        "SELECT c.attempt_id, a.run_id, a.request_id, c.launch_progress::text, \
                c.broker_instance_id, c.worker_identity, c.container_id, c.worker_end::text, \
                false AS cleaned_up, \
                EXISTS (SELECT 1 FROM neoraptor.run_events v \
                        WHERE v.run_id = a.run_id AND v.attempt_id = a.id \
                          AND v.kind = 'launch_denied') AS denied, \
                EXISTS (SELECT 1 FROM neoraptor.run_events v \
                        WHERE v.run_id = a.run_id AND v.attempt_id = a.id \
                          AND v.kind = 'attempt_outcome_recorded') AS outcome_recorded, \
                b.epoch AS owner_epoch \
         FROM neoraptor.execution_claims c \
         JOIN neoraptor.broker_instances b ON b.id = c.broker_instance_id \
         JOIN neoraptor.execution_attempts a ON a.id = c.attempt_id \
         WHERE c.broker_instance_id IS NOT NULL AND c.cleanup_confirmed_at IS NULL \
         ORDER BY c.attempt_id",
    )
    .fetch_all(&mut *tx)
    .await?;
    claims
        .into_iter()
        .map(|listed| {
            let claim = listed.claim;
            Ok(UnfinishedClaim {
                attempt_id: claim.attempt_id,
                run_id: claim.run_id,
                progress: claim.progress()?,
                worker_identity: claim.worker_identity,
                worker_end: claim.end()?,
                container_id: claim.container_id,
                denied: listed.denied,
                outcome_recorded: listed.outcome_recorded,
                owner_epoch: listed.owner_epoch,
            })
        })
        .collect()
}

/// The attempt in the execution slot whose claim is still `reserved`. Whether it may
/// launch is decided later, by [`authorize_launch`].
pub async fn next_attempt(pool: &PgPool) -> Result<Option<PendingAttempt>, BrokerError> {
    let mut conn = pool.acquire().await?;
    let stored: Option<StoredPending> = sqlx::query_as(
        "SELECT c.attempt_id, c.worker_identity, e.worker_image_digest, e.fixture_image_digest, \
                host(f.endpoint_ipv4) AS endpoint_ipv4, f.endpoint_port, v.resource_limits_id, \
                (extract(epoch FROM p.valid_until) * 1000000)::bigint AS policy_ends_us \
         FROM neoraptor.deployment_execution_slot s \
         JOIN neoraptor.execution_claims c ON c.attempt_id = s.active_attempt_id \
         JOIN neoraptor.execution_attempts a ON a.id = c.attempt_id \
         JOIN neoraptor.approvals v ON v.id = a.approval_id \
         JOIN neoraptor.scope_policies p ON p.id = v.policy_revision_id \
         JOIN neoraptor.fixture_config_revisions f ON f.id = v.fixture_config_revision_id \
         JOIN neoraptor.execution_config_revisions e ON e.id = v.execution_config_revision_id \
         WHERE s.slot_id = 1 AND c.launch_progress = 'reserved'",
    )
    .fetch_optional(&mut *conn)
    .await?;
    let Some(stored) = stored else {
        return Ok(None);
    };
    let limits = load_limits(&mut conn, stored.resource_limits_id).await?;
    stored.validate(limits).map(Some)
}

/// Whether somebody asked to stop the attempt. Takes no lock, so a busy run does not
/// delay the answer.
pub async fn cancellation_requested(pool: &PgPool, attempt_id: Uuid) -> Result<bool, BrokerError> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM neoraptor.run_events \
                        WHERE attempt_id = $1 AND kind = 'cancellation_requested')",
    )
    .bind(attempt_id)
    .fetch_one(pool)
    .await
    .map_err(BrokerError::from)
}

/// Makes this broker the only one that can launch the attempt.
pub async fn claim_attempt(
    pool: &PgPool,
    epoch: &BrokerEpoch,
    attempt_id: Uuid,
) -> Result<Recorded, BrokerError> {
    advance(pool, epoch, attempt_id, LaunchProgress::Claimed, None).await
}

/// Decides, once, whether the claimed attempt may still launch, from what is current while
/// this holds its locks. `clock` is read after the last one, because a policy can expire
/// during a wait. A refusal is recorded too and returned as [`BrokerError::Denied`].
pub async fn authorize_launch(
    pool: &PgPool,
    epoch: &BrokerEpoch,
    attempt_id: Uuid,
    clock: fn() -> SystemTime,
) -> Result<Recorded, BrokerError> {
    let step = LaunchProgress::LaunchAuthorized;
    let mut tx = begin(pool, epoch).await?;
    let admitted = find_admitted(&mut tx, attempt_id).await?;
    let start = admitted.start;
    let operator_active = lock_active_operator(&mut tx, admitted.started_by).await?;
    lock_run_authorization(&mut tx, start.run_id).await?;
    let Some(claim) = load_for_step(&mut tx, epoch, attempt_id, step, None).await? else {
        return Ok(Recorded::Already);
    };
    let append = lock_run_append(&mut tx, start.run_id).await?;
    if has_event(&mut tx, &append, attempt_id, EventKind::LaunchDenied).await? {
        return Err(BrokerError::Denied);
    }
    refuse_if_cancelled(&mut tx, &append, attempt_id).await?;

    let evaluation = authorize(&mut tx, &start, clock()).await?;
    let denial = if operator_active {
        let expired = evaluation.evaluated_at_us - admitted.at_us > DISPATCH_WINDOW_US;
        match evaluation.verdict {
            Err(denial) => Some(denial.reason()),
            Ok(()) => expired.then_some(DISPATCH_EXPIRED),
        }
    } else {
        Some(OPERATOR_NOT_ACTIVE)
    };
    let event = decision_event(&claim, epoch, &evaluation, denial);
    append_next(&mut tx, &append, &event).await?;
    if denial.is_none() {
        store_step(&mut tx, epoch, attempt_id, step, None).await?;
    }
    commit(tx).await?;
    if denial.is_some() {
        return Err(BrokerError::Denied);
    }
    Ok(Recorded::Now)
}

/// Call before asking Docker to create the container.
pub async fn request_create(
    pool: &PgPool,
    epoch: &BrokerEpoch,
    attempt_id: Uuid,
) -> Result<Recorded, BrokerError> {
    let step = LaunchProgress::CreateRequested;
    advance(pool, epoch, attempt_id, step, None).await
}

pub async fn record_created(
    pool: &PgPool,
    epoch: &BrokerEpoch,
    attempt_id: Uuid,
    container_id: &str,
) -> Result<Recorded, BrokerError> {
    let step = LaunchProgress::ContainerCreated;
    advance(pool, epoch, attempt_id, step, Some(container_id)).await
}

/// Call before asking Docker to start the container.
pub async fn request_start(
    pool: &PgPool,
    epoch: &BrokerEpoch,
    attempt_id: Uuid,
) -> Result<Recorded, BrokerError> {
    let step = LaunchProgress::StartRequested;
    advance(pool, epoch, attempt_id, step, None).await
}

pub async fn record_started(
    pool: &PgPool,
    epoch: &BrokerEpoch,
    attempt_id: Uuid,
) -> Result<Recorded, BrokerError> {
    advance(pool, epoch, attempt_id, LaunchProgress::WorkerStarted, None).await
}

/// Records that the worker did not start. An error or a timeout from Docker does not
/// show that; an inspection does.
pub async fn record_launch_failed(
    pool: &PgPool,
    epoch: &BrokerEpoch,
    attempt_id: Uuid,
) -> Result<Recorded, BrokerError> {
    advance(pool, epoch, attempt_id, LaunchProgress::LaunchFailed, None).await
}

/// Records that an inspection found the worker gone. `container_id` is the container
/// that was found, if any. Also for a claim of an earlier broker.
pub async fn record_worker_end(
    pool: &PgPool,
    epoch: &BrokerEpoch,
    attempt_id: Uuid,
    end: WorkerEnd,
    container_id: Option<&str>,
) -> Result<Recorded, BrokerError> {
    let mut tx = begin(pool, epoch).await?;
    let claim = load_claim(&mut tx, attempt_id).await?;
    let progress = claim.progress()?;
    if progress == LaunchProgress::Reserved
        || (container_id.is_some() && !progress.may_have_container())
    {
        return Err(BrokerError::OutOfOrder(progress));
    }
    if claim.contradicts_container(container_id) {
        return Err(BrokerError::Conflict);
    }
    if let Some(recorded) = claim.end()? {
        let same_container =
            container_id.is_none() || container_id == claim.container_id.as_deref();
        return if recorded == end && same_container {
            Ok(Recorded::Already)
        } else {
            Err(BrokerError::Conflict)
        };
    }

    if progress != LaunchProgress::Claimed {
        let append = lock_run_append(&mut tx, claim.run_id).await?;
        let payload = Payload::new().text("end", end.label());
        let event = claim.event(epoch, EventKind::WorkerStopped, payload);
        append_next(&mut tx, &append, &event).await?;
    }
    sqlx::query(
        "UPDATE neoraptor.execution_claims \
         SET worker_end = $2::neoraptor.worker_end, container_id = coalesce(container_id, $3), \
             updated_at = now() \
         WHERE attempt_id = $1",
    )
    .bind(attempt_id)
    .bind(end.label())
    .bind(container_id)
    .execute(&mut *tx)
    .await?;
    commit(tx).await?;
    Ok(Recorded::Now)
}

/// Records what became of the attempt, once its worker is gone. Also for a claim of an
/// earlier broker.
pub async fn record_outcome(
    pool: &PgPool,
    epoch: &BrokerEpoch,
    attempt_id: Uuid,
    outcome: ExecutionOutcome,
) -> Result<Recorded, BrokerError> {
    let mut tx = begin(pool, epoch).await?;
    let claim = load_claim(&mut tx, attempt_id).await?;
    if claim.end()?.is_none() {
        return Err(BrokerError::WorkerNotEnded);
    }
    let append = lock_run_append(&mut tx, claim.run_id).await?;
    if let Some(recorded) = stored_outcome(&mut tx, &append, attempt_id).await? {
        return if recorded == outcome {
            Ok(Recorded::Already)
        } else {
            Err(BrokerError::Conflict)
        };
    }
    if !is_supported(&mut tx, &append, &claim, outcome).await? {
        return Err(BrokerError::OutcomeUnsupported);
    }

    let (code, reason) = outcome_codes(outcome);
    let payload = Payload::new()
        .text("outcome", code)
        .optional_text("reason", reason);
    let event = claim.event(epoch, EventKind::AttemptOutcomeRecorded, payload);
    append_next(&mut tx, &append, &event).await?;
    commit(tx).await?;
    Ok(Recorded::Now)
}

/// Records that the container is removed, or that inspection found none. A stopped
/// container is not enough, because Docker would start it again. Also for a claim of an
/// earlier broker.
pub async fn confirm_cleanup(
    pool: &PgPool,
    epoch: &BrokerEpoch,
    attempt_id: Uuid,
) -> Result<Recorded, BrokerError> {
    let mut tx = begin(pool, epoch).await?;
    let claim = load_claim(&mut tx, attempt_id).await?;
    if claim.cleaned_up {
        return Ok(Recorded::Already);
    }
    if claim.end()?.is_none() {
        return Err(BrokerError::WorkerNotEnded);
    }
    sqlx::query(
        "UPDATE neoraptor.execution_claims \
         SET cleanup_confirmed_at = now(), updated_at = now() WHERE attempt_id = $1",
    )
    .bind(attempt_id)
    .execute(&mut *tx)
    .await?;
    commit(tx).await?;
    Ok(Recorded::Now)
}

/// Starts a transaction that states the broker's epoch, and holds off a replacement
/// until it ends.
async fn begin(
    pool: &PgPool,
    epoch: &BrokerEpoch,
) -> Result<Transaction<'static, Postgres>, BrokerError> {
    let mut tx = begin_write(pool).await?;
    sqlx::query("SELECT set_config('neoraptor.broker_epoch', $1, true)")
        .bind(epoch.number.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT neoraptor.require_current_broker()")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

/// Moves the launch to `step` and records the step's event, if it has one.
async fn advance(
    pool: &PgPool,
    epoch: &BrokerEpoch,
    attempt_id: Uuid,
    step: LaunchProgress,
    container_id: Option<&str>,
) -> Result<Recorded, BrokerError> {
    let mut tx = begin(pool, epoch).await?;
    let Some(claim) = load_for_step(&mut tx, epoch, attempt_id, step, container_id).await? else {
        return Ok(Recorded::Already);
    };
    let append = lock_run_append(&mut tx, claim.run_id).await?;
    let calls_docker = matches!(
        step,
        LaunchProgress::CreateRequested | LaunchProgress::StartRequested
    );
    if calls_docker {
        refuse_if_cancelled(&mut tx, &append, attempt_id).await?;
    }
    if let Some(kind) = step.event() {
        let event = claim.event(epoch, kind, Payload::new());
        append_next(&mut tx, &append, &event).await?;
    }
    store_step(&mut tx, epoch, attempt_id, step, container_id).await?;
    commit(tx).await?;
    Ok(Recorded::Now)
}

/// Locks the claim and checks that this broker may record `step` next. `None` means that
/// the step is already recorded.
async fn load_for_step(
    conn: &mut PgConnection,
    epoch: &BrokerEpoch,
    attempt_id: Uuid,
    step: LaunchProgress,
    container_id: Option<&str>,
) -> Result<Option<StoredClaim>, BrokerError> {
    let claim = load_claim(conn, attempt_id).await?;
    let progress = claim.progress()?;
    if claim
        .broker_instance_id
        .is_some_and(|owner| owner != epoch.instance_id)
    {
        return Err(BrokerError::NotOwner);
    }
    if progress.includes(step) {
        return if claim.contradicts_container(container_id) {
            Err(BrokerError::Conflict)
        } else {
            Ok(None)
        };
    }
    if !progress.allows(step) {
        return Err(BrokerError::OutOfOrder(progress));
    }
    let ended = claim.end()?.is_some();
    if claim.cleaned_up || (ended && step != LaunchProgress::LaunchFailed) {
        return Err(BrokerError::WorkerEnded);
    }
    Ok(Some(claim))
}

async fn store_step(
    conn: &mut PgConnection,
    epoch: &BrokerEpoch,
    attempt_id: Uuid,
    step: LaunchProgress,
    container_id: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE neoraptor.execution_claims \
         SET launch_progress = $2::neoraptor.launch_progress, broker_instance_id = $3, \
             container_id = coalesce(container_id, $4), \
             claimed_at = CASE $2 WHEN 'claimed' THEN now() ELSE claimed_at END, \
             create_start_started_at = CASE $2 WHEN 'create_requested' THEN now() \
                                       ELSE create_start_started_at END, \
             start_requested_at = CASE $2 WHEN 'start_requested' THEN now() \
                                  ELSE start_requested_at END, \
             observed_worker_started_at = CASE $2 WHEN 'worker_started' THEN now() \
                                          ELSE observed_worker_started_at END, \
             updated_at = now() \
         WHERE attempt_id = $1",
    )
    .bind(attempt_id)
    .bind(step.label())
    .bind(epoch.instance_id)
    .bind(container_id)
    .execute(conn)
    .await?;
    Ok(())
}

async fn refuse_if_cancelled(
    conn: &mut PgConnection,
    lock: &RunAppendLock,
    attempt_id: Uuid,
) -> Result<(), BrokerError> {
    if has_event(conn, lock, attempt_id, EventKind::CancellationRequested).await? {
        return Err(BrokerError::Cancelled);
    }
    Ok(())
}

struct Admitted {
    /// What the attempt was started for.
    start: StartIdentity,
    /// The operator.
    started_by: Uuid,
    /// Microseconds since 1970.
    at_us: i64,
}

/// An attempt never changes, so this needs no lock.
async fn find_admitted(conn: &mut PgConnection, attempt_id: Uuid) -> Result<Admitted, BrokerError> {
    let (run_id, request_id, approval_id, started_by, at_us) = sqlx::query_as(
        "SELECT run_id, request_id, approval_id, created_by, \
                (extract(epoch FROM created_at) * 1000000)::bigint \
         FROM neoraptor.execution_attempts WHERE id = $1",
    )
    .bind(attempt_id)
    .fetch_optional(conn)
    .await?
    .ok_or(BrokerError::NotFound)?;
    Ok(Admitted {
        start: StartIdentity {
            run_id,
            request_id,
            approval_id,
        },
        started_by,
        at_us,
    })
}

/// The final decision on `claim`: denied if there is a reason.
fn decision_event(
    claim: &StoredClaim,
    epoch: &BrokerEpoch,
    evaluation: &Evaluation,
    denial: Option<&'static str>,
) -> NewEvent {
    let kind = match denial {
        None => EventKind::LaunchAuthorized,
        Some(_) => EventKind::LaunchDenied,
    };
    let payload = Payload::new()
        .optional_text("reason", denial)
        .integer("evaluated_at_unix_us", evaluation.evaluated_at_us);
    NewEvent {
        policy_revision_id: Some(evaluation.policy_id),
        ..claim.event(epoch, kind, payload)
    }
}

impl LaunchProgress {
    /// Whether `step` may follow. The claim's trigger has the same list.
    const fn allows(self, step: Self) -> bool {
        matches!(
            (self, step),
            (Self::Reserved, Self::Claimed)
                | (Self::Claimed, Self::LaunchAuthorized)
                | (Self::LaunchAuthorized, Self::CreateRequested)
                | (Self::CreateRequested, Self::ContainerCreated)
                | (Self::ContainerCreated, Self::StartRequested)
                | (Self::StartRequested, Self::WorkerStarted)
                | (
                    Self::LaunchAuthorized
                        | Self::CreateRequested
                        | Self::ContainerCreated
                        | Self::StartRequested,
                    Self::LaunchFailed
                )
        )
    }

    /// The fact that the step adds to the run's history.
    const fn event(self) -> Option<EventKind> {
        match self {
            Self::Reserved | Self::CreateRequested | Self::StartRequested => None,
            Self::Claimed => Some(EventKind::ExecutionClaimed),
            Self::LaunchAuthorized => Some(EventKind::LaunchAuthorized),
            Self::ContainerCreated => Some(EventKind::WorkerCreated),
            Self::WorkerStarted => Some(EventKind::WorkerStarted),
            Self::LaunchFailed => Some(EventKind::LaunchFailed),
        }
    }

    const fn may_have_container(self) -> bool {
        !matches!(
            self,
            Self::Reserved | Self::Claimed | Self::LaunchAuthorized
        )
    }

    /// Whether Docker was never asked to start the worker, or the launch is known to
    /// have failed.
    const fn proves_not_started(self) -> bool {
        !matches!(self, Self::StartRequested | Self::WorkerStarted)
    }
}

#[derive(sqlx::FromRow)]
struct StoredClaim {
    attempt_id: Uuid,
    run_id: Uuid,
    request_id: Uuid,
    launch_progress: String,
    broker_instance_id: Option<Uuid>,
    worker_identity: Uuid,
    container_id: Option<String>,
    worker_end: Option<String>,
    cleaned_up: bool,
}

#[derive(sqlx::FromRow)]
struct ListedClaim {
    #[sqlx(flatten)]
    claim: StoredClaim,
    denied: bool,
    outcome_recorded: bool,
    owner_epoch: i64,
}

#[derive(sqlx::FromRow)]
struct StoredPending {
    attempt_id: Uuid,
    worker_identity: Uuid,
    worker_image_digest: String,
    fixture_image_digest: String,
    endpoint_ipv4: String,
    endpoint_port: i32,
    resource_limits_id: Uuid,
    policy_ends_us: i64,
}

impl StoredPending {
    fn validate(self, limits: ResourceLimits) -> Result<PendingAttempt, BrokerError> {
        let image = |digest| {
            ImageDigest::try_new(digest).map_err(|_| BrokerError::Inconsistent("an image digest"))
        };
        let address: Option<Ipv4Addr> = self.endpoint_ipv4.parse().ok();
        let endpoint = address
            .zip(u16::try_from(self.endpoint_port).ok())
            .and_then(|(address, port)| FixtureEndpoint::try_new(address, port).ok())
            .ok_or(BrokerError::Inconsistent("the fixture's endpoint"))?;
        Ok(PendingAttempt {
            attempt_id: self.attempt_id,
            worker_identity: self.worker_identity,
            worker_image: image(self.worker_image_digest)?,
            fixture_image: image(self.fixture_image_digest)?,
            endpoint,
            limits,
            policy_ends: timestamp(self.policy_ends_us)?,
        })
    }
}

impl StoredClaim {
    fn progress(&self) -> Result<LaunchProgress, BrokerError> {
        LaunchProgress::from_label(&self.launch_progress)
            .ok_or(BrokerError::Inconsistent("the claim's launch progress"))
    }

    fn end(&self) -> Result<Option<WorkerEnd>, BrokerError> {
        self.worker_end
            .as_deref()
            .map(|label| {
                WorkerEnd::from_label(label)
                    .ok_or(BrokerError::Inconsistent("the claim's worker end"))
            })
            .transpose()
    }

    /// Whether another container is recorded.
    fn contradicts_container(&self, container_id: Option<&str>) -> bool {
        match (self.container_id.as_deref(), container_id) {
            (Some(recorded), Some(given)) => recorded != given,
            _ => false,
        }
    }

    fn event(&self, epoch: &BrokerEpoch, kind: EventKind, payload: Payload) -> NewEvent {
        NewEvent {
            request_id: Some(self.request_id),
            attempt_id: Some(self.attempt_id),
            ..NewEvent::by_broker(kind, epoch.instance_id, payload)
        }
    }
}

/// Reads the claim and locks its row.
async fn load_claim(conn: &mut PgConnection, attempt_id: Uuid) -> Result<StoredClaim, BrokerError> {
    sqlx::query_as(
        "SELECT c.attempt_id, a.run_id, a.request_id, c.launch_progress::text, \
                c.broker_instance_id, c.worker_identity, c.container_id, c.worker_end::text, \
                c.cleanup_confirmed_at IS NOT NULL AS cleaned_up \
         FROM neoraptor.execution_claims c \
         JOIN neoraptor.execution_attempts a ON a.id = c.attempt_id \
         WHERE c.attempt_id = $1 FOR NO KEY UPDATE OF c",
    )
    .bind(attempt_id)
    .fetch_optional(conn)
    .await?
    .ok_or(BrokerError::NotFound)
}

async fn has_event(
    conn: &mut PgConnection,
    lock: &RunAppendLock,
    attempt_id: Uuid,
    kind: EventKind,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM neoraptor.run_events \
                        WHERE run_id = $1 AND attempt_id = $2 \
                          AND kind = $3::neoraptor.event_kind)",
    )
    .bind(lock.run_id())
    .bind(attempt_id)
    .bind(kind.label())
    .fetch_one(conn)
    .await
}

async fn stored_outcome(
    conn: &mut PgConnection,
    lock: &RunAppendLock,
    attempt_id: Uuid,
) -> Result<Option<ExecutionOutcome>, BrokerError> {
    let stored: Option<(Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT payload ->> 'outcome', payload ->> 'reason' FROM neoraptor.run_events \
         WHERE run_id = $1 AND attempt_id = $2 AND kind = 'attempt_outcome_recorded' LIMIT 1",
    )
    .bind(lock.run_id())
    .bind(attempt_id)
    .fetch_optional(conn)
    .await?;
    stored
        .map(|(outcome, reason)| {
            parse_outcome(outcome.as_deref(), reason.as_deref())
                .ok_or(BrokerError::Inconsistent("the attempt's outcome"))
        })
        .transpose()
}

/// Whether the recorded facts allow the outcome.
async fn is_supported(
    conn: &mut PgConnection,
    lock: &RunAppendLock,
    claim: &StoredClaim,
    outcome: ExecutionOutcome,
) -> Result<bool, BrokerError> {
    let not_started = claim.progress()?.proves_not_started();
    let ExecutionOutcome::NotStarted(reason) = outcome else {
        return Ok(!not_started);
    };
    let needed = match reason {
        NotStartedReason::LaunchFailed => {
            let denied = has_event(conn, lock, claim.attempt_id, EventKind::LaunchDenied).await?;
            return Ok(not_started && !denied);
        }
        NotStartedReason::Denied => EventKind::LaunchDenied,
        NotStartedReason::Cancelled => EventKind::CancellationRequested,
    };
    Ok(not_started && has_event(conn, lock, claim.attempt_id, needed).await?)
}
