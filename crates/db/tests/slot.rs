//! Gate B: when the execution slot may change hands
//! (docs/m1-protocol.md#slot-release-guard). Each refusal is checked through the
//! command and through plain SQL, because the database must hold without the command.

mod common;

use common::{
    Phases, TestEnv, commit_acknowledgement_losing_control_pool, confirm_cleanup, hold_lock,
    next_event, overlapping, reserve_claim, seed_attempt_chain, seed_broker,
    seed_deployment_identity, seed_operator, seed_run, sqlstate, start_env,
};
use neoraptor::domain::CaptureReasonCode;
use neoraptor_db::StorageError;
use neoraptor_db::evidence::{BeginCapture, Unavailable, begin_capture, record_unavailable};
use neoraptor_db::recovery::{CloseCapture, close_capture, recover_capture};
use neoraptor_db::slot::{ReleaseBlocker, ReleaseError, Released, release_slot};
use uuid::Uuid;

const SLOT: i32 = 1;
const NOT_READY: &str = "55000";
const CHECK_VIOLATION: &str = "23514";

const UNKNOWN: &str = r#"{"outcome":"unknown"}"#;
const DENIED: &str = r#"{"outcome":"not_started","reason":"denied"}"#;

struct Ctx {
    env: TestEnv,
    operator_id: Uuid,
    tenant: (Uuid, Uuid),
}

#[derive(Clone, Copy)]
struct Attempt {
    run_id: Uuid,
    id: Uuid,
}

impl Ctx {
    async fn new() -> Self {
        let env = start_env().await;
        let operator_id = seed_operator(&env).await;
        let tenant = seed_deployment_identity(&env).await;
        Self {
            env,
            operator_id,
            tenant,
        }
    }

    /// An attempt with no claim.
    async fn unclaimed(&self) -> Attempt {
        let run_id = seed_run(&self.env, self.operator_id, self.tenant.0, self.tenant.1).await;
        let chain = seed_attempt_chain(&self.env, run_id, self.operator_id).await;
        Attempt {
            run_id,
            id: chain.attempt_id,
        }
    }

    /// An attempt with a reserved claim.
    async fn reserved(&self) -> Attempt {
        let attempt = self.unclaimed().await;
        reserve_claim(&self.env, attempt.id).await;
        attempt
    }

    /// An attempt that holds the slot.
    async fn occupying(&self) -> Attempt {
        let attempt = self.reserved().await;
        self.set_active(Some(attempt.id)).await.expect("occupy");
        attempt
    }

    /// The same, launched and confirmed stopped, with an unknown outcome. Only its
    /// evidence is missing.
    async fn finished_launch(&self) -> Attempt {
        let attempt = self.occupying().await;
        self.event(attempt, "launch_authorized", "{}").await;
        self.event(attempt, "worker_stopped", "{}").await;
        self.event(attempt, "attempt_outcome_recorded", UNKNOWN)
            .await;
        confirm_cleanup(&self.env, attempt.id).await;
        attempt
    }

    /// An attempt that was denied before launch and is ready to be released.
    async fn denied(&self) -> Attempt {
        let attempt = self.occupying().await;
        self.event(attempt, "attempt_outcome_recorded", DENIED)
            .await;
        confirm_cleanup(&self.env, attempt.id).await;
        attempt
    }

    async fn event(&self, attempt: Attempt, kind: &str, payload: &str) {
        let Attempt { run_id, id } = attempt;
        next_event(&self.env.broker, run_id, kind, "broker", id, payload).await;
    }

    async fn release(&self, attempt: Attempt) -> Result<Released, ReleaseError> {
        release_slot(&self.env.control, attempt.id).await
    }

