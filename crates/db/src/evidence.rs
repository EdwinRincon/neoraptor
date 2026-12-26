//! Capturing, finalizing, and observing one attempt's evidence
//! (docs/m1-protocol.md, "Artifact staging and bounded storage"). Runs as the
//! ingestion role.
//!
//! Every operation first takes the run capture lock, so all writes to a run's
//! evidence and accounting are serialized.

use crate::events::{EventKind, NewEvent, append_next};
use crate::locks::{RunAppendLock, RunCaptureLock, lock_run_append, lock_run_capture};
use crate::payload::Payload;
use crate::storage::{StorageError, storage_variant};
use crate::transaction::{begin_write, commit};
use neoraptor::capture::{
    ApprovedCapture, CaptureAccounting, CaptureAccountingError, CaptureReservation,
};
use neoraptor::domain::CaptureReasonCode;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

/// Size of a stored chunk, in bytes; the last one of an append may be smaller. Also a
/// check constraint.
pub const MAX_CHUNK_BYTES: usize = 16 * 1024;
/// Most bytes stored by one append, which bounds its memory and its transaction.
pub const MAX_APPEND_BYTES: usize = 64 * MAX_CHUNK_BYTES;
/// Longest accepted content type, in bytes. Also a check constraint.
pub const MAX_CONTENT_TYPE_BYTES: usize = 255;
/// Largest integer a browser reads exactly (docs/adr/ADR-028-data-formats.md).
const MAX_EXACT_INTEGER: u64 = (1 << 53) - 1;

/// A response whose headers have arrived.
#[derive(Debug, Clone, Copy)]
pub struct BeginCapture<'a> {
    pub run_id: Uuid,
    pub attempt_id: Uuid,
    /// Made once by the caller and reused on retry: it identifies the capture.
    pub artifact_id: Uuid,
    pub http_status: u16,
    /// Printable ASCII, as declared by the response.
    pub content_type: Option<&'a str>,
    /// As declared by the response.
    pub content_length: Option<u64>,
}

/// The next bytes of a response, stored as consecutive chunks.
#[derive(Debug, Clone, Copy)]
pub struct AppendBytes<'a> {
    pub run_id: Uuid,
    pub artifact_id: Uuid,
    /// Zero for the first append, then what the previous append returned.
    pub first_chunk: u32,
    /// From 1 byte to [`MAX_APPEND_BYTES`].
    pub bytes: &'a [u8],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Completeness {
    Complete,
    Incomplete(CaptureReasonCode),
}

