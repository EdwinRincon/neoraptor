//! Transaction-scoped advisory locks, numbered by lock-order class
//! (docs/m1-protocol.md, "Transaction and ordering requirements"). Take them
//! in ascending class order.
//!
//! Taking a run's lock returns a value that only this module can make. A function
//! that needs the lock asks for that value, so forgetting the lock does not compile.
//! The lock ends with its transaction: use the value only with that transaction.

use sqlx::{PgConnection, Postgres, Transaction};
use uuid::Uuid;

#[derive(Debug, Clone, Copy)]
enum LockClass {
    OperatorStatus = 0,
    Slot = 1,
    RunAuthorization = 3,
    RunCapture = 5,
    RunAppend = 7,
    Configuration = 8,
}

/// Proof that this transaction may decide what the run is allowed to do.
#[derive(Debug)]
pub(crate) struct RunAuthorizationLock(Uuid);

/// Proof that this transaction may write the run's evidence and accounting.
#[derive(Debug)]
pub(crate) struct RunCaptureLock(Uuid);

/// Proof that this transaction may add to the run's history.
#[derive(Debug)]
pub(crate) struct RunAppendLock(Uuid);

impl RunAuthorizationLock {
    pub(crate) const fn run_id(&self) -> Uuid {
        self.0
    }
}

impl RunCaptureLock {
    pub(crate) const fn run_id(&self) -> Uuid {
        self.0
    }
}

impl RunAppendLock {
    pub(crate) const fn run_id(&self) -> Uuid {
        self.0
    }
}

pub(crate) async fn lock_slot(tx: &mut Transaction<'_, Postgres>) -> Result<(), sqlx::Error> {
    lock(tx, LockClass::Slot, None).await
}

pub(crate) async fn lock_configuration(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), sqlx::Error> {
    lock(tx, LockClass::Configuration, None).await
}

pub(crate) async fn lock_run_authorization(
    tx: &mut Transaction<'_, Postgres>,
    run_id: Uuid,
) -> Result<RunAuthorizationLock, sqlx::Error> {
    lock(tx, LockClass::RunAuthorization, Some(run_id)).await?;
    Ok(RunAuthorizationLock(run_id))
}

pub(crate) async fn lock_run_capture(
    tx: &mut Transaction<'_, Postgres>,
    run_id: Uuid,
) -> Result<RunCaptureLock, sqlx::Error> {
    lock(tx, LockClass::RunCapture, Some(run_id)).await?;
    Ok(RunCaptureLock(run_id))
}

pub(crate) async fn lock_run_append(
    tx: &mut Transaction<'_, Postgres>,
    run_id: Uuid,
) -> Result<RunAppendLock, sqlx::Error> {
    lock(tx, LockClass::RunAppend, Some(run_id)).await?;
    Ok(RunAppendLock(run_id))
}

/// `run_id` is `None` for a deployment-wide lock.
async fn lock(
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