    /// Writes the slot's attempt with plain SQL, as the role that owns the slot.
    async fn set_active(&self, attempt_id: Option<Uuid>) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE neoraptor.deployment_execution_slot SET active_attempt_id = $1")
            .bind(attempt_id)
            .execute(&self.env.control)
            .await
            .map(|_| ())
    }

    async fn set_state(&self, state: &str) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE neoraptor.deployment_execution_slot \
             SET state = $1::neoraptor.execution_slot_state",
        )
        .bind(state)
        .execute(&self.env.control)
        .await
        .map(|_| ())
    }

    async fn active(&self) -> Option<Uuid> {
        sqlx::query_scalar("SELECT active_attempt_id FROM neoraptor.deployment_execution_slot")
            .fetch_one(&self.env.control)
            .await
            .expect("read the slot")
    }

    /// Asserts that neither the command nor plain SQL can release the slot.
    async fn assert_blocked(&self, attempt: Attempt, expected: ReleaseBlocker) {
        let err = self.release(attempt).await.unwrap_err();
        assert!(
            matches!(err, ReleaseError::Blocked(blocker) if blocker == expected),
            "{expected:?}: {err}"
        );
        let err = self.set_active(None).await.unwrap_err();
        assert_eq!(sqlstate(&err), NOT_READY, "{expected:?}: {err}");
        assert_eq!(self.active().await, Some(attempt.id), "{expected:?}");
    }

    async fn assert_released(&self, attempt: Attempt) {
        assert_eq!(self.release(attempt).await.expect("release"), Released::Now);
        assert_eq!(self.active().await, None);
    }

    /// Runs `UPDATE execution_claims SET <change>` on one claim, as the broker.
    async fn change_claim(
        &self,
        attempt: Attempt,
        change: &'static str,
    ) -> Result<(), sqlx::Error> {
        let sql = format!("UPDATE neoraptor.execution_claims SET {change} WHERE attempt_id = $1");
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(attempt.id)
            .execute(&self.env.broker)
            .await
            .map(|_| ())
    }

    async fn begin_capture(&self, attempt: Attempt) {
        let request = BeginCapture {
            run_id: attempt.run_id,
            attempt_id: attempt.id,
            artifact_id: Uuid::now_v7(),
            http_status: 200,
            content_type: None,
            content_length: None,
        };
        begin_capture(&self.env.ingestion, &request)
            .await
            .expect("begin capture");
    }

    async fn record_unavailable(&self, attempt: Attempt) {
        let request = Unavailable {
            run_id: attempt.run_id,
            attempt_id: attempt.id,
            reason: CaptureReasonCode::SourceUnavailable,
        };
        record_unavailable(&self.env.ingestion, &request)
            .await
            .expect("record unavailable");
    }

    /// Changes stored rows as no service can: every trigger is off.
    async fn damage(&self, sql: &'static str) {
        let mut tx = self.env.migrator.begin().await.expect("begin");
        sqlx::query("SET LOCAL session_replication_role = replica")
            .execute(&mut *tx)
            .await
            .expect("disable triggers");
        sqlx::query(sql).execute(&mut *tx).await.expect("damage");
        tx.commit().await.expect("commit damage");
    }
}

#[tokio::test]
async fn a_worker_that_is_not_confirmed_gone_keeps_the_slot() {
    let ctx = Ctx::new().await;
    let attempt = ctx.occupying().await;
    ctx.event(attempt, "attempt_outcome_recorded", DENIED).await;
    // `not_created` is only the initial value: nobody has looked yet.
    ctx.assert_blocked(attempt, ReleaseBlocker::WorkerNotConfirmed)
        .await;
}

#[tokio::test]
async fn a_launched_attempt_keeps_the_slot_until_its_stop_is_recorded() {
    let ctx = Ctx::new().await;
    let attempt = ctx.occupying().await;
    ctx.event(attempt, "launch_authorized", "{}").await;
    ctx.event(attempt, "attempt_outcome_recorded", UNKNOWN)
        .await;
    ctx.record_unavailable(attempt).await;
    confirm_cleanup(&ctx.env, attempt.id).await;
    ctx.assert_blocked(attempt, ReleaseBlocker::WorkerNotConfirmed)
        .await;

    ctx.event(attempt, "worker_stopped", "{}").await;
    ctx.assert_released(attempt).await;
}

#[tokio::test]
async fn an_attempt_without_an_outcome_keeps_the_slot() {
    let ctx = Ctx::new().await;
    let attempt = ctx.occupying().await;
    confirm_cleanup(&ctx.env, attempt.id).await;
    ctx.assert_blocked(attempt, ReleaseBlocker::OutcomeMissing)
        .await;
}

#[tokio::test]
async fn an_unknown_outcome_releases_once_the_launch_is_observed() {
    let ctx = Ctx::new().await;
    let attempt = ctx.finished_launch().await;
    ctx.assert_blocked(attempt, ReleaseBlocker::CaptureUnresolved)
        .await;
    ctx.record_unavailable(attempt).await;
    ctx.assert_released(attempt).await;
}

#[tokio::test]
async fn an_unfinished_capture_keeps_the_slot_until_it_is_recovered() {
    let ctx = Ctx::new().await;
    let attempt = ctx.finished_launch().await;
    ctx.begin_capture(attempt).await;
    ctx.assert_blocked(attempt, ReleaseBlocker::CaptureUnresolved)
        .await;
    recover_capture(&ctx.env.ingestion, attempt.run_id)
        .await
        .expect("recover");
    ctx.assert_released(attempt).await;
}

