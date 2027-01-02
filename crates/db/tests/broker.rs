//! Gate B: only the current broker writes, and a launch is recorded one step at a time
//! (docs/m1-protocol.md#claim-fencing). The rules are checked through the commands and
//! through plain SQL, because the database must hold without the commands.

mod common;

use common::{
    Phases, SEEDED_HOST, TestEnv, begin_as, commit_acknowledgement_losing_pool, next_event,
    reserve_claim, seed_attempt_chain, seed_attempt_chain_with, seed_deployment_identity,
    seed_operator, seed_run, sqlstate, start_env, until_waiting,
};
use neoraptor::config::{FixtureEndpoint, ImageDigest};
use neoraptor::domain::{CaptureReasonCode, ExecutionOutcome, NotStartedReason};
use neoraptor_db::StorageError;
use neoraptor_db::broker::{
    BrokerEpoch, BrokerError, LaunchProgress, PendingAttempt, Recorded, RegisterBroker, WorkerEnd,
    authorize_launch, claim_attempt, confirm_cleanup, next_attempt, record_created,
    record_launch_failed, record_outcome, record_started, record_worker_end, register_broker,
    request_create, request_start, unfinished_claims,
};
use neoraptor_db::evidence::{Unavailable, record_unavailable};
use neoraptor_db::slot::{Released, release_slot};
use std::net::Ipv4Addr;
use std::pin::pin;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

const REFUSED: &str = "55000";
const SUPERSEDED: &str = "NR001";
const CHECK_VIOLATION: &str = "23514";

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

    async fn reserved(&self) -> Attempt {
        let run_id = seed_run(&self.env, self.operator_id, self.tenant.0, self.tenant.1).await;
        let id = seed_attempt_chain(&self.env, run_id, self.operator_id)
            .await
            .attempt_id;
        reserve_claim(&self.env, id).await;
        Attempt { run_id, id }
    }

    async fn occupy_slot(&self, attempt: Attempt) {
        sqlx::query("UPDATE neoraptor.deployment_execution_slot SET active_attempt_id = $1")
            .bind(attempt.id)
            .execute(&self.env.control)
            .await
            .expect("occupy the slot");
    }

    async fn register(&self) -> BrokerEpoch {
        self.register_on(SEEDED_HOST).await.expect("register")
    }

    async fn register_on(&self, host_identity: &str) -> Result<BrokerEpoch, BrokerError> {
        let request = RegisterBroker {
            deployment_id: Uuid::now_v7(),
            host_identity,
        };
        register_broker(&self.env.broker, &request).await
    }

    /// An attempt that the broker brought to `progress`.
    async fn at(&self, epoch: &BrokerEpoch, progress: LaunchProgress) -> Attempt {
        let attempt = self.reserved().await;
        self.launch(epoch, attempt, progress).await;
        attempt
    }

    /// Brings a reserved attempt to `progress`.
    async fn launch(&self, epoch: &BrokerEpoch, attempt: Attempt, progress: LaunchProgress) {
        use LaunchProgress as P;
        let pool = &self.env.broker;
        for step in P::ALL.iter().take_while(|s| **s as u8 <= progress as u8) {
            let recorded = match step {
                P::Reserved => continue,
                P::Claimed => claim_attempt(pool, epoch, attempt.id).await,
                P::LaunchAuthorized => {
                    authorize_launch(pool, epoch, attempt.id, SystemTime::now).await
                }
                P::CreateRequested => request_create(pool, epoch, attempt.id).await,
                P::ContainerCreated => {
                    record_created(pool, epoch, attempt.id, &container(attempt.id)).await
                }
                P::StartRequested => request_start(pool, epoch, attempt.id).await,
                P::WorkerStarted => record_started(pool, epoch, attempt.id).await,
                P::LaunchFailed => panic!("a launch fails from an earlier step"),
            };
            assert_eq!(recorded.expect("advance"), Recorded::Now, "{step:?}");
        }
    }

    /// Runs `UPDATE execution_claims SET <change>` on one claim, stating the epoch.
    async fn change(
        &self,
        epoch: &BrokerEpoch,
        attempt: Attempt,
        change: &str,
    ) -> Result<(), sqlx::Error> {
        let sql = format!("UPDATE neoraptor.execution_claims SET {change} WHERE attempt_id = $1");
        let mut tx = begin_as(&self.env, epoch).await;
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(attempt.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    }

    /// The kinds of the attempt's events, in order.
    async fn history(&self, attempt: Attempt) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT kind::text FROM neoraptor.run_events WHERE attempt_id = $1 \
             ORDER BY event_sequence",
        )
        .bind(attempt.id)
        .fetch_all(&self.env.broker)
        .await
        .expect("history")
    }

    async fn cancel(&self, attempt: Attempt) {
        let Attempt { run_id, id } = attempt;
        sqlx::query(
            "INSERT INTO neoraptor.run_events \
             (id, run_id, event_sequence, schema_version, kind, actor, actor_operator_id, \
              actor_reference, attempt_id, payload, recorded_at) \
             SELECT $1, $2, max(event_sequence) + 1, 1, 'cancellation_requested', 'operator', $3, \
                    'test', $4, '{}', now() \
             FROM neoraptor.run_events WHERE run_id = $2",
        )
        .bind(Uuid::now_v7())
        .bind(run_id)
        .bind(self.operator_id)
        .bind(id)
        .execute(&self.env.control)
        .await
        .expect("request cancellation");
    }
}

