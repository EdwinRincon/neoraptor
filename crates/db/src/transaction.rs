//! Steps shared by the transactions that act for an operator or append events.

use crate::locks::lock_operator_status;
use sqlx::{PgConnection, Postgres, Transaction};
use uuid::Uuid;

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
