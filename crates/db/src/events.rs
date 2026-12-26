//! Per-run event append (docs/m1-protocol.md, "Per-run event append").

use crate::locks::{LockClass, lock};
use crate::transaction::{begin_write, commit};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// One caller-supplied event. Every field takes part in retry identity.
#[derive(Debug, Clone)]
pub struct NewEvent {
    pub id: Uuid,
    /// A `neoraptor.event_kind` label.
    pub kind: String,
    pub schema_version: i32,
    /// A `neoraptor.actor_kind` label.
    pub actor: String,
    pub actor_operator_id: Option<Uuid>,
    pub actor_reference: String,
    pub request_id: Option<Uuid>,
    pub policy_revision_id: Option<Uuid>,
    pub attempt_id: Option<Uuid>,
    /// JSON text, compared as `jsonb`.
    pub payload: String,
}

impl NewEvent {
    /// Something the control service records for an operator.
    pub(crate) fn by_operator(kind: &str, operator_id: Uuid, payload: String) -> Self {
        Self {
            id: Uuid::now_v7(),
            kind: kind.into(),
            schema_version: 1,
            actor: "operator".into(),
            actor_operator_id: Some(operator_id),
            actor_reference: "control".into(),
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
    StaleExpectedRevision {
        current: i64,
    },
    EventUuidContentMismatch {
        event_id: Uuid,
    },
    /// The commit was not acknowledged; retry with identical content.
    Indeterminate(sqlx::Error),
    Database(sqlx::Error),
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
            Self::Indeterminate(e) => write!(f, "commit outcome unknown: {e}"),
            Self::Database(e) => write!(f, "database error: {e}"),
        }
    }
}

impl std::error::Error for AppendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Indeterminate(e) | Self::Database(e) => Some(e),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for AppendError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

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
        Err(AppendError::Database(e)) if is_unique_violation(&e) => {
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
    lock(&mut tx, LockClass::RunAppend, Some(run_id)).await?;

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
        .bind(&event.kind)
        .bind(event.schema_version)
        .bind(&event.actor)
        .bind(event.actor_operator_id)
        .bind(&event.actor_reference)
        .bind(event.request_id)
        .bind(event.policy_revision_id)
        .bind(event.attempt_id)
        .bind(&event.payload)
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

    let current = current_revision(&mut tx, run_id).await?;
    if current != expected_revision {
        return Err(AppendError::StaleExpectedRevision { current });
    }

    let mut sequences = Vec::with_capacity(events.len());
    for (event, sequence) in events.iter().zip(current + 1..) {
        insert_event(&mut tx, run_id, sequence, event).await?;
        sequences.push(sequence);
    }

    commit(tx, AppendError::Database, AppendError::Indeterminate).await?;
    Ok(Appended { sequences })
}

/// Highest accepted sequence, or zero. Hold the run append lock.
pub(crate) async fn current_revision(
    conn: &mut PgConnection,
    run_id: Uuid,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT coalesce(max(event_sequence), 0) FROM neoraptor.run_events WHERE run_id = $1",
    )
    .bind(run_id)
    .fetch_one(conn)
    .await
}

/// Writes `event` after the run's last one, inside the caller's transaction. Hold
/// the run append lock.
pub(crate) async fn append_next(
    conn: &mut PgConnection,
    run_id: Uuid,
    event: &NewEvent,
) -> Result<(), sqlx::Error> {
    let sequence = current_revision(conn, run_id).await? + 1;
    insert_event(conn, run_id, sequence, event).await
}

/// The operator who recorded the run's event of `kind`, a kind that a run records
/// at most once.
pub(crate) async fn recorded_by(
    conn: &mut PgConnection,
    run_id: Uuid,
    kind: &str,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT actor_operator_id FROM neoraptor.run_events \
         WHERE run_id = $1 AND kind = $2::neoraptor.event_kind",
    )
    .bind(run_id)
    .bind(kind)
    .fetch_optional(conn)
    .await
}

/// Writes one event inside the caller's transaction. Hold the run append lock.
pub(crate) async fn insert_event(
    conn: &mut PgConnection,
    run_id: Uuid,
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
    .bind(run_id)
    .bind(sequence)
    .bind(event.schema_version)
    .bind(&event.kind)
    .bind(&event.actor)
    .bind(event.actor_operator_id)
    .bind(&event.actor_reference)
    .bind(event.request_id)
    .bind(event.policy_revision_id)
    .bind(event.attempt_id)
    .bind(&event.payload)
    .execute(conn)
    .await?;
    Ok(())
}