/// Docker never gives two containers the same ID.
fn container(attempt_id: Uuid) -> String {
    format!("container-{attempt_id}")
}

/// Every command a replaced broker could still send.
async fn all_commands(
    ctx: &Ctx,
    epoch: &BrokerEpoch,
    id: Uuid,
) -> Vec<Result<Recorded, BrokerError>> {
    let pool = &ctx.env.broker;
    vec![
        claim_attempt(pool, epoch, id).await,
        authorize_launch(pool, epoch, id, SystemTime::now).await,
        request_create(pool, epoch, id).await,
        record_created(pool, epoch, id, &container(id)).await,
        request_start(pool, epoch, id).await,
        record_started(pool, epoch, id).await,
        record_launch_failed(pool, epoch, id).await,
        record_worker_end(pool, epoch, id, WorkerEnd::Absent, None).await,
        record_outcome(pool, epoch, id, ExecutionOutcome::Unknown).await,
        confirm_cleanup(pool, epoch, id).await,
    ]
}

#[tokio::test]
async fn a_replaced_broker_can_write_nothing() {
    let ctx = Ctx::new().await;
    let old = ctx.register().await;
    let attempt = ctx.at(&old, LaunchProgress::CreateRequested).await;
    let before = ctx.history(attempt).await;
    let new = ctx.register().await;
    assert!(new.number() > old.number());

    for result in all_commands(&ctx, &old, attempt.id).await {
        assert!(matches!(result, Err(BrokerError::Superseded)), "{result:?}");
    }
    let listed = unfinished_claims(&ctx.env.broker, &old).await;
    assert!(matches!(listed, Err(BrokerError::Superseded)), "{listed:?}");
    let err = ctx
        .change(&old, attempt, "worker_end = 'absent'")
        .await
        .unwrap_err();
    assert_eq!(sqlstate(&err), SUPERSEDED, "{err}");
    assert_eq!(ctx.history(attempt).await, before);
}

#[tokio::test]
async fn a_broker_event_needs_the_current_epoch() {
    let ctx = Ctx::new().await;
    let old = ctx.register().await;
    let attempt = ctx.reserved().await;
    ctx.register().await;
    let insert = "INSERT INTO neoraptor.run_events \
                  (id, run_id, event_sequence, schema_version, kind, actor, actor_reference, \
                   attempt_id, payload, recorded_at) \
                  VALUES ($1, $2, 2, 1, 'worker_stopped', 'broker', 'test', $3, '{}', now())";
    for stated in [Some(old.number().to_string()), Some(String::new()), None] {
        let mut tx = match &stated {
            Some(_) => ctx.env.broker.begin().await.expect("begin"),
            // Connects without the setting that the test pool adds.
            None => commit_acknowledgement_losing_pool(
                &ctx.env,
                neoraptor_db::roles::BROKER,
                Phases::start(),
            )
            .await
            .begin()
            .await
            .expect("begin"),
        };
        if let Some(value) = &stated {
            sqlx::query("SELECT set_config('neoraptor.broker_epoch', $1, true)")
                .bind(value)
                .execute(&mut *tx)
                .await
                .expect("state an epoch");
        }
        let err = sqlx::query(insert)
            .bind(Uuid::now_v7())
            .bind(attempt.run_id)
            .bind(attempt.id)
            .execute(&mut *tx)
            .await
            .unwrap_err();
        assert_eq!(sqlstate(&err), SUPERSEDED, "{stated:?}: {err}");
    }
}

/// Under a stricter level a broker would not see the replacement it waited for.
#[tokio::test]
async fn broker_writes_require_read_committed() {
    let ctx = Ctx::new().await;
    let epoch = ctx.register().await;
    let attempt = ctx.at(&epoch, LaunchProgress::Claimed).await;
    let mut tx = ctx
        .env
        .broker
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
        .await
        .expect("begin");
    sqlx::query("SELECT set_config('neoraptor.broker_epoch', $1, true)")
        .bind(epoch.number().to_string())
        .execute(&mut *tx)
        .await
        .expect("state the epoch");
    let err = sqlx::query(
        "UPDATE neoraptor.execution_claims SET worker_end = 'absent' WHERE attempt_id = $1",
    )
    .bind(attempt.id)
    .execute(&mut *tx)
    .await
    .unwrap_err();
    assert_eq!(sqlstate(&err), REFUSED, "{err}");
    tx.rollback().await.expect("rollback");

    let mut tx = ctx
        .env
        .broker
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
        .await
        .expect("begin");
    let err = sqlx::query(
        "INSERT INTO neoraptor.broker_instances (id, deployment_id, host_identity, started_at) \
         VALUES ($1, $1, $2, now())",
    )
    .bind(Uuid::now_v7())
    .bind(SEEDED_HOST)
    .execute(&mut *tx)
    .await
    .unwrap_err();
    assert_eq!(sqlstate(&err), REFUSED, "{err}");
}