#[tokio::test]
async fn staged_evidence_keeps_the_slot_whatever_the_counters_say() {
    let ctx = Ctx::new().await;
    let attempt = ctx.finished_launch().await;
    ctx.begin_capture(attempt).await;
    recover_capture(&ctx.env.ingestion, attempt.run_id)
        .await
        .expect("recover");
    // Observed, and nothing is reserved or retained.
    ctx.damage(
        "UPDATE neoraptor.evidence_artifacts \
         SET lifecycle = 'staging', capture_completeness = NULL, capture_reason_code = NULL, \
             finalized_at = NULL, reserved_bytes = max_retained_bytes",
    )
    .await;
    ctx.assert_blocked(attempt, ReleaseBlocker::CaptureUnresolved)
        .await;
}

#[tokio::test]
async fn counters_that_disagree_with_the_evidence_keep_the_slot() {
    let ctx = Ctx::new().await;
    let attempt = ctx.denied().await;
    for (damage, repair) in [
        (
            "UPDATE neoraptor.run_capture_accounting SET retained_bytes = 1",
            "UPDATE neoraptor.run_capture_accounting SET retained_bytes = 0",
        ),
        (
            "UPDATE neoraptor.run_capture_accounting SET reserved_bytes = 1",
            "UPDATE neoraptor.run_capture_accounting SET reserved_bytes = 0",
        ),
    ] {
        ctx.damage(damage).await;
        ctx.assert_blocked(attempt, ReleaseBlocker::CaptureUnresolved)
            .await;
        ctx.damage(repair).await;
    }
    ctx.assert_released(attempt).await;
}

#[tokio::test]
async fn closing_a_damaged_capture_lets_the_slot_go() {
    let ctx = Ctx::new().await;
    let attempt = ctx.finished_launch().await;
    ctx.begin_capture(attempt).await;
    ctx.damage("UPDATE neoraptor.evidence_artifacts SET retained_bytes = 1")
        .await;
    ctx.assert_blocked(attempt, ReleaseBlocker::CaptureUnresolved)
        .await;
    let request = CloseCapture {
        run_id: attempt.run_id,
        operator_id: ctx.operator_id,
    };
    close_capture(&ctx.env.control, &request)
        .await
        .expect("close");
    ctx.assert_released(attempt).await;
}

#[tokio::test]
async fn a_denied_attempt_is_released_once_and_a_repeat_changes_nothing() {
    let ctx = Ctx::new().await;
    let first = ctx.denied().await;
    ctx.assert_released(first).await;

    let next = ctx.occupying().await;
    let repeated = ctx.release(first).await.expect("repeat");
    assert_eq!(repeated, Released::Already);
    assert_eq!(ctx.active().await, Some(next.id), "the next run keeps it");
}

#[tokio::test]
async fn an_unknown_attempt_cannot_be_released() {
    let ctx = Ctx::new().await;
    let err = release_slot(&ctx.env.control, Uuid::now_v7())
        .await
        .unwrap_err();
    assert!(matches!(err, ReleaseError::NotFound), "{err}");
}

#[tokio::test]
async fn one_attempt_cannot_replace_another() {
    let ctx = Ctx::new().await;
    // Even when the first could be released.
    let first = ctx.denied().await;
    let second = ctx.reserved().await;
    let err = ctx.set_active(Some(second.id)).await.unwrap_err();
    assert_eq!(sqlstate(&err), NOT_READY, "{err}");
    assert_eq!(ctx.active().await, Some(first.id));
}

#[tokio::test]
async fn only_a_fresh_attempt_can_occupy_the_slot() {
    let ctx = Ctx::new().await;
    let released = ctx.denied().await;
    ctx.assert_released(released).await;
    let advanced = ctx.reserved().await;
    ctx.change_claim(advanced, "launch_progress = 'claimed'")
        .await
        .expect("advance");
    let unclaimed = ctx.unclaimed().await;

    for (case, attempt) in [
        ("released", released),
        ("advanced", advanced),
        ("unclaimed", unclaimed),
    ] {
        let err = ctx.set_active(Some(attempt.id)).await.unwrap_err();
        assert_eq!(sqlstate(&err), NOT_READY, "{case}: {err}");
    }
    assert_eq!(ctx.active().await, None);
}

#[tokio::test]
async fn a_disabled_slot_is_enabled_only_when_free() {
    let ctx = Ctx::new().await;
    let attempt = ctx.denied().await;
    ctx.set_state("recovery_disabled").await.expect("disable");
    let err = ctx.set_state("enabled").await.unwrap_err();
    assert_eq!(sqlstate(&err), NOT_READY, "{err}");

    // Releasing it does not enable it.
    ctx.assert_released(attempt).await;
    let next = ctx.reserved().await;
    let err = ctx.set_active(Some(next.id)).await.unwrap_err();
    assert_eq!(sqlstate(&err), NOT_READY, "{err}");

    ctx.set_state("enabled").await.expect("enable a free slot");
    ctx.set_active(Some(next.id)).await.expect("occupy");
}

