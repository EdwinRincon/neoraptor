//! Per-run event append (docs/m1-protocol.md, "Per-run event append").

use crate::locks::{RunAppendLock, lock_run_append};
use crate::payload::Payload;
use crate::storage::{StorageError, storage_variant};
use crate::transaction::{begin_write, commit};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// Declares an enum whose values are the labels of a PostgreSQL enum, in its order.
macro_rules! labels {
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $label:literal,)+ }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name { $($variant,)+ }

        impl $name {
            pub const ALL: &[Self] = &[$(Self::$variant,)+];

            pub const fn label(self) -> &'static str {
                match self { $(Self::$variant => $label,)+ }
            }

            /// `None` for a label this version does not know.
            pub fn from_label(label: &str) -> Option<Self> {
                match label { $($label => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

labels! {
    /// What an event records (docs/domain-model.md, "Event ownership").
    EventKind {
        RunCreated => "run_created",
        RequestProposed => "request_proposed",
        PolicyEvaluated => "policy_evaluated",
        StartBusy => "start_busy",
        ApprovalRecorded => "approval_recorded",
        PolicyRevoked => "policy_revoked",
        AttemptPrepared => "attempt_prepared",
        DispatchIntent => "dispatch_intent",
        ExecutionClaimed => "execution_claimed",
        LaunchAuthorized => "launch_authorized",
        LaunchDenied => "launch_denied",
        WorkerCreated => "worker_created",
        WorkerStarted => "worker_started",
        ObservationRecorded => "observation_recorded",
        CancellationRequested => "cancellation_requested",
        WorkerStopped => "worker_stopped",
        LaunchFailed => "launch_failed",
        AttemptOutcomeRecorded => "attempt_outcome_recorded",
        RunAborted => "run_aborted",
        CaptureClosedUnverified => "capture_closed_unverified",
        ExecutionReconciliationRecorded => "execution_reconciliation_recorded",
        AccountingReconciliationRecorded => "accounting_reconciliation_recorded",
        ArtifactFinalized => "artifact_finalized",
    }
}

labels! {
    /// Who recorded an event.
    ActorKind {
        Operator => "operator",
        ControlService => "control_service",
        Broker => "broker",
        WorkerReport => "worker_report",
    }
}

/// One caller-supplied event. Every field takes part in retry identity.
#[derive(Debug, Clone)]
pub struct NewEvent {
    pub id: Uuid,
    pub kind: EventKind,
    pub schema_version: i32,
    pub actor: ActorKind,
    pub actor_operator_id: Option<Uuid>,
    pub actor_reference: String,
    pub request_id: Option<Uuid>,
    pub policy_revision_id: Option<Uuid>,
    pub attempt_id: Option<Uuid>,
    /// Compared as `jsonb`, so the order of its fields does not matter.
    pub payload: Payload,
}

impl NewEvent {
    /// Something the control service records for an operator.
    pub(crate) fn by_operator(kind: EventKind, operator_id: Uuid, payload: Payload) -> Self {
        Self {
            actor_operator_id: Some(operator_id),
            ..Self::recorded(kind, ActorKind::Operator, "control", payload)
        }
    }

    /// Something the control service records on its own account.
    pub(crate) fn by_control_service(kind: EventKind, payload: Payload) -> Self {
        Self::recorded(kind, ActorKind::ControlService, "control_service", payload)
    }

    /// Something ingestion records from a worker's report.
    pub(crate) fn by_ingestion(kind: EventKind, payload: Payload) -> Self {
        Self::recorded(kind, ActorKind::WorkerReport, "ingestion", payload)
    }

    fn recorded(kind: EventKind, actor: ActorKind, reference: &str, payload: Payload) -> Self {
        Self {
            id: Uuid::now_v7(),
            kind,
            schema_version: 1,
            actor,
            actor_operator_id: None,
            actor_reference: reference.into(),
            request_id: None,
            policy_revision_id: None,
            attempt_id: None,
            payload,
        }
    }
}

/// The durable result of an append.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Appended {
    /// Sequence of each event, in the order given.
    pub sequences: Vec<i64>,
}

#[derive(Debug)]
pub enum AppendError {
    UnknownRun,
    StaleExpectedRevision { current: i64 },
    EventUuidContentMismatch { event_id: Uuid },
    Storage(StorageError),
}

impl std::fmt::Display for AppendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownRun => f.write_str("unknown run"),
            Self::StaleExpectedRevision { current } => {
                write!(f, "stale expected revision, current is {current}")
            }
            Self::EventUuidContentMismatch { event_id } => {
                write!(f, "event {event_id} already exists with different content")
            }
            Self::Storage(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for AppendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(e) => std::error::Error::source(e),
            _ => None,
        }
    }
}

storage_variant!(AppendError);

/// Appends `events` to a run in one transaction, all or none. A retry with
/// identical events returns the original sequences.
pub async fn append_events(
    pool: &PgPool,
    run_id: Uuid,
    expected_revision: i64,
    events: &[NewEvent],
) -> Result<Appended, AppendError> {
    match try_append(pool, run_id, expected_revision, events).await {
        // Another run claimed one of these UUIDs first: resolve it as a retry.
        Err(AppendError::Storage(StorageError::Database(e))) if is_unique_violation(&e) => {
            try_append(pool, run_id, expected_revision, events).await
        }
        result => result,
    }
}