/// A write that began first finishes before the replacement is registered, so the new
/// broker reads everything the old one recorded.
#[tokio::test]
async fn a_replacement_waits_for_a_write_in_progress() {
    let ctx = Ctx::new().await;
    let old = ctx.register().await;
    let attempt = ctx.at(&old, LaunchProgress::CreateRequested).await;
    let mut write = begin_as(&ctx.env, &old).await;
    sqlx::query(
        "UPDATE neoraptor.execution_claims SET worker_end = 'absent' WHERE attempt_id = $1",
    )
    .bind(attempt.id)
    .execute(&mut *write)
    .await
    .expect("write");

    let new = {
        let mut registering = pin!(ctx.register());
        tokio::select! {
            _ = &mut registering => panic!("registration did not wait"),
            () = until_waiting(&ctx.env, 1, || false) => {}
        }
        write.commit().await.expect("commit");
        registering.await
    };
    let claims = unfinished_claims(&ctx.env.broker, &new)
        .await
        .expect("list");
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].worker_end, Some(WorkerEnd::Absent));
}

#[tokio::test]
async fn another_host_registers_only_once_every_claim_is_finished() {
    let ctx = Ctx::new().await;
    let epoch = ctx.register().await;
    // Nobody launched this one, so any host may.
    ctx.reserved().await;
    let attempt = ctx.at(&epoch, LaunchProgress::Claimed).await;
    let refused = ctx.register_on("other-host").await;
    assert!(
        matches!(refused, Err(BrokerError::UnfinishedElsewhere)),
        "{refused:?}"
    );

    let pool = &ctx.env.broker;
    record_worker_end(pool, &epoch, attempt.id, WorkerEnd::Absent, None)
        .await
        .expect("worker end");
    confirm_cleanup(pool, &epoch, attempt.id)
        .await
        .expect("cleanup");
    ctx.register_on("other-host").await.expect("register");
}

#[tokio::test]
async fn a_launch_is_recorded_from_claim_to_free_slot() {
    let ctx = Ctx::new().await;
    let epoch = ctx.register().await;
    let attempt = ctx.reserved().await;
    ctx.occupy_slot(attempt).await;
    ctx.launch(&epoch, attempt, LaunchProgress::WorkerStarted)
        .await;
    let pool = &ctx.env.broker;

    let claims = unfinished_claims(pool, &epoch).await.expect("list");
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].attempt_id, attempt.id);
    assert_eq!(claims[0].run_id, attempt.run_id);
    assert_eq!(claims[0].progress, LaunchProgress::WorkerStarted);
    assert_eq!(claims[0].container_id, Some(container(attempt.id)));
    assert_eq!(claims[0].worker_end, None);

    let end = record_worker_end(
        pool,
        &epoch,
        attempt.id,
        WorkerEnd::Stopped,
        Some(&container(attempt.id)),
    )
    .await;
    assert_eq!(end.expect("worker end"), Recorded::Now);
    let outcome = record_outcome(pool, &epoch, attempt.id, ExecutionOutcome::Completed).await;
    assert_eq!(outcome.expect("outcome"), Recorded::Now);
    let cleanup = confirm_cleanup(pool, &epoch, attempt.id).await;
    assert_eq!(cleanup.expect("cleanup"), Recorded::Now);
    assert!(
        unfinished_claims(pool, &epoch)
            .await
            .expect("list")
            .is_empty()
    );
    assert_eq!(
        ctx.history(attempt).await,
        [
            "execution_claimed",
            "launch_authorized",
            "worker_created",
            "worker_started",
            "worker_stopped",
            "attempt_outcome_recorded",
        ]
    );
    let times: bool = sqlx::query_scalar(
        "SELECT num_nulls(claimed_at, create_start_started_at, start_requested_at, \
                          observed_worker_started_at) = 0 \
         FROM neoraptor.execution_claims WHERE attempt_id = $1",
    )
    .bind(attempt.id)
    .fetch_one(pool)
    .await
    .expect("times");
    assert!(times, "every step has its time");

    let unavailable = Unavailable {
        run_id: attempt.run_id,
        attempt_id: attempt.id,
        reason: CaptureReasonCode::SourceUnavailable,
    };
    record_unavailable(&ctx.env.ingestion, &unavailable)
        .await
        .expect("observation");
    let released = release_slot(&ctx.env.control, attempt.id).await;
    assert_eq!(released.expect("release"), Released::Now);
}