impl Completeness {
    /// The stored completeness and reason codes.
    const fn codes(self) -> (&'static str, Option<&'static str>) {
        match self {
            Self::Complete => ("complete", None),
            Self::Incomplete(reason) => ("incomplete", Some(reason_code(reason))),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct FinalizeCapture {
    pub run_id: Uuid,
    pub artifact_id: Uuid,
    pub completeness: Completeness,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finalized {
    pub retained_bytes: u64,
    /// `sha256:` and the hex digest of the retained bytes.
    pub digest: String,
}

/// An attempt from which no response arrived.
#[derive(Debug, Clone, Copy)]
pub struct Unavailable {
    pub run_id: Uuid,
    pub attempt_id: Uuid,
    pub reason: CaptureReasonCode,
}

#[derive(Debug)]
pub enum CaptureError {
    /// No such attempt or artifact in this run.
    NotFound,
    /// The broker has not authorized the attempt's launch.
    NotLaunched,
    InvalidMetadata,
    /// There are no bytes, or more than [`MAX_APPEND_BYTES`].
    InvalidLength,
    ChunkOutOfOrder {
        expected: u32,
    },
    /// The bytes do not fit. Nothing was stored; `remaining` bytes still fit.
    LimitExceeded {
        remaining: u64,
    },
    /// An operator closed the run's capture.
    CaptureClosed,
    /// A complete capture does not have the length the response declared.
    LengthMismatch,
    AlreadyFinalized,
    /// The attempt has an artifact, so finalize that instead.
    ArtifactExists,
    /// Different content is already stored for this capture.
    Conflict,
    /// Stored state is missing or unreadable. Names what.
    Inconsistent(&'static str),
    Storage(StorageError),
}

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("attempt or artifact not found"),
            Self::NotLaunched => f.write_str("attempt launch is not authorized"),
            Self::InvalidMetadata => f.write_str("invalid response metadata"),
            Self::InvalidLength => f.write_str("no bytes, or too many for one append"),
            Self::ChunkOutOfOrder { expected } => write!(f, "expected chunk {expected}"),
            Self::LimitExceeded { remaining } => {
                write!(f, "capture limit exceeded, {remaining} bytes remain")
            }
            Self::CaptureClosed => f.write_str("the run's capture is closed"),
            Self::LengthMismatch => f.write_str("retained bytes differ from the declared length"),
            Self::AlreadyFinalized => f.write_str("artifact is finalized"),
            Self::ArtifactExists => f.write_str("the attempt has an artifact"),
            Self::Conflict => f.write_str("different content is already stored"),
            Self::Inconsistent(what) => write!(f, "stored state is inconsistent: {what}"),
            Self::Storage(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for CaptureError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(e) => std::error::Error::source(e),
            _ => None,
        }
    }
}

storage_variant!(CaptureError);

/// Stored counters that break an accounting rule are never corrected here.
impl From<CaptureAccountingError> for CaptureError {
    fn from(_: CaptureAccountingError) -> Self {
        Self::Inconsistent("the run's capture counters")
    }
}

/// Reserves capture budget and opens the artifact. Returns the most bytes it may
/// hold, which is zero when no budget is left. An identical retry returns the
/// same limit.
pub async fn begin_capture(pool: &PgPool, request: &BeginCapture<'_>) -> Result<u64, CaptureError> {
    let content_length = checked_metadata(request)?;
    let mut tx = begin_write(pool).await?;
    let lock = lock_run_capture(&mut tx, request.run_id).await?;
    if let Some(limit) = stored_begin(&mut tx, request, content_length).await? {
        return Ok(limit);
    }
    require_open_capture(&mut tx, request.run_id).await?;
    let approved = approved_capture(&mut tx, request).await?;
    let used: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM neoraptor.evidence_artifacts \
                        WHERE run_id = $1 AND attempt_id = $2) \
             OR EXISTS (SELECT 1 FROM neoraptor.attempt_observations \
                        WHERE run_id = $1 AND attempt_id = $2)",
    )
    .bind(request.run_id)
    .bind(request.attempt_id)
    .fetch_one(&mut *tx)
    .await?;
    if used {
        return Err(CaptureError::Conflict);
    }

    let mut accounting = load_accounting(&mut tx, &lock).await?;
    let limit = accounting.reserve(approved)?.bytes();
    store_accounting(&mut tx, &lock, &accounting).await?;
    sqlx::query(
        "INSERT INTO neoraptor.evidence_artifacts \
         (id, run_id, attempt_id, lifecycle, max_retained_bytes, reserved_bytes, retained_bytes, \
          content_type, http_status, content_length, created_at) \
         VALUES ($1, $2, $3, 'staging', $4, $4, 0, $5, $6, $7, now())",
    )
    .bind(request.artifact_id)
    .bind(request.run_id)
    .bind(request.attempt_id)
    .bind(to_stored(limit)?)
    .bind(request.content_type)
    .bind(i32::from(request.http_status))
    .bind(content_length)
    .execute(&mut *tx)
    .await?;
    commit(tx).await?;
    Ok(limit)
}

/// Stores the next bytes, all or nothing, and returns the number of the chunk after
/// them. An identical retry writes nothing and returns the same number.
pub async fn append_bytes(pool: &PgPool, request: &AppendBytes<'_>) -> Result<u32, CaptureError> {
    if !(1..=MAX_APPEND_BYTES).contains(&request.bytes.len()) {
        return Err(CaptureError::InvalidLength);
    }
    let chunks: Vec<&[u8]> = request.bytes.chunks(MAX_CHUNK_BYTES).collect();

    let mut tx = begin_write(pool).await?;
    let lock = lock_run_capture(&mut tx, request.run_id).await?;
    let artifact = load_artifact(&mut tx, &lock, request.artifact_id).await?;
    let expected = next_chunk(&mut tx, request).await?;
    let after = i64::from(request.first_chunk) + chunks.len() as i64;
    if request.first_chunk < expected {
        // An append is atomic, so one that is only partly stored is not a retry.
        return if are_stored(&mut tx, request, &chunks).await? {
            chunk_number(after)
        } else {
            Err(CaptureError::Conflict)
        };
    }
    require_open_capture(&mut tx, request.run_id).await?;
    if artifact.finalized {
        return Err(CaptureError::AlreadyFinalized);
    }
    if request.first_chunk != expected {
        return Err(CaptureError::ChunkOutOfOrder { expected });
    }
    let remaining = from_stored(artifact.max_retained_bytes - artifact.retained_bytes)?;
    if request.bytes.len() as u64 > remaining {
        return Err(CaptureError::LimitExceeded { remaining });
    }
    // A trigger adds the bytes to the artifact's retained total.
    sqlx::query(
        "INSERT INTO neoraptor.artifact_chunks \
         (run_id, artifact_id, chunk_number, chunk_bytes, byte_count, created_at) \
         SELECT $1, $2, ($3 + n.position - 1)::integer, n.bytes, octet_length(n.bytes), now() \
         FROM unnest($4::bytea[]) WITH ORDINALITY AS n(bytes, position)",
    )
    .bind(request.run_id)
    .bind(request.artifact_id)
    .bind(i64::from(request.first_chunk))
    .bind(&chunks)
    .execute(&mut *tx)
    .await?;
    let next = chunk_number(after)?;
    commit(tx).await?;
    Ok(next)
}

/// The number of the chunk after the last stored one.
async fn next_chunk(
    conn: &mut PgConnection,
    request: &AppendBytes<'_>,
) -> Result<u32, CaptureError> {
    let next: i64 = sqlx::query_scalar(
        "SELECT coalesce(max(chunk_number)::bigint + 1, 0) FROM neoraptor.artifact_chunks \
         WHERE run_id = $1 AND artifact_id = $2",
    )
    .bind(request.run_id)
    .bind(request.artifact_id)
    .fetch_one(conn)
    .await?;
    chunk_number(next)
}

/// Whether all these chunks are stored under their numbers with the same bytes.
async fn are_stored(
    conn: &mut PgConnection,
    request: &AppendBytes<'_>,
    chunks: &[&[u8]],
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT coalesce(bool_and(c.chunk_bytes IS NOT DISTINCT FROM n.bytes), false) \
         FROM unnest($4::bytea[]) WITH ORDINALITY AS n(bytes, position) \
         LEFT JOIN neoraptor.artifact_chunks c \
           ON c.run_id = $1 AND c.artifact_id = $2 \
          AND c.chunk_number = ($3 + n.position - 1)::integer",
    )
    .bind(request.run_id)
    .bind(request.artifact_id)
    .bind(i64::from(request.first_chunk))
    .bind(chunks)
    .fetch_one(conn)
    .await
}

