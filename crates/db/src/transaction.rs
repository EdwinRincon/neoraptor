//! Steps shared by the transactions that write.

use crate::locks::lock_operator_status;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

/// Starts a transaction that writes, whatever the server's defaults are.
///
/// Commands read after waiting for a lock, which is current only under
/// `READ COMMITTED`: a stricter level keeps the snapshot from before the wait.
/// PostgreSQL ends a transaction that goes idle for 5 seconds, before those
/// waiting for its locks give up at 10 seconds with SQLSTATE `55P03`.
pub(crate) async fn begin_write(
    pool: &PgPool,
) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
    // One simple query, so the settings cost no extra round trip.
    pool.begin_with(
        "BEGIN ISOLATION LEVEL READ COMMITTED; \
         SET LOCAL idle_in_transaction_session_timeout = '5s'; \
         SET LOCAL lock_timeout = '10s'",
    )
    .await
}

/// Whether `operator_id` may act, held true until this transaction ends.
/// Authentication proves who is calling; whether that operator may still act is
/// stored state, so it is read in the transaction that acts.
pub(crate) async fn lock_active_operator(
    conn: &mut PgConnection,
    operator_id: Uuid,
) -> Result<bool, sqlx::Error> {
    lock_operator_status(conn, operator_id).await?;
    let active: Option<bool> =
        sqlx::query_scalar("SELECT active FROM neoraptor.operators WHERE id = $1")
            .bind(operator_id)
            .fetch_optional(conn)
            .await?;
    Ok(active == Some(true))
}

/// Commits. A failure is `refused` if the server answered, so nothing was written,
/// and otherwise `unknown`.
pub(crate) async fn commit<E>(
    tx: Transaction<'_, Postgres>,
    refused: fn(sqlx::Error) -> E,
    unknown: fn(sqlx::Error) -> E,
) -> Result<(), E> {
    tx.commit().await.map_err(|error| match error {
        sqlx::Error::Database(_) => refused(error),
        _ => unknown(error),
    })
}