#[tokio::test]
async fn a_repeated_command_changes_nothing() {
    let ctx = Ctx::new().await;
    let epoch = ctx.register().await;
    let attempt = ctx.at(&epoch, LaunchProgress::WorkerStarted).await;
    let pool = &ctx.env.broker;
    record_worker_end(pool, &epoch, attempt.id, WorkerEnd::Absent, None)
        .await
        .expect("worker end");
    record_outcome(pool, &epoch, attempt.id, ExecutionOutcome::Unknown)
        .await
        .expect("outcome");
    confirm_cleanup(pool, &epoch, attempt.id)
        .await
        .expect("cleanup");
    let before = ctx.history(attempt).await;

    let failed_launch = 6;
    for (i, result) in all_commands(&ctx, &epoch, attempt.id)
        .await
        .into_iter()
        .enumerate()
    {
        if i == failed_launch {
            assert!(
                matches!(
                    result,
                    Err(BrokerError::OutOfOrder(LaunchProgress::WorkerStarted))
                ),
                "{result:?}"
            );
        } else {
            assert_eq!(result.expect("repeat"), Recorded::Already, "command {i}");
        }
    }
    assert_eq!(ctx.history(attempt).await, before);

    let conflicts = [
        record_created(pool, &epoch, attempt.id, "c2").await,
        record_worker_end(pool, &epoch, attempt.id, WorkerEnd::Stopped, None).await,
        record_worker_end(pool, &epoch, attempt.id, WorkerEnd::Absent, Some("c2")).await,
        record_outcome(pool, &epoch, attempt.id, ExecutionOutcome::Completed).await,
    ];
    for result in conflicts {
        assert!(matches!(result, Err(BrokerError::Conflict)), "{result:?}");
    }
}

#[tokio::test]
async fn a_container_found_after_none_was_recorded_is_a_conflict() {
    let ctx = Ctx::new().await;
    let epoch = ctx.register().await;
    let attempt = ctx.at(&epoch, LaunchProgress::CreateRequested).await;
    let pool = &ctx.env.broker;
    record_worker_end(pool, &epoch, attempt.id, WorkerEnd::Absent, None)
        .await
        .expect("worker end");
    let found = record_worker_end(pool, &epoch, attempt.id, WorkerEnd::Absent, Some("c1")).await;
    assert!(matches!(found, Err(BrokerError::Conflict)), "{found:?}");
}

#[tokio::test]
async fn a_lost_commit_is_indeterminate_and_the_retry_is_not_new() {
    let ctx = Ctx::new().await;
    let epoch = ctx.register().await;
    let attempt = ctx.at(&epoch, LaunchProgress::LaunchAuthorized).await;
    let losing =
        commit_acknowledgement_losing_pool(&ctx.env, neoraptor_db::roles::BROKER, Phases::start())
            .await;
    let lost = request_create(&losing, &epoch, attempt.id).await;
    assert!(
        matches!(
            lost,
            Err(BrokerError::Storage(StorageError::Indeterminate(_)))
        ),
        "{lost:?}"
    );
    // `Already`: this process may not create, because it cannot know who did.
    let retry = request_create(&ctx.env.broker, &epoch, attempt.id).await;
    assert_eq!(retry.expect("retry"), Recorded::Already);
}

/// Every step from every state, through the commands.
#[tokio::test]
async fn a_command_out_of_order_is_refused() {
    use LaunchProgress as P;
    let ctx = Ctx::new().await;
    let epoch = ctx.register().await;
    let pool = &ctx.env.broker;
    for progress in [
        P::Reserved,
        P::Claimed,
        P::LaunchAuthorized,
        P::CreateRequested,
    ] {
        let id = ctx.at(&epoch, progress).await.id;
        let mut results = Vec::new();
        if progress != P::LaunchAuthorized && progress != P::CreateRequested {
            results.push(request_create(pool, &epoch, id).await);
            results.push(record_launch_failed(pool, &epoch, id).await);
        }
        if progress != P::CreateRequested {
            results.push(record_created(pool, &epoch, id, "c1").await);
            let found = record_worker_end(pool, &epoch, id, WorkerEnd::Stopped, Some("c1")).await;
            results.push(found);
        }
        if progress == P::Reserved {
            results.push(authorize_launch(pool, &epoch, id, SystemTime::now).await);
            results.push(record_worker_end(pool, &epoch, id, WorkerEnd::Absent, None).await);
        }
        results.push(request_start(pool, &epoch, id).await);
        results.push(record_started(pool, &epoch, id).await);
        for result in results {
            assert!(
                matches!(result, Err(BrokerError::OutOfOrder(at)) if at == progress),
                "{progress:?}: {result:?}"
            );
        }
        for early in [
            record_outcome(pool, &epoch, id, ExecutionOutcome::Unknown).await,
            confirm_cleanup(pool, &epoch, id).await,
        ] {
            assert!(
                matches!(early, Err(BrokerError::WorkerNotEnded)),
                "{early:?}"
            );
        }
    }
    let missing = claim_attempt(pool, &epoch, Uuid::now_v7()).await;
    assert!(matches!(missing, Err(BrokerError::NotFound)), "{missing:?}");
}