fn chunk_number(number: i64) -> Result<u32, CaptureError> {
    u32::try_from(number).map_err(|_| CaptureError::Inconsistent("a chunk number"))
}

/// Makes the artifact immutable, settles its reservation, and records the
/// attempt's observation, all or nothing. An identical retry returns the
/// original result.
pub async fn finalize_capture(
    pool: &PgPool,
    request: &FinalizeCapture,
) -> Result<Finalized, CaptureError> {
    let (completeness, reason) = request.completeness.codes();
    let mut tx = begin_write(pool).await?;
    let lock = lock_run_capture(&mut tx, request.run_id).await?;
    let artifact = load_artifact(&mut tx, &lock, request.artifact_id).await?;
    if artifact.finalized {
        let identical = artifact.capture_completeness.as_deref() == Some(completeness)
            && artifact.capture_reason_code.as_deref() == reason;
        return match (identical, artifact.retained_digest) {
            (true, Some(digest)) => Ok(Finalized {
                retained_bytes: from_stored(artifact.retained_bytes)?,
                digest,
            }),
            (true, None) => Err(CaptureError::Inconsistent("a finalized artifact's digest")),
            (false, _) => Err(CaptureError::Conflict),
        };
    }
    require_open_capture(&mut tx, request.run_id).await?;
    if request.completeness == Completeness::Complete
        && artifact
            .content_length
            .is_some_and(|declared| declared != artifact.retained_bytes)
    {
        return Err(CaptureError::LengthMismatch);
    }
    let finalized = finalize_staging(&mut tx, &lock, &artifact, request.completeness).await?;
    commit(tx).await?;
    Ok(finalized)
}

