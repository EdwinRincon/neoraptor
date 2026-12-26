//! Loading a run by replaying its events (docs/m1-protocol.md, "Replay").

use crate::events::EventKind;
use crate::evidence::parse_reason_code;
use crate::storage::{StorageError, storage_variant};
use neoraptor::domain::{
    EngagementId, ExecutionAttemptId, ExecutionOutcome, NotStartedReason, ObservationAvailability,
    Run, RunId, TenantId,
};
use neoraptor::replay::{AttemptState, ReplayError, RunFact, RunHistory, RunState};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// Events read at a time, so memory does not grow with the history.
const PAGE_SIZE: usize = 500;
/// The only event schema version written so far.
const SCHEMA_VERSION: i32 = 1;

#[derive(Debug, Clone, Copy)]
pub struct LoadRun {
    pub run_id: Uuid,
    /// From the authenticated context, never from the request.
    pub tenant_id: Uuid,
    /// From the authenticated context, never from the request.
    pub engagement_id: Uuid,
}

#[derive(Debug)]
pub enum LoadRunError {
    /// No such run in this tenant and engagement. A run that exists elsewhere is
    /// reported the same way, so its existence is not revealed.
    NotFound,
    UnknownKind {
        sequence: u64,
    },
    UnsupportedVersion {
        sequence: u64,
    },
    /// An event lacks a field its kind needs, or holds an unknown value.
    InvalidPayload {
        sequence: u64,
    },
    InvalidHistory(ReplayError),
    /// The events disagree with other stored records. Names what does not agree.
    Inconsistent(&'static str),
    Storage(StorageError),
}

impl std::fmt::Display for LoadRunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("run not found"),
            Self::UnknownKind { sequence } => write!(f, "event {sequence} has an unknown kind"),
            Self::UnsupportedVersion { sequence } => {
                write!(f, "event {sequence} has an unsupported version")
            }
            Self::InvalidPayload { sequence } => {
                write!(f, "event {sequence} has an invalid payload")
            }
            Self::InvalidHistory(e) => write!(f, "invalid history: {e}"),
            Self::Inconsistent(what) => write!(f, "events disagree with stored records: {what}"),
            Self::Storage(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for LoadRunError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidHistory(e) => Some(e),
            Self::Storage(e) => std::error::Error::source(e),
            _ => None,
        }
    }
}

storage_variant!(LoadRunError);

impl From<ReplayError> for LoadRunError {
    fn from(error: ReplayError) -> Self {
        Self::InvalidHistory(error)
    }
}

/// Derives the run's state from its events as of one moment. The transaction is
/// read-only, so the database refuses any side effect. Time grows with the
/// number of events. Runs as the control role.
pub async fn load_run(pool: &PgPool, request: &LoadRun) -> Result<RunState, LoadRunError> {
    let mut tx = pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await?;
    if !run_exists(&mut tx, request).await? {
        return Err(LoadRunError::NotFound);
    }
    replay(&mut tx, request).await
}

/// Derives the state of a run known to exist, inside the caller's transaction. A
/// caller that will act on it holds the run append lock.
pub(crate) async fn replay(
    conn: &mut PgConnection,
    request: &LoadRun,
) -> Result<RunState, LoadRunError> {
    let mut history = RunHistory::new(Run::new(
        RunId::from_bytes(*request.run_id.as_bytes()),
        TenantId::from_bytes(*request.tenant_id.as_bytes()),
        EngagementId::from_bytes(*request.engagement_id.as_bytes()),
    ));
    let mut after = 0;
    loop {
        let page = load_page(conn, request.run_id, after).await?;
        for event in &page {
            history = history.apply(event.sequence()?, event.fact()?)?;
            after = event.event_sequence;
        }
        if page.len() < PAGE_SIZE {
            break;
        }
    }
    let state = history.finish()?;
    if load_attempts(conn, request.run_id).await? != recorded_attempt(&state) {
        return Err(LoadRunError::Inconsistent(
            "the run's attempts or observations",
        ));
    }
    Ok(state)
}

async fn run_exists(conn: &mut PgConnection, request: &LoadRun) -> Result<bool, sqlx::Error> {
    let found: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM neoraptor.runs \
         WHERE id = $1 AND tenant_id = $2 AND engagement_id = $3",
    )
    .bind(request.run_id)
    .bind(request.tenant_id)
    .bind(request.engagement_id)
    .fetch_optional(conn)
    .await?;
    Ok(found.is_some())
}

#[derive(sqlx::FromRow)]
struct StoredEvent {
    event_sequence: i64,
    kind: String,
    schema_version: i32,
    attempt_id: Option<Uuid>,
    outcome: Option<String>,
    availability: Option<String>,
    reason: Option<String>,
}

async fn load_page(
    conn: &mut PgConnection,
    run_id: Uuid,
    after: i64,
) -> Result<Vec<StoredEvent>, sqlx::Error> {
    sqlx::query_as(
        "SELECT event_sequence, kind::text, schema_version, attempt_id, \
                payload ->> 'outcome' AS outcome, payload ->> 'availability' AS availability, \
                payload ->> 'reason' AS reason \
         FROM neoraptor.run_events \
         WHERE run_id = $1 AND event_sequence > $2 ORDER BY event_sequence LIMIT $3",
    )
    .bind(run_id)
    .bind(after)
    .bind(PAGE_SIZE as i64)
    .fetch_all(conn)
    .await
}

impl StoredEvent {
    fn sequence(&self) -> Result<u64, LoadRunError> {
        u64::try_from(self.event_sequence)
            .map_err(|_| LoadRunError::Inconsistent("a negative event sequence"))
    }