/// Every pair of steps, through plain SQL, with every event present.
#[tokio::test]
async fn the_database_allows_only_the_documented_steps() {
    use LaunchProgress as P;
    const ALLOWED: [(P, P); 9] = [
        (P::Claimed, P::LaunchAuthorized),
        (P::LaunchAuthorized, P::CreateRequested),
        (P::LaunchAuthorized, P::LaunchFailed),
        (P::CreateRequested, P::ContainerCreated),
        (P::CreateRequested, P::LaunchFailed),
        (P::ContainerCreated, P::StartRequested),
        (P::ContainerCreated, P::LaunchFailed),
        (P::StartRequested, P::WorkerStarted),
        (P::StartRequested, P::LaunchFailed),
    ];
    let ctx = Ctx::new().await;
    let epoch = ctx.register().await;
    for from in P::ALL.iter().filter(|p| **p != P::LaunchFailed) {
        let attempt = ctx.at(&epoch, *from).await;
        let recorded = ctx.history(attempt).await;
        for to in P::ALL.iter().filter(|to| *to != from) {
            let mut tx = begin_as(&ctx.env, &epoch).await;
            for kind in [
                "execution_claimed",
                "launch_authorized",
                "worker_created",
                "worker_started",
                "launch_failed",
            ] {
                if recorded.iter().any(|r| r == kind) {
                    continue;
                }
                next_event(&mut *tx, attempt.run_id, kind, "broker", attempt.id, "{}").await;
            }
            let changed = sqlx::query(
                "UPDATE neoraptor.execution_claims \
                 SET launch_progress = $2::neoraptor.launch_progress, \
                     broker_instance_id = coalesce(broker_instance_id, \
                       (SELECT id FROM neoraptor.broker_instances ORDER BY epoch DESC LIMIT 1)), \
                     container_id = CASE WHEN $2 = 'container_created' THEN $1::text \
                                    ELSE container_id END \
                 WHERE attempt_id = $1",
            )
            .bind(attempt.id)
            .bind(to.label())
            .execute(&mut *tx)
            .await;
            tx.rollback().await.expect("rollback");
            if ALLOWED.contains(&(*from, *to)) || (*from, *to) == (P::Reserved, P::Claimed) {
                changed.unwrap_or_else(|e| panic!("{from:?} to {to:?}: {e}"));
            } else {
                let err = changed.expect_err("refused");
                assert_eq!(sqlstate(&err), REFUSED, "{from:?} to {to:?}: {err}");
            }
        }
    }
}

#[tokio::test]
async fn a_step_without_its_event_is_refused() {
    let ctx = Ctx::new().await;
    let epoch = ctx.register().await;
    use LaunchProgress as P;
    for (from, change) in [
        (
            P::Reserved,
            "launch_progress = 'claimed', broker_instance_id = \
             (SELECT id FROM neoraptor.broker_instances ORDER BY epoch DESC LIMIT 1)",
        ),
        (P::Claimed, "launch_progress = 'launch_authorized'"),
        (
            P::CreateRequested,
            "launch_progress = 'container_created', container_id = 'other'",
        ),
        (P::StartRequested, "launch_progress = 'worker_started'"),
        (P::StartRequested, "launch_progress = 'launch_failed'"),
    ] {
        let attempt = ctx.at(&epoch, from).await;
        let err = ctx.change(&epoch, attempt, change).await.unwrap_err();
        assert_eq!(sqlstate(&err), REFUSED, "{change}: {err}");
        assert!(err.to_string().contains("lacks its"), "{change}: {err}");
    }
}

