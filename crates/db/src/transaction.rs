//! Steps shared by the transactions that act for an operator or append events.

use crate::locks::lock_operator_status;
use sqlx::PgConnection;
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

/// Whether a failed commit is known not to have happened, because the server
/// answered. Otherwise its outcome is unknown.
pub(crate) fn commit_was_refused(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Database(_))
}