fn is_unique_violation(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Database(e) if e.is_unique_violation())
}

async fn try_append(
    pool: &PgPool,
    run_id: Uuid,
    expected_revision: i64,
    events: &[NewEvent],
) -> Result<Appended, AppendError> {
    let mut tx = begin_write(pool).await?;
    let lock = lock_run_append(&mut tx, run_id).await?;

    let run_exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM neoraptor.runs WHERE id = $1)")
            .bind(run_id)
            .fetch_one(&mut *tx)
            .await?;
    if !run_exists {
        return Err(AppendError::UnknownRun);
    }

    // Existing UUIDs are resolved before the revision check.
    let mut existing = Vec::new();
    for event in events {
        let row: Option<(i64, bool)> = sqlx::query_as(
            "SELECT event_sequence, \
                    run_id = $2 AND kind = $3::neoraptor.event_kind AND schema_version = $4 \
                    AND actor = $5::neoraptor.actor_kind \
                    AND actor_operator_id IS NOT DISTINCT FROM $6 AND actor_reference = $7 \
                    AND request_id IS NOT DISTINCT FROM $8 \
                    AND policy_revision_id IS NOT DISTINCT FROM $9 \
                    AND attempt_id IS NOT DISTINCT FROM $10 AND payload = $11::jsonb \
             FROM neoraptor.run_events WHERE id = $1",
        )
        .bind(event.id)
        .bind(run_id)
        .bind(event.kind.label())
        .bind(event.schema_version)
        .bind(event.actor.label())
        .bind(event.actor_operator_id)
        .bind(&event.actor_reference)
        .bind(event.request_id)
        .bind(event.policy_revision_id)
        .bind(event.attempt_id)
        .bind(event.payload.to_json())
        .fetch_optional(&mut *tx)
        .await?;
        match row {
            Some((sequence, true)) => existing.push((event.id, sequence)),
            Some((_, false)) => {
                return Err(AppendError::EventUuidContentMismatch { event_id: event.id });
            }
            None => {}
        }
    }
    if let Some(&(event_id, _)) = existing.first() {
        // A batch commits atomically, so a partly stored one is a conflict.
        if existing.len() != events.len() {
            return Err(AppendError::EventUuidContentMismatch { event_id });
        }
        return Ok(Appended {
            sequences: existing.into_iter().map(|(_, sequence)| sequence).collect(),
        });
    }

    let current = current_revision(&mut tx, &lock).await?;
    if current != expected_revision {
        return Err(AppendError::StaleExpectedRevision { current });
    }

    let mut sequences = Vec::with_capacity(events.len());
    for (event, sequence) in events.iter().zip(current + 1..) {
        insert_event(&mut tx, &lock, sequence, event).await?;
        sequences.push(sequence);
    }

    commit(tx).await?;
    Ok(Appended { sequences })
}

/// Highest accepted sequence, or zero.
async fn current_revision(
    conn: &mut PgConnection,
    lock: &RunAppendLock,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT coalesce(max(event_sequence), 0) FROM neoraptor.run_events WHERE run_id = $1",
    )
    .bind(lock.run_id())
    .fetch_one(conn)
    .await
}

/// Writes `event` after the run's last one, inside the caller's transaction.
pub(crate) async fn append_next(
    conn: &mut PgConnection,
    lock: &RunAppendLock,
    event: &NewEvent,
) -> Result<(), sqlx::Error> {
    let sequence = current_revision(conn, lock).await? + 1;
    insert_event(conn, lock, sequence, event).await
}

/// The operator who recorded the run's event of `kind`, a kind that a run records
/// at most once.
pub(crate) async fn recorded_by(
    conn: &mut PgConnection,
    lock: &RunAppendLock,
    kind: EventKind,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT actor_operator_id FROM neoraptor.run_events \
         WHERE run_id = $1 AND kind = $2::neoraptor.event_kind",
    )
    .bind(lock.run_id())
    .bind(kind.label())
    .fetch_optional(conn)
    .await
}

/// Writes one event inside the caller's transaction.
async fn insert_event(
    conn: &mut PgConnection,
    lock: &RunAppendLock,
    sequence: i64,
    event: &NewEvent,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO neoraptor.run_events \
         (id, run_id, event_sequence, schema_version, kind, actor, actor_operator_id, \
          actor_reference, request_id, policy_revision_id, attempt_id, payload, recorded_at) \
         VALUES ($1, $2, $3, $4, $5::neoraptor.event_kind, $6::neoraptor.actor_kind, $7, \
                 $8, $9, $10, $11, $12::jsonb, now())",
    )
    .bind(event.id)
    .bind(lock.run_id())
    .bind(sequence)
    .bind(event.schema_version)
    .bind(event.kind.label())
    .bind(event.actor.label())
    .bind(event.actor_operator_id)
    .bind(&event.actor_reference)
    .bind(event.request_id)
    .bind(event.policy_revision_id)
    .bind(event.attempt_id)
    .bind(event.payload.to_json())
    .execute(conn)
    .await?;
    Ok(())
}