#[tokio::test]
async fn what_a_claim_recorded_cannot_change() {
    let ctx = Ctx::new().await;
    let epoch = ctx.register().await;
    let attempt = ctx.at(&epoch, LaunchProgress::ContainerCreated).await;
    let refused = async |change: &'static str| {
        let err = ctx.change(&epoch, attempt, change).await.unwrap_err();
        assert_eq!(sqlstate(&err), REFUSED, "{change}: {err}");
    };
    refused("worker_identity = attempt_id").await;
    refused("reserved_at = reserved_at - interval '1 hour'").await;
    refused("container_id = 'c2'").await;
    refused("container_id = NULL").await;
    refused("broker_instance_id = NULL").await;
    refused("broker_instance_id = (SELECT id FROM neoraptor.broker_instances WHERE epoch = 1)")
        .await;

    let err = ctx
        .change(&epoch, attempt, "cleanup_confirmed_at = now()")
        .await
        .unwrap_err();
    assert_eq!(sqlstate(&err), CHECK_VIOLATION, "{err}");
    let pool = &ctx.env.broker;
    record_worker_end(pool, &epoch, attempt.id, WorkerEnd::Absent, None)
        .await
        .expect("worker end");
    refused("worker_end = 'stopped'").await;
    refused("worker_end = NULL").await;
    refused("launch_progress = 'start_requested'").await;
    confirm_cleanup(pool, &epoch, attempt.id)
        .await
        .expect("cleanup");
    refused("cleanup_confirmed_at = NULL").await;
    refused("cleanup_confirmed_at = now() + interval '1 hour'").await;
    let failed = record_launch_failed(pool, &epoch, attempt.id).await;
    assert!(
        matches!(failed, Err(BrokerError::WorkerEnded)),
        "{failed:?}"
    );
    // Its event is also missing, so the message tells which rule refused.
    let err = ctx
        .change(&epoch, attempt, "launch_progress = 'launch_failed'")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("cannot change"), "{err}");
}

#[tokio::test]
async fn a_container_is_recorded_only_once_creation_was_requested() {
    let ctx = Ctx::new().await;
    let epoch = ctx.register().await;
    let early = ctx.at(&epoch, LaunchProgress::LaunchAuthorized).await;
    let err = ctx
        .change(&epoch, early, "container_id = 'c1'")
        .await
        .unwrap_err();
    assert_eq!(sqlstate(&err), CHECK_VIOLATION, "{err}");
}

#[tokio::test]
async fn a_later_broker_finishes_a_launch_but_cannot_continue_it() {
    let ctx = Ctx::new().await;
    let old = ctx.register().await;
    let attempt = ctx.at(&old, LaunchProgress::CreateRequested).await;
    let new = ctx.register().await;
    let pool = &ctx.env.broker;

    for result in [
        claim_attempt(pool, &new, attempt.id).await,
        request_create(pool, &new, attempt.id).await,
        record_created(pool, &new, attempt.id, "c1").await,
        request_start(pool, &new, attempt.id).await,
        record_launch_failed(pool, &new, attempt.id).await,
    ] {
        assert!(matches!(result, Err(BrokerError::NotOwner)), "{result:?}");
    }
    let mut tx = begin_as(&ctx.env, &new).await;
    next_event(
        &mut *tx,
        attempt.run_id,
        "launch_failed",
        "broker",
        attempt.id,
        "{}",
    )
    .await;
    let err = sqlx::query(
        "UPDATE neoraptor.execution_claims SET launch_progress = 'launch_failed' \
         WHERE attempt_id = $1",
    )
    .bind(attempt.id)
    .execute(&mut *tx)
    .await
    .unwrap_err();
    assert_eq!(sqlstate(&err), REFUSED, "{err}");
    drop(tx);

    record_worker_end(pool, &new, attempt.id, WorkerEnd::Stopped, Some("c1"))
        .await
        .expect("worker end");
    let claims = unfinished_claims(pool, &new).await.expect("list");
    assert_eq!(claims[0].container_id.as_deref(), Some("c1"));
    let outcome = ExecutionOutcome::NotStarted(NotStartedReason::LaunchFailed);
    record_outcome(pool, &new, attempt.id, outcome)
        .await
        .expect("outcome");
    confirm_cleanup(pool, &new, attempt.id)
        .await
        .expect("cleanup");
}

#[tokio::test]
async fn nothing_is_created_or_started_after_cancellation() {
    use LaunchProgress as P;
    let ctx = Ctx::new().await;
    let epoch = ctx.register().await;
    let pool = &ctx.env.broker;
    let uncreated = ctx.at(&epoch, P::LaunchAuthorized).await;
    ctx.cancel(uncreated).await;
    let create = request_create(pool, &epoch, uncreated.id).await;
    assert!(matches!(create, Err(BrokerError::Cancelled)), "{create:?}");
    let unstarted = ctx.at(&epoch, P::ContainerCreated).await;
    ctx.cancel(unstarted).await;
    let start = request_start(pool, &epoch, unstarted.id).await;
    assert!(matches!(start, Err(BrokerError::Cancelled)), "{start:?}");

    // What already happened is still recorded.
    let started = ctx.at(&epoch, P::StartRequested).await;
    ctx.cancel(started).await;
    record_started(pool, &epoch, started.id)
        .await
        .expect("started");
}