#[tokio::test]
async fn cleanup_is_confirmed_only_by_a_broker_that_found_the_worker_gone() {
    let ctx = Ctx::new().await;
    let attempt = ctx.reserved().await;
    let err = ctx
        .change_claim(
            attempt,
            "worker_presence = 'absent', cleanup_confirmed_at = now()",
        )
        .await
        .unwrap_err();
    assert_eq!(sqlstate(&err), CHECK_VIOLATION, "no broker: {err}");

    seed_broker(&ctx.env).await;
    for present in [
        "not_created",
        "creation_unknown",
        "created",
        "start_unknown",
        "running",
        "ownership_unknown",
    ] {
        let err = sqlx::query(
            "UPDATE neoraptor.execution_claims \
             SET broker_instance_id = (SELECT id FROM neoraptor.broker_instances), \
                 worker_presence = $2::neoraptor.worker_presence, cleanup_confirmed_at = now() \
             WHERE attempt_id = $1",
        )
        .bind(attempt.id)
        .bind(present)
        .execute(&ctx.env.broker)
        .await
        .unwrap_err();
        assert_eq!(sqlstate(&err), CHECK_VIOLATION, "{present}: {err}");
    }
}

#[tokio::test]
async fn a_cleaned_up_claim_can_never_launch() {
    let ctx = Ctx::new().await;
    let attempt = ctx.reserved().await;
    confirm_cleanup(&ctx.env, attempt.id).await;
    seed_broker(&ctx.env).await;
    for change in [
        "launch_progress = 'claimed'",
        "worker_presence = 'stopped'",
        "broker_instance_id = (SELECT id FROM neoraptor.broker_instances ORDER BY id DESC LIMIT 1)",
        "cleanup_confirmed_at = NULL",
    ] {
        let err = ctx.change_claim(attempt, change).await.unwrap_err();
        assert_eq!(sqlstate(&err), NOT_READY, "{change}: {err}");
    }
    // The outcome may be learned after cleanup.
    ctx.change_claim(attempt, "outcome_knowledge = 'unknown'")
        .await
        .expect("mirror the outcome");
}

#[tokio::test]
async fn a_claim_starts_in_its_initial_state() {
    let ctx = Ctx::new().await;
    let attempt = ctx.unclaimed().await;
    let broker_id = seed_broker(&ctx.env).await;
    for (progress, presence, broker, clean) in [
        ("claimed", "not_created", None, false),
        ("reserved", "absent", None, false),
        ("reserved", "not_created", Some(broker_id), false),
        ("reserved", "absent", Some(broker_id), true),
    ] {
        let err = sqlx::query(
            "INSERT INTO neoraptor.execution_claims \
             (attempt_id, launch_progress, worker_presence, cancellation_status, \
              outcome_knowledge, broker_instance_id, worker_identity, reserved_at, updated_at, \
              cleanup_confirmed_at) \
             VALUES ($1, $2::neoraptor.launch_progress, $3::neoraptor.worker_presence, \
                     'not_requested', 'not_established', $4, $5, now(), now(), \
                     CASE WHEN $6 THEN now() END)",
        )
        .bind(attempt.id)
        .bind(progress)
        .bind(presence)
        .bind(broker)
        .bind(Uuid::now_v7())
        .bind(clean)
        .execute(&ctx.env.control)
        .await
        .unwrap_err();
        assert_eq!(sqlstate(&err), NOT_READY, "{progress}, {presence}: {err}");
    }
}

#[tokio::test]
async fn two_concurrent_releases_free_the_slot_once() {
    let ctx = Ctx::new().await;
    let attempt = ctx.denied().await;
    let hold = hold_lock(&ctx.env, SLOT, None).await;
    let (a, b) = overlapping(&ctx.env, hold, ctx.release(attempt), ctx.release(attempt)).await;
    let results = [a.expect("first"), b.expect("second")];
    assert!(
        results.contains(&Released::Now) && results.contains(&Released::Already),
        "{results:?}"
    );
}

#[tokio::test]
async fn a_lost_release_commit_is_indeterminate_and_a_retry_is_safe() {
    let ctx = Ctx::new().await;
    let attempt = ctx.denied().await;
    let lossy = commit_acknowledgement_losing_control_pool(&ctx.env, Phases::start()).await;
    let err = release_slot(&lossy, attempt.id).await.unwrap_err();
    assert!(
        matches!(err, ReleaseError::Storage(StorageError::Indeterminate(_))),
        "{err}"
    );
    assert_eq!(
        ctx.release(attempt).await.expect("retry"),
        Released::Already
    );
    assert_eq!(ctx.active().await, None);
}
