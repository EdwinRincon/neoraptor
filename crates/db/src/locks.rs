//! Transaction-scoped advisory locks, numbered by lock-order class
//! (docs/m1-protocol.md, "Transaction and ordering requirements"). Take them
//! in ascending class order.

use sqlx::PgConnection;
use uuid::Uuid;

#[derive(Debug, Clone, Copy)]
pub(crate) enum LockClass {
    OperatorStatus = 0,
    Slot = 1,
    RunAuthorization = 3,
    RunCapture = 5,
    RunAppend = 7,
    Configuration = 8,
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

/// Blocks a deactivation of `operator_id` until this transaction ends. The
/// exclusive side is taken by a trigger on `operators`.
pub(crate) async fn lock_operator_status(
    conn: &mut PgConnection,
    operator_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1, hashtext($2::text))")
        .bind(LockClass::OperatorStatus as i32)
        .bind(operator_id)
        .execute(conn)
        .await?;
    Ok(())
}