/// Settles the reservation of a staging artifact and records it as finalized.
pub(crate) async fn finalize_staging(
    tx: &mut Transaction<'_, Postgres>,
    lock: &RunCaptureLock,
    artifact: &StoredArtifact,
    completeness: Completeness,
) -> Result<Finalized, CaptureError> {
    let (code, reason) = completeness.codes();
    let retained_bytes = from_stored(artifact.retained_bytes)?;
    let mut accounting = load_accounting(tx, lock).await?;
    let reservation = CaptureReservation::from_stored(from_stored(artifact.reserved_bytes)?);
    accounting.settle(reservation, retained_bytes)?;
    store_accounting(tx, lock, &accounting).await?;

    // A trigger computes the digest from the stored chunks.
    let digest: String = sqlx::query_scalar(
        "UPDATE neoraptor.evidence_artifacts \
         SET lifecycle = 'finalized', reserved_bytes = 0, finalized_at = now(), \
             capture_completeness = $3::neoraptor.capture_completeness, \
             capture_reason_code = $4::neoraptor.capture_reason_code \
         WHERE run_id = $1 AND id = $2 RETURNING retained_digest",
    )
    .bind(lock.run_id())
    .bind(artifact.id)
    .bind(code)
    .bind(reason)
    .fetch_one(&mut **tx)
    .await?;
    let append = lock_run_append(tx, lock.run_id()).await?;
    record_finalized(tx, &append, artifact, completeness, &digest).await?;
    Ok(Finalized {
        retained_bytes,
        digest,
    })
}

/// Records that no response arrived. An identical retry writes nothing. After an
/// operator closed the run's capture, this also covers an unfinished artifact.
pub async fn record_unavailable(pool: &PgPool, request: &Unavailable) -> Result<(), CaptureError> {
    let reason = reason_code(request.reason);
    let mut tx = begin_write(pool).await?;
    let lock = lock_run_capture(&mut tx, request.run_id).await?;
    let request_id: Uuid = sqlx::query_scalar(
        "SELECT request_id FROM neoraptor.execution_attempts WHERE run_id = $1 AND id = $2",
    )
    .bind(request.run_id)
    .bind(request.attempt_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(CaptureError::NotFound)?;

    let stored: Option<bool> = sqlx::query_scalar(
        "SELECT availability = 'unavailable' AND reason_code::text = $3 \
         FROM neoraptor.attempt_observations WHERE run_id = $1 AND attempt_id = $2",
    )
    .bind(request.run_id)
    .bind(request.attempt_id)
    .bind(reason)
    .fetch_optional(&mut *tx)
    .await?;
    match stored {
        Some(true) => return Ok(()),
        Some(false) => return Err(CaptureError::Conflict),
        None => {}
    }
    let has_artifact: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM neoraptor.evidence_artifacts \
                        WHERE run_id = $1 AND attempt_id = $2)",
    )
    .bind(request.run_id)
    .bind(request.attempt_id)
    .fetch_one(&mut *tx)
    .await?;
    if has_artifact && !capture_closed(&mut tx, request.run_id).await? {
        return Err(CaptureError::ArtifactExists);
    }

    observe_unavailable(
        &mut tx,
        &lock,
        request.attempt_id,
        request_id,
        request.reason,
    )
    .await?;
    commit(tx).await?;
    Ok(())
}