#[tokio::test]
async fn nothing_is_created_or_started_after_the_worker_is_gone() {
    use LaunchProgress as P;
    let ctx = Ctx::new().await;
    let epoch = ctx.register().await;
    let pool = &ctx.env.broker;
    let uncreated = ctx.at(&epoch, P::LaunchAuthorized).await;
    let unstarted = ctx.at(&epoch, P::ContainerCreated).await;
    for attempt in [uncreated, unstarted] {
        record_worker_end(pool, &epoch, attempt.id, WorkerEnd::Absent, None)
            .await
            .expect("worker end");
    }
    let create = request_create(pool, &epoch, uncreated.id).await;
    assert!(
        matches!(create, Err(BrokerError::WorkerEnded)),
        "{create:?}"
    );
    let start = request_start(pool, &epoch, unstarted.id).await;
    assert!(matches!(start, Err(BrokerError::WorkerEnded)), "{start:?}");
    record_launch_failed(pool, &epoch, unstarted.id)
        .await
        .expect("the launch failed");
}

#[tokio::test]
async fn an_attempt_that_never_launched_has_no_worker_stop() {
    let ctx = Ctx::new().await;
    let epoch = ctx.register().await;
    let attempt = ctx.at(&epoch, LaunchProgress::Claimed).await;
    record_worker_end(&ctx.env.broker, &epoch, attempt.id, WorkerEnd::Absent, None)
        .await
        .expect("worker end");
    assert_eq!(ctx.history(attempt).await, ["execution_claimed"]);
}

#[tokio::test]
async fn an_outcome_must_agree_with_the_launch() {
    use ExecutionOutcome as O;
    use LaunchProgress as P;
    use NotStartedReason as R;
    let ctx = Ctx::new().await;
    let epoch = ctx.register().await;
    let pool = &ctx.env.broker;
    let ended = async |progress, cancelled, denied, failed| {
        let attempt = ctx.at(&epoch, progress).await;
        if cancelled {
            ctx.cancel(attempt).await;
        }
        if denied {
            let mut tx = begin_as(&ctx.env, &epoch).await;
            let Attempt { run_id, id } = attempt;
            let reason = r#"{"reason":"policy_expired"}"#;
            next_event(&mut *tx, run_id, "launch_denied", "broker", id, reason).await;
            tx.commit().await.expect("commit");
        }
        if failed {
            record_launch_failed(pool, &epoch, attempt.id)
                .await
                .expect("launch failed");
        }
        record_worker_end(pool, &epoch, attempt.id, WorkerEnd::Absent, None)
            .await
            .expect("worker end");
        attempt.id
    };
    let [failed, denied, cancelled] = [R::LaunchFailed, R::Denied, R::Cancelled].map(O::NotStarted);

    // progress, cancelled, denied, failed: refused outcomes, then the recorded one.
    let cases = [
        (
            ended(P::ContainerCreated, false, false, false).await,
            vec![O::Completed, O::Interrupted, O::Unknown, denied, cancelled],
            failed,
        ),
        (
            ended(P::Claimed, true, false, false).await,
            vec![O::Unknown, denied],
            cancelled,
        ),
        (
            ended(P::Claimed, false, true, false).await,
            vec![O::Unknown, cancelled, failed],
            denied,
        ),
        (
            ended(P::StartRequested, true, false, false).await,
            vec![failed, cancelled],
            O::Unknown,
        ),
        (
            ended(P::WorkerStarted, true, false, false).await,
            vec![failed, cancelled],
            O::Interrupted,
        ),
        (
            ended(P::StartRequested, false, false, true).await,
            vec![O::Completed, O::Unknown],
            failed,
        ),
    ];
    for (id, refused, recorded) in cases {
        for outcome in refused {
            let result = record_outcome(pool, &epoch, id, outcome).await;
            assert!(
                matches!(result, Err(BrokerError::OutcomeUnsupported)),
                "{outcome:?}: {result:?}"
            );
        }
        let result = record_outcome(pool, &epoch, id, recorded).await;
        assert_eq!(result.expect("record"), Recorded::Now, "{recorded:?}");
        let again = record_outcome(pool, &epoch, id, recorded).await;
        assert_eq!(again.expect("repeat"), Recorded::Already, "{recorded:?}");
    }
}

#[tokio::test]
async fn labels_match_the_database() {
    let ctx = Ctx::new().await;
    for (name, labels) in [
        (
            "launch_progress",
            LaunchProgress::ALL
                .iter()
                .map(|p| p.label())
                .collect::<Vec<_>>(),
        ),
        (
            "worker_end",
            WorkerEnd::ALL.iter().map(|e| e.label()).collect(),
        ),
    ] {
        let stored: Vec<String> = sqlx::query_scalar(
            "SELECT enumlabel::text FROM pg_enum \
             WHERE enumtypid = ('neoraptor.' || $1)::regtype ORDER BY enumsortorder",
        )
        .bind(name)
        .fetch_all(&ctx.env.migrator)
        .await
        .expect("labels");
        assert_eq!(stored, labels, "{name}");
    }
}

