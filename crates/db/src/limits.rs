//! Resource limits as the `resource_limits` table stores them.

use neoraptor::domain::{ResourceLimits, ResourceLimitsError, ResourceLimitsInput};
use sqlx::PgConnection;
use std::time::Duration;
use uuid::Uuid;

/// One row. Durations are whole milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
pub(crate) struct StoredLimits {
    execution_runtime_ms: i64,
    connect_timeout_ms: i64,
    response_header_bytes: i64,
    artifact_capture_bytes: i64,
    run_capture_bytes: i64,
    worker_memory_bytes: i64,
    worker_cpu_cores: i32,
    worker_processes: i32,
    writable_temp_bytes: i64,
}

impl StoredLimits {
    /// `None` if a value is larger than its column can hold. A duration is cut to
    /// whole milliseconds, which never raises a limit.
    pub(crate) fn from_input(input: &ResourceLimitsInput) -> Option<Self> {
        let ms = |duration: Duration| i64::try_from(duration.as_millis()).ok();
        let large = |value: u64| i64::try_from(value).ok();
        let small = |value: u32| i32::try_from(value).ok();
        Some(Self {
            execution_runtime_ms: ms(input.execution_runtime)?,
            connect_timeout_ms: ms(input.connect_timeout)?,
            response_header_bytes: large(input.response_header_bytes)?,
            artifact_capture_bytes: large(input.artifact_capture_bytes)?,
            run_capture_bytes: large(input.run_capture_bytes)?,
            worker_memory_bytes: large(input.worker_memory_bytes)?,
            worker_cpu_cores: small(input.worker_cpu_cores)?,
            worker_processes: small(input.worker_processes)?,
            writable_temp_bytes: large(input.writable_temp_bytes)?,
        })
    }

    pub(crate) fn validate(&self) -> Result<ResourceLimits, ResourceLimitsError> {
        // A negative value cannot be stored; as zero it is refused where it matters.
        let large = |value: i64| u64::try_from(value).unwrap_or(0);
        let small = |value: i32| u32::try_from(value).unwrap_or(0);
        ResourceLimits::try_new(ResourceLimitsInput {
            execution_runtime: Duration::from_millis(large(self.execution_runtime_ms)),
            connect_timeout: Duration::from_millis(large(self.connect_timeout_ms)),
            response_header_bytes: large(self.response_header_bytes),
            artifact_capture_bytes: large(self.artifact_capture_bytes),
            run_capture_bytes: large(self.run_capture_bytes),
            worker_memory_bytes: large(self.worker_memory_bytes),
            worker_cpu_cores: small(self.worker_cpu_cores),
            worker_processes: small(self.worker_processes),
            writable_temp_bytes: large(self.writable_temp_bytes),
        })
    }

    pub(crate) async fn load(conn: &mut PgConnection, id: Uuid) -> Result<Self, sqlx::Error> {
        sqlx::query_as(
            "SELECT execution_runtime_ms, connect_timeout_ms, response_header_bytes, \
                    artifact_capture_bytes, run_capture_bytes, worker_memory_bytes, \
                    worker_cpu_cores, worker_processes, writable_temp_bytes \
             FROM neoraptor.resource_limits WHERE id = $1",
        )
        .bind(id)
        .fetch_one(conn)
        .await
    }

    /// Stores the limits and returns their ID.
    pub(crate) async fn insert(&self, conn: &mut PgConnection) -> Result<Uuid, sqlx::Error> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO neoraptor.resource_limits \
             (id, execution_runtime_ms, connect_timeout_ms, response_header_bytes, \
              artifact_capture_bytes, run_capture_bytes, worker_memory_bytes, \
              worker_cpu_cores, worker_processes, writable_temp_bytes) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(id)
        .bind(self.execution_runtime_ms)
        .bind(self.connect_timeout_ms)
        .bind(self.response_header_bytes)
        .bind(self.artifact_capture_bytes)
        .bind(self.run_capture_bytes)
        .bind(self.worker_memory_bytes)
        .bind(self.worker_cpu_cores)
        .bind(self.worker_processes)
        .bind(self.writable_temp_bytes)
        .execute(conn)
        .await?;
        Ok(id)
    }
}