/// Records an attempt that has no observation as unavailable.
pub(crate) async fn observe_unavailable(
    tx: &mut Transaction<'_, Postgres>,
    lock: &RunCaptureLock,
    attempt_id: Uuid,
    request_id: Uuid,
    reason: CaptureReasonCode,
) -> Result<(), sqlx::Error> {
    let append = lock_run_append(tx, lock.run_id()).await?;
    let observation = Observation {
        attempt_id,
        request_id,
        availability: "unavailable",
        reason: Some(reason_code(reason)),
        artifact_id: None,
    };
    record_observation(tx, &append, &observation).await
}

/// The declared length as stored, once every field is within its limits.
fn checked_metadata(request: &BeginCapture<'_>) -> Result<Option<i64>, CaptureError> {
    let status_is_valid = (100..=599).contains(&request.http_status);
    let type_is_valid = request.content_type.is_none_or(|value| {
        (1..=MAX_CONTENT_TYPE_BYTES).contains(&value.len())
            && value.bytes().all(|byte| (b' '..=b'~').contains(&byte))
    });
    let length_is_valid = request
        .content_length
        .is_none_or(|length| length <= MAX_EXACT_INTEGER);
    if !(status_is_valid && type_is_valid && length_is_valid) {
        return Err(CaptureError::InvalidMetadata);
    }
    request.content_length.map(to_stored).transpose()
}

/// The limit of an artifact already opened by an identical request.
async fn stored_begin(
    conn: &mut PgConnection,
    request: &BeginCapture<'_>,
    content_length: Option<i64>,
) -> Result<Option<u64>, CaptureError> {
    let row: Option<(bool, i64)> = sqlx::query_as(
        "SELECT run_id = $2 AND attempt_id = $3 AND http_status = $4 \
                AND content_type IS NOT DISTINCT FROM $5 \
                AND content_length IS NOT DISTINCT FROM $6, max_retained_bytes \
         FROM neoraptor.evidence_artifacts WHERE id = $1",
    )
    .bind(request.artifact_id)
    .bind(request.run_id)
    .bind(request.attempt_id)
    .bind(i32::from(request.http_status))
    .bind(request.content_type)
    .bind(content_length)
    .fetch_optional(conn)
    .await?;
    match row {
        Some((true, limit)) => from_stored(limit).map(Some),
        Some((false, _)) => Err(CaptureError::Conflict),
        None => Ok(None),
    }
}

/// What the operator approved for the attempt, which must be launched.
async fn approved_capture(
    conn: &mut PgConnection,
    request: &BeginCapture<'_>,
) -> Result<ApprovedCapture, CaptureError> {
    let (artifact, run, launched): (i64, i64, bool) = sqlx::query_as(
        "SELECT l.artifact_capture_bytes, l.run_capture_bytes, \
                EXISTS (SELECT 1 FROM neoraptor.run_events e \
                        WHERE e.run_id = a.run_id AND e.attempt_id = a.id \
                          AND e.kind = 'launch_authorized') \
         FROM neoraptor.execution_attempts a \
         JOIN neoraptor.approvals p ON p.run_id = a.run_id AND p.id = a.approval_id \
         JOIN neoraptor.resource_limits l ON l.id = p.resource_limits_id \
         WHERE a.run_id = $1 AND a.id = $2",
    )
    .bind(request.run_id)
    .bind(request.attempt_id)
    .fetch_optional(conn)
    .await?
    .ok_or(CaptureError::NotFound)?;
    if !launched {
        return Err(CaptureError::NotLaunched);
    }
    Ok(ApprovedCapture {
        artifact_bytes: from_stored(artifact)?,
        run_bytes: from_stored(run)?,
    })
}