    /// What the event means. Every kind is listed, so a new one is refused until
    /// someone decides its meaning.
    fn fact(&self) -> Result<RunFact, LoadRunError> {
        let sequence = self.sequence()?;
        if self.schema_version != SCHEMA_VERSION {
            return Err(LoadRunError::UnsupportedVersion { sequence });
        }
        let kind =
            EventKind::from_label(&self.kind).ok_or(LoadRunError::UnknownKind { sequence })?;
        let fact = match kind {
            EventKind::RunCreated => Some(RunFact::Created),
            EventKind::AttemptPrepared => self.attempt().map(RunFact::AttemptPrepared),
            EventKind::AttemptOutcomeRecorded => self
                .attempt()
                .zip(parse_outcome(
                    self.outcome.as_deref(),
                    self.reason.as_deref(),
                ))
                .map(|(attempt, outcome)| RunFact::OutcomeRecorded(attempt, outcome)),
            EventKind::ObservationRecorded => self
                .attempt()
                .zip(parse_observation(
                    self.availability.as_deref(),
                    self.reason.as_deref(),
                ))
                .map(|(attempt, observation)| RunFact::ObservationRecorded(attempt, observation)),
            EventKind::CaptureClosedUnverified => Some(RunFact::CaptureClosed),
            EventKind::RunAborted => Some(RunFact::Aborted),
            EventKind::RequestProposed
            | EventKind::PolicyEvaluated
            | EventKind::StartBusy
            | EventKind::ApprovalRecorded
            | EventKind::PolicyRevoked
            | EventKind::DispatchIntent
            | EventKind::ExecutionClaimed
            | EventKind::LaunchAuthorized
            | EventKind::LaunchDenied
            | EventKind::WorkerCreated
            | EventKind::WorkerStarted
            | EventKind::WorkerStopped
            | EventKind::LaunchFailed
            | EventKind::CancellationRequested
            | EventKind::ArtifactFinalized
            | EventKind::AccountingReconciliationRecorded
            | EventKind::ExecutionReconciliationRecorded => Some(RunFact::NoStateChange),
        };
        fact.ok_or(LoadRunError::InvalidPayload { sequence })
    }

    fn attempt(&self) -> Option<ExecutionAttemptId> {
        self.attempt_id
            .map(|id| ExecutionAttemptId::from_bytes(*id.as_bytes()))
    }
}

/// The stored outcome and reason codes.
pub(crate) const fn outcome_codes(
    outcome: ExecutionOutcome,
) -> (&'static str, Option<&'static str>) {
    match outcome {
        ExecutionOutcome::Completed => ("completed", None),
        ExecutionOutcome::Interrupted => ("interrupted", None),
        ExecutionOutcome::Unknown => ("unknown", None),
        ExecutionOutcome::NotStarted(NotStartedReason::Denied) => ("not_started", Some("denied")),
        ExecutionOutcome::NotStarted(NotStartedReason::Cancelled) => {
            ("not_started", Some("cancelled"))
        }
        ExecutionOutcome::NotStarted(NotStartedReason::LaunchFailed) => {
            ("not_started", Some("launch_failed"))
        }
    }
}

/// The inverse of [`outcome_codes`]; `None` for unknown codes.
pub(crate) fn parse_outcome(
    outcome: Option<&str>,
    reason: Option<&str>,
) -> Option<ExecutionOutcome> {
    match (outcome?, reason) {
        ("completed", None) => Some(ExecutionOutcome::Completed),
        ("interrupted", None) => Some(ExecutionOutcome::Interrupted),
        ("unknown", None) => Some(ExecutionOutcome::Unknown),
        ("not_started", Some(reason)) => {
            let reason = match reason {
                "denied" => NotStartedReason::Denied,
                "cancelled" => NotStartedReason::Cancelled,
                "launch_failed" => NotStartedReason::LaunchFailed,
                _ => return None,
            };
            Some(ExecutionOutcome::NotStarted(reason))
        }
        _ => None,
    }
}

fn parse_observation(
    availability: Option<&str>,
    reason: Option<&str>,
) -> Option<ObservationAvailability> {
    match (availability?, reason) {
        ("complete", None) => Some(ObservationAvailability::Complete),
        ("incomplete", Some(reason)) => {
            parse_reason_code(reason).map(ObservationAvailability::Incomplete)
        }
        ("unavailable", Some(reason)) => {
            parse_reason_code(reason).map(ObservationAvailability::Unavailable)
        }
        _ => None,
    }
}

type StoredAttempt = (ExecutionAttemptId, Option<ObservationAvailability>);

/// The run's attempts and observations as their own tables record them.
async fn load_attempts(
    conn: &mut PgConnection,
    run_id: Uuid,
) -> Result<Vec<StoredAttempt>, LoadRunError> {
    // One more than M1 allows is enough to notice a disagreement.
    let rows: Vec<(Uuid, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT a.id, o.availability::text, o.reason_code::text \
         FROM neoraptor.execution_attempts a \
         LEFT JOIN neoraptor.attempt_observations o \
           ON o.run_id = a.run_id AND o.attempt_id = a.id \
         WHERE a.run_id = $1 LIMIT 2",
    )
    .bind(run_id)
    .fetch_all(conn)
    .await?;
    rows.into_iter()
        .map(|(id, availability, reason)| {
            let observation = match availability {
                None => None,
                Some(value) => Some(
                    parse_observation(Some(&value), reason.as_deref())
                        .ok_or(LoadRunError::Inconsistent("an unreadable observation"))?,
                ),
            };
            Ok((ExecutionAttemptId::from_bytes(*id.as_bytes()), observation))
        })
        .collect()
}

fn recorded_attempt(state: &RunState) -> Vec<StoredAttempt> {
    let pair = |attempt: AttemptState| (attempt.id, attempt.observation);
    state.attempt.map(pair).into_iter().collect()
}