/// A broker that crashed before it confirmed the cleanup may already have recorded the
/// outcome. The next one must leave it alone.
#[tokio::test]
async fn an_unfinished_claim_says_whether_its_outcome_is_recorded() {
    let ctx = Ctx::new().await;
    let epoch = ctx.register().await;
    let attempt = ctx.at(&epoch, LaunchProgress::WorkerStarted).await;
    let pool = &ctx.env.broker;
    let id = container(attempt.id);
    record_worker_end(pool, &epoch, attempt.id, WorkerEnd::Stopped, Some(&id))
        .await
        .expect("worker end");

    let claims = unfinished_claims(pool, &epoch).await.expect("list");
    assert!(!claims[0].outcome_recorded);

    record_outcome(pool, &epoch, attempt.id, ExecutionOutcome::Completed)
        .await
        .expect("outcome");
    let claims = unfinished_claims(pool, &epoch).await.expect("list");
    assert!(claims[0].outcome_recorded);
}

/// The owner's epoch is on the container's label, so a later broker can compare it.
#[tokio::test]
async fn an_unfinished_claim_says_which_epoch_owns_it() {
    let ctx = Ctx::new().await;
    let owner = ctx.register().await;
    ctx.at(&owner, LaunchProgress::Claimed).await;
    let later = ctx.register().await;

    let claims = unfinished_claims(&ctx.env.broker, &later)
        .await
        .expect("list");
    assert_eq!(claims[0].owner_epoch, owner.number());
}

/// The limits are the approval's, not the policy's or the configuration's.
#[tokio::test]
async fn a_reserved_attempt_is_next() {
    let ctx = Ctx::new().await;
    let run_id = seed_run(&ctx.env, ctx.operator_id, ctx.tenant.0, ctx.tenant.1).await;
    let approved = [
        ("execution_runtime_ms", Some(7_000)),
        ("worker_memory_bytes", Some(1_000_001)),
        ("worker_processes", Some(3)),
        ("writable_temp_bytes", Some(0)),
    ];
    let id = seed_attempt_chain_with(&ctx.env, run_id, ctx.operator_id, &approved)
        .await
        .attempt_id;
    reserve_claim(&ctx.env, id).await;
    ctx.occupy_slot(Attempt { run_id, id }).await;
    sqlx::query(
        "UPDATE neoraptor.execution_config_revisions \
         SET worker_image_digest = 'sha256:' || repeat('a', 64), \
             fixture_image_digest = 'sha256:' || repeat('b', 64)",
    )
    .execute(&ctx.env.migrator)
    .await
    .expect("name two images");
    let (worker_identity, ends_us): (Uuid, i64) = sqlx::query_as(
        "SELECT c.worker_identity, (extract(epoch FROM p.valid_until) * 1000000)::bigint \
         FROM neoraptor.execution_claims c, neoraptor.scope_policies p",
    )
    .fetch_one(&ctx.env.broker)
    .await
    .expect("stored values");

    let next: PendingAttempt = next_attempt(&ctx.env.broker)
        .await
        .expect("read")
        .expect("an attempt");
    let digest = |digit: &str| ImageDigest::try_new(format!("sha256:{}", digit.repeat(64)));
    assert_eq!(next.attempt_id, id);
    assert_eq!(next.worker_identity, worker_identity);
    assert_eq!(Ok(next.worker_image), digest("a"));
    assert_eq!(Ok(next.fixture_image), digest("b"));
    assert_eq!(
        Ok(next.endpoint),
        FixtureEndpoint::try_new(Ipv4Addr::new(10, 0, 0, 5), 8080)
    );
    assert_eq!(next.limits.execution_runtime(), Duration::from_secs(7));
    assert_eq!(next.limits.worker_memory_bytes(), 1_000_001);
    assert_eq!(next.limits.worker_cpu_cores(), 1);
    assert_eq!(next.limits.worker_processes(), 3);
    assert_eq!(next.limits.writable_temp_bytes(), 0);
    let ends = Duration::from_micros(u64::try_from(ends_us).expect("after 1970"));
    assert_eq!(next.policy_ends, UNIX_EPOCH + ends);
}

#[tokio::test]
async fn an_empty_slot_has_no_next_attempt() {
    let ctx = Ctx::new().await;
    ctx.reserved().await;
    let next = next_attempt(&ctx.env.broker).await.expect("read");
    assert!(next.is_none(), "{next:?}");
}

#[tokio::test]
async fn a_claimed_attempt_is_not_next() {
    let ctx = Ctx::new().await;
    let epoch = ctx.register().await;
    let attempt = ctx.reserved().await;
    ctx.occupy_slot(attempt).await;
    ctx.launch(&epoch, attempt, LaunchProgress::Claimed).await;
    let next = next_attempt(&ctx.env.broker).await.expect("read");
    assert!(next.is_none(), "{next:?}");
}