#[derive(sqlx::FromRow)]
pub(crate) struct StoredArtifact {
    id: Uuid,
    attempt_id: Uuid,
    request_id: Uuid,
    finalized: bool,
    capture_completeness: Option<String>,
    capture_reason_code: Option<String>,
    max_retained_bytes: i64,
    reserved_bytes: i64,
    retained_bytes: i64,
    http_status: i32,
    content_length: Option<i64>,
    retained_digest: Option<String>,
}

/// Reads the artifact and locks its row.
pub(crate) async fn load_artifact(
    conn: &mut PgConnection,
    lock: &RunCaptureLock,
    artifact_id: Uuid,
) -> Result<StoredArtifact, CaptureError> {
    sqlx::query_as(
        "SELECT a.id, a.attempt_id, t.request_id, a.lifecycle = 'finalized' AS finalized, \
                a.capture_completeness::text, a.capture_reason_code::text, \
                a.max_retained_bytes, a.reserved_bytes, a.retained_bytes, a.http_status, \
                a.content_length, a.retained_digest \
         FROM neoraptor.evidence_artifacts a \
         JOIN neoraptor.execution_attempts t ON t.run_id = a.run_id AND t.id = a.attempt_id \
         WHERE a.run_id = $1 AND a.id = $2 FOR NO KEY UPDATE OF a",
    )
    .bind(lock.run_id())
    .bind(artifact_id)
    .fetch_optional(conn)
    .await?
    .ok_or(CaptureError::NotFound)
}

pub(crate) async fn capture_closed(
    conn: &mut PgConnection,
    run_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM neoraptor.run_events \
                        WHERE run_id = $1 AND kind = 'capture_closed_unverified')",
    )
    .bind(run_id)
    .fetch_one(conn)
    .await
}

async fn require_open_capture(conn: &mut PgConnection, run_id: Uuid) -> Result<(), CaptureError> {
    if capture_closed(conn, run_id).await? {
        return Err(CaptureError::CaptureClosed);
    }
    Ok(())
}

async fn load_accounting(
    conn: &mut PgConnection,
    lock: &RunCaptureLock,
) -> Result<CaptureAccounting, CaptureError> {
    let (limit, reserved, retained): (i64, i64, i64) = sqlx::query_as(
        "SELECT capture_limit, reserved_bytes, retained_bytes \
         FROM neoraptor.run_capture_accounting WHERE run_id = $1",
    )
    .bind(lock.run_id())
    .fetch_optional(conn)
    .await?
    .ok_or(CaptureError::Inconsistent("the run's capture counters"))?;
    Ok(CaptureAccounting::from_stored(
        from_stored(limit)?,
        from_stored(reserved)?,
        from_stored(retained)?,
    )?)
}

async fn store_accounting(
    conn: &mut PgConnection,
    lock: &RunCaptureLock,
    accounting: &CaptureAccounting,
) -> Result<(), CaptureError> {
    sqlx::query(
        "UPDATE neoraptor.run_capture_accounting \
         SET reserved_bytes = $2, retained_bytes = $3, updated_at = now() WHERE run_id = $1",
    )
    .bind(lock.run_id())
    .bind(to_stored(accounting.reserved())?)
    .bind(to_stored(accounting.retained())?)
    .execute(conn)
    .await?;
    Ok(())
}

