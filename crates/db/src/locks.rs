//! Transaction-scoped advisory locks, numbered by lock-order class
//! (docs/m1-protocol.md, "Transaction and ordering requirements"). Take them
//! in ascending class order.

use sqlx::PgConnection;
use uuid::Uuid;

#[derive(Debug, Clone, Copy)]
pub(crate) enum LockClass {
    Slot = 1,
    RunAuthorization = 3,
    RunAppend = 7,
}

/// `run_id` is `None` for a deployment-wide lock.
pub(crate) async fn lock(
    conn: &mut PgConnection,
    class: LockClass,
    run_id: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock($1, coalesce(hashtext($2::text), 0))")
        .bind(class as i32)
        .bind(run_id)
        .execute(conn)
        .await?;
    Ok(())
}
