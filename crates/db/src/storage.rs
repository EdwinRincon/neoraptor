//! What went wrong between a command and PostgreSQL, and whether to try again.

/// A command failed in the database, not because of what was asked.
#[derive(Debug)]
pub enum StorageError {
    /// The commit was not acknowledged, so the command may have taken effect. Retry
    /// with the identical request: it writes nothing if the first one did.
    Indeterminate(sqlx::Error),
    /// Nothing was written.
    Database(sqlx::Error),
}

impl StorageError {
    /// Whether the identical request may succeed later without anybody changing
    /// anything. The caller still limits how often it retries.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Indeterminate(_) => true,
            Self::Database(sqlx::Error::PoolTimedOut | sqlx::Error::Io(_)) => true,
            Self::Database(sqlx::Error::Database(e)) => {
                e.code().is_some_and(|code| is_transient(&code))
            }
            Self::Database(_) => false,
        }
    }
}

/// Whether an SQLSTATE describes the moment and not the request.
fn is_transient(sqlstate: &str) -> bool {
    // Class 08 is every connection failure.
    sqlstate.starts_with("08")
        || matches!(
            sqlstate,
            "40001" // serialization_failure
                | "40P01" // deadlock_detected
                | "55P03" // lock_not_available
                | "25P03" // idle_in_transaction_session_timeout
                | "53300" // too_many_connections
                | "57P01" // admin_shutdown
                | "57P02" // crash_shutdown
                | "57P03" // cannot_connect_now
        )
}

impl std::fmt::Display for StorageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Indeterminate(e) => write!(f, "commit outcome unknown: {e}"),
            Self::Database(e) => write!(f, "database error: {e}"),
        }
    }
}

impl std::error::Error for StorageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Indeterminate(e) | Self::Database(e) => Some(e),
        }
    }
}

impl From<sqlx::Error> for StorageError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

/// Lets `?` turn a storage failure into the `Storage` variant of a command's error.
macro_rules! storage_variant {
    ($error:ty) => {
        impl From<$crate::storage::StorageError> for $error {
            fn from(error: $crate::storage::StorageError) -> Self {
                Self::Storage(error)
            }
        }

        impl From<sqlx::Error> for $error {
            fn from(error: sqlx::Error) -> Self {
                Self::Storage(error.into())
            }
        }
    };
}
pub(crate) use storage_variant;

/// Implements `Error` for a command's error whose only cause is its `Storage` variant.
macro_rules! storage_source {
    ($error:ty) => {
        impl std::error::Error for $error {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                match self {
                    Self::Storage(e) => std::error::Error::source(e),
                    _ => None,
                }
            }
        }
    };
}
pub(crate) use storage_source;