/// Appends both events and stores the link and the observation. The database
/// refuses the commit if any of them is missing or disagrees with the artifact.
async fn record_finalized(
    conn: &mut PgConnection,
    lock: &RunAppendLock,
    artifact: &StoredArtifact,
    completeness: Completeness,
    digest: &str,
) -> Result<(), sqlx::Error> {
    let (code, reason) = completeness.codes();
    let payload = Payload::new()
        .id("artifact_id", artifact.id)
        .text("completeness", code)
        .optional_text("reason", reason)
        .integer("http_status", artifact.http_status.into())
        .integer("retained_bytes", artifact.retained_bytes)
        .integer("max_retained_bytes", artifact.max_retained_bytes)
        .text("digest", digest);
    let event = NewEvent {
        request_id: Some(artifact.request_id),
        attempt_id: Some(artifact.attempt_id),
        ..NewEvent::by_ingestion(EventKind::ArtifactFinalized, payload)
    };
    append_next(conn, lock, &event).await?;
    sqlx::query(
        "INSERT INTO neoraptor.artifact_event_links \
         (run_id, artifact_id, event_id, link_kind, created_at) \
         VALUES ($1, $2, $3, 'artifact_finalized', now())",
    )
    .bind(lock.run_id())
    .bind(artifact.id)
    .bind(event.id)
    .execute(&mut *conn)
    .await?;
    let observation = Observation {
        attempt_id: artifact.attempt_id,
        request_id: artifact.request_id,
        availability: code,
        reason,
        artifact_id: Some(artifact.id),
    };
    record_observation(conn, lock, &observation).await
}

struct Observation {
    attempt_id: Uuid,
    request_id: Uuid,
    availability: &'static str,
    reason: Option<&'static str>,
    artifact_id: Option<Uuid>,
}

/// Stores the attempt's observation and its event.
async fn record_observation(
    conn: &mut PgConnection,
    lock: &RunAppendLock,
    observation: &Observation,
) -> Result<(), sqlx::Error> {
    let mut payload = Payload::new()
        .text("availability", observation.availability)
        .optional_text("reason", observation.reason);
    if let Some(artifact_id) = observation.artifact_id {
        payload = payload.id("artifact_id", artifact_id);
    }
    let event = NewEvent {
        request_id: Some(observation.request_id),
        attempt_id: Some(observation.attempt_id),
        ..NewEvent::by_ingestion(EventKind::ObservationRecorded, payload)
    };
    append_next(conn, lock, &event).await?;
    sqlx::query(
        "INSERT INTO neoraptor.attempt_observations \
         (id, run_id, attempt_id, availability, reason_code, artifact_id, event_id, recorded_at) \
         VALUES ($1, $2, $3, $4::neoraptor.observation_availability, \
                 $5::neoraptor.capture_reason_code, $6, $7, now())",
    )
    .bind(Uuid::now_v7())
    .bind(lock.run_id())
    .bind(observation.attempt_id)
    .bind(observation.availability)
    .bind(observation.reason)
    .bind(observation.artifact_id)
    .bind(event.id)
    .execute(conn)
    .await?;
    Ok(())
}

const fn reason_code(reason: CaptureReasonCode) -> &'static str {
    match reason {
        CaptureReasonCode::SourceUnavailable => "source_unavailable",
        CaptureReasonCode::SourceError => "source_error",
        CaptureReasonCode::CapExceeded => "cap_exceeded",
        CaptureReasonCode::WorkerTerminated => "worker_terminated",
        CaptureReasonCode::PersistenceFailure => "persistence_failure",
        CaptureReasonCode::RecoveryInterrupted => "recovery_interrupted",
        CaptureReasonCode::IntegrityFailure => "integrity_failure",
    }
}

/// The inverse of [`reason_code`]; `None` for an unknown code.
pub(crate) fn parse_reason_code(code: &str) -> Option<CaptureReasonCode> {
    [
        CaptureReasonCode::SourceUnavailable,
        CaptureReasonCode::SourceError,
        CaptureReasonCode::CapExceeded,
        CaptureReasonCode::WorkerTerminated,
        CaptureReasonCode::PersistenceFailure,
        CaptureReasonCode::RecoveryInterrupted,
        CaptureReasonCode::IntegrityFailure,
    ]
    .into_iter()
    .find(|reason| reason_code(*reason) == code)
}

fn from_stored(value: i64) -> Result<u64, CaptureError> {
    u64::try_from(value).map_err(|_| CaptureError::Inconsistent("a negative byte count"))
}

fn to_stored(value: u64) -> Result<i64, CaptureError> {
    i64::try_from(value).map_err(|_| CaptureError::Inconsistent("a byte count too large to store"))
}
