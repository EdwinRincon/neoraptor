//! Gate B: the broker's final permission check. It decides once, from what is current
//! when it holds its locks (docs/m1-protocol.md#launch-authorization).

mod common;

use common::{
    Phases, SEEDED_HOST, TestEnv, begin_as, commit_acknowledgement_losing_pool, hold_lock,
    next_event, reserve_claim, seed_attempt_chain, seed_deployment_identity, seed_operator,
    seed_run, sqlstate, start_env, until_waiting,
};
use neoraptor::domain::{ExecutionOutcome, NotStartedReason};
use neoraptor_db::StorageError;
use neoraptor_db::broker::{
    BrokerEpoch, BrokerError, LaunchProgress, Recorded, RegisterBroker, WorkerEnd,
    authorize_launch, cancellation_requested, claim_attempt, record_outcome, record_worker_end,
    register_broker, request_create, unfinished_claims,
};
use neoraptor_db::stop::{RevocationReason, RevokePolicy, Stopped, revoke_policy};
use std::pin::pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

const RUN_AUTHORIZATION: i32 = 3;
const RUN_APPEND: i32 = 7;
const UNIQUE_VIOLATION: &str = "23505";
const CHECK_VIOLATION: &str = "23514";
const DENIED: ExecutionOutcome = ExecutionOutcome::NotStarted(NotStartedReason::Denied);

struct Ctx {
    env: TestEnv,
    tenant: (Uuid, Uuid),
    epoch: BrokerEpoch,
}

/// A claimed attempt with an operator of its own.
#[derive(Clone, Copy)]
struct Attempt {
    run_id: Uuid,
    id: Uuid,
    operator_id: Uuid,
    policy_id: Uuid,
}

impl Ctx {
    async fn new() -> Self {
        let env = start_env().await;
        let tenant = seed_deployment_identity(&env).await;
        let epoch = register(&env).await;
        Self { env, tenant, epoch }
    }

    async fn reserved(&self) -> Attempt {
        let operator_id = seed_operator(&self.env).await;
        let run_id = seed_run(&self.env, operator_id, self.tenant.0, self.tenant.1).await;
        let id = seed_attempt_chain(&self.env, run_id, operator_id)
            .await
            .attempt_id;
        reserve_claim(&self.env, id).await;
        let policy_id =
            sqlx::query_scalar("SELECT id FROM neoraptor.scope_policies WHERE run_id = $1")
                .bind(run_id)
                .fetch_one(&self.env.control)
                .await
                .expect("policy");
        Attempt {
            run_id,
            id,
            operator_id,
            policy_id,
        }
    }

    async fn claimed(&self) -> Attempt {
        let attempt = self.reserved().await;
        claim_attempt(&self.env.broker, &self.epoch, attempt.id)
            .await
            .expect("claim");
        attempt
    }

    async fn authorize(&self, attempt: Attempt) -> Result<Recorded, BrokerError> {
        authorize_launch(&self.env.broker, &self.epoch, attempt.id, SystemTime::now).await
    }

    async fn revoke(&self, attempt: Attempt) -> Stopped {
        let request = RevokePolicy {
            run_id: attempt.run_id,
            policy_revision_id: attempt.policy_id,
            operator_id: attempt.operator_id,
            reason: RevocationReason::OperatorRequested,
        };
        revoke_policy(&self.env.control, &request)
            .await
            .expect("revoke")
    }

    /// Changes stored state that no service role can change. `$1` is `id`.
    async fn change(&self, sql: &'static str, id: Uuid) {
        let changed = sqlx::query(sql)
            .bind(id)
            .execute(&self.env.migrator)
            .await
            .expect("change");
        assert_eq!(changed.rows_affected(), 1, "{sql}");
    }

    /// The attempt's events after its claim: kind, policy, reason, and evaluation time.
    async fn decisions(
        &self,
        attempt: Attempt,
    ) -> Vec<(String, Option<Uuid>, Option<String>, Option<i64>)> {
        sqlx::query_as(
            "SELECT kind::text, policy_revision_id, payload ->> 'reason', \
                    (payload ->> 'evaluated_at_unix_us')::bigint \
             FROM neoraptor.run_events WHERE attempt_id = $1 AND kind <> 'execution_claimed' \
             ORDER BY event_sequence",
        )
        .bind(attempt.id)
        .fetch_all(&self.env.broker)
        .await
        .expect("decisions")
    }

    async fn assert_denied(&self, attempt: Attempt, reason: &str) {
        let recorded = self.decisions(attempt).await;
        assert_eq!(recorded.len(), 1, "{recorded:?}");
        let (kind, policy_id, stored, evaluated_at) = &recorded[0];
        assert_eq!(kind, "launch_denied");
        assert_eq!(*policy_id, Some(attempt.policy_id));
        assert_eq!(stored.as_deref(), Some(reason));
        assert!(evaluated_at.is_some());
    }
}

impl Ctx {
    /// When the attempt was admitted, in microseconds since 1970.
    async fn admitted_us(&self, attempt: Attempt) -> u64 {
        let micros: i64 = sqlx::query_scalar(
            "SELECT (extract(epoch FROM created_at) * 1000000)::bigint \
             FROM neoraptor.execution_attempts WHERE id = $1",
        )
        .bind(attempt.id)
        .fetch_one(&self.env.broker)
        .await
        .expect("admission time");
        u64::try_from(micros).expect("a time after 1970")
    }
}

async fn register(env: &TestEnv) -> BrokerEpoch {
    let request = RegisterBroker {
        deployment_id: Uuid::now_v7(),
        host_identity: SEEDED_HOST,
    };
    register_broker(&env.broker, &request)
        .await
        .expect("register")
}

const DEACTIVATE: &str = "UPDATE neoraptor.operators SET active = false WHERE id = $1";

#[tokio::test]
async fn a_permitted_launch_is_authorized_once() {
    static NOW_US: AtomicU64 = AtomicU64::new(0);
    fn clock() -> SystemTime {
        UNIX_EPOCH + Duration::from_micros(NOW_US.load(Ordering::SeqCst))
    }
    let ctx = Ctx::new().await;
    let attempt = ctx.claimed().await;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("a time after 1970");
    let now_us = u64::try_from(now.as_micros()).expect("microseconds");
    NOW_US.store(now_us, Ordering::SeqCst);
    for expected in [Recorded::Now, Recorded::Already] {
        let result = authorize_launch(&ctx.env.broker, &ctx.epoch, attempt.id, clock).await;
        assert_eq!(result.expect("authorize"), expected);
    }
    let decision = (
        "launch_authorized".to_owned(),
        Some(attempt.policy_id),
        None,
        i64::try_from(now_us).ok(),
    );
    assert_eq!(ctx.decisions(attempt).await, [decision]);

    let create = request_create(&ctx.env.broker, &ctx.epoch, attempt.id).await;
    assert_eq!(create.expect("create"), Recorded::Now);
}

#[tokio::test]
async fn a_launch_that_is_no_longer_permitted_is_denied_and_recorded() {
    let ctx = Ctx::new().await;
    let cases = [
        ("operator_not_active", DEACTIVATE),
        (
            "policy_revoked",
            "INSERT INTO neoraptor.policy_revocations \
             (id, run_id, policy_revision_id, operator_id, reason_code, revoked_at) \
             SELECT id, run_id, id, created_by, 'operator_requested', now() \
             FROM neoraptor.scope_policies WHERE id = $1",
        ),
        (
            "policy_superseded",
            "INSERT INTO neoraptor.scope_policies \
             (id, run_id, revision, fixture_config_revision_id, execution_config_revision_id, \
              resource_limits_id, valid_from, valid_until, created_by, created_at) \
             SELECT gen_random_uuid(), run_id, revision + 1, fixture_config_revision_id, \
                    execution_config_revision_id, resource_limits_id, valid_from, valid_until, \
                    created_by, now() \
             FROM neoraptor.scope_policies WHERE id = $1",
        ),
        (
            "fixture_config_superseded",
            "INSERT INTO neoraptor.fixture_config_revisions \
             (id, revision, fixture_key, endpoint_ipv4, endpoint_port, created_by, created_at) \
             SELECT gen_random_uuid(), f.revision + 1, f.fixture_key, f.endpoint_ipv4, \
                    f.endpoint_port, f.created_by, now() \
             FROM neoraptor.fixture_config_revisions f \
             JOIN neoraptor.scope_policies p ON p.fixture_config_revision_id = f.id \
             WHERE p.id = $1",
        ),
        (
            "execution_config_superseded",
            "INSERT INTO neoraptor.execution_config_revisions \
             (id, revision, worker_image_digest, fixture_image_digest, firewall_profile, \
              resource_limits_id, created_by, created_at) \
             SELECT gen_random_uuid(), e.revision + 1, e.worker_image_digest, \
                    e.fixture_image_digest, e.firewall_profile, e.resource_limits_id, \
                    e.created_by, now() \
             FROM neoraptor.execution_config_revisions e \
             JOIN neoraptor.scope_policies p ON p.execution_config_revision_id = e.id \
             WHERE p.id = $1",
        ),
        (
            "policy_expired",
            "UPDATE neoraptor.scope_policies SET valid_until = now() WHERE id = $1",
        ),
        (
            "policy_not_yet_valid",
            "UPDATE neoraptor.scope_policies SET valid_from = now() + interval '30 minutes' \
             WHERE id = $1",
        ),
        (
            "resource_limits_exceeded",
            "UPDATE neoraptor.resource_limits l SET worker_processes = 1 \
             FROM neoraptor.scope_policies p WHERE p.resource_limits_id = l.id AND p.id = $1",
        ),
    ];
    for (reason, change) in cases {
        let attempt = ctx.claimed().await;
        let subject = if change == DEACTIVATE {
            attempt.operator_id
        } else {
            attempt.policy_id
        };
        ctx.change(change, subject).await;
        for _ in 0..2 {
            let result = ctx.authorize(attempt).await;
            assert!(
                matches!(result, Err(BrokerError::Denied)),
                "{reason}: {result:?}"
            );
        }
        ctx.assert_denied(attempt, reason).await;
    }
}

/// The decision stands: a new attempt needs a new run.
#[tokio::test]
async fn a_denial_is_final_and_ends_the_attempt_as_denied() {
    let ctx = Ctx::new().await;
    let attempt = ctx.claimed().await;
    ctx.change(DEACTIVATE, attempt.operator_id).await;
    let denied = ctx.authorize(attempt).await;
    assert!(matches!(denied, Err(BrokerError::Denied)), "{denied:?}");
    ctx.change(
        "UPDATE neoraptor.operators SET active = true WHERE id = $1",
        attempt.operator_id,
    )
    .await;
    let again = ctx.authorize(attempt).await;
    assert!(matches!(again, Err(BrokerError::Denied)), "{again:?}");
    let pool = &ctx.env.broker;
    let create = request_create(pool, &ctx.epoch, attempt.id).await;
    assert!(
        matches!(
            create,
            Err(BrokerError::OutOfOrder(LaunchProgress::Claimed))
        ),
        "{create:?}"
    );

    // A broker that starts later learns it too, and records nothing else.
    let undecided = ctx.claimed().await;
    let later = register(&ctx.env).await;
    let claims = unfinished_claims(pool, &later).await.expect("list");
    let denied = |id| claims.iter().find(|c| c.attempt_id == id).map(|c| c.denied);
    assert_eq!(denied(attempt.id), Some(true));
    assert_eq!(denied(undecided.id), Some(false));
    record_worker_end(pool, &later, attempt.id, WorkerEnd::Absent, None)
        .await
        .expect("worker end");
    let failed = ExecutionOutcome::NotStarted(NotStartedReason::LaunchFailed);
    let outcome = record_outcome(pool, &later, attempt.id, failed).await;
    assert!(
        matches!(outcome, Err(BrokerError::OutcomeUnsupported)),
        "{outcome:?}"
    );
    let outcome = record_outcome(pool, &later, attempt.id, DENIED).await;
    assert_eq!(outcome.expect("outcome"), Recorded::Now);
}

/// The clock is read after the last lock.
#[tokio::test]
async fn a_policy_that_expires_during_a_lock_wait_is_denied() {
    static OFFSET: AtomicU64 = AtomicU64::new(0);
    fn clock() -> SystemTime {
        SystemTime::now() + Duration::from_secs(OFFSET.load(Ordering::SeqCst))
    }
    let ctx = Ctx::new().await;
    for class in [RUN_AUTHORIZATION, RUN_APPEND] {
        OFFSET.store(0, Ordering::SeqCst);
        let attempt = ctx.claimed().await;
        let hold = hold_lock(&ctx.env, class, Some(attempt.run_id)).await;
        let mut check = pin!(authorize_launch(
            &ctx.env.broker,
            &ctx.epoch,
            attempt.id,
            clock
        ));
        tokio::select! {
            result = &mut check => panic!("did not wait at class {class}: {result:?}"),
            () = until_waiting(&ctx.env, 1, || false) => {}
        }
        OFFSET.store(2 * 3600, Ordering::SeqCst);
        hold.rollback().await.expect("release");
        let result = check.await;
        assert!(matches!(result, Err(BrokerError::Denied)), "{result:?}");
        ctx.assert_denied(attempt, "policy_expired").await;
    }
}

#[tokio::test]
async fn a_revocation_first_prevents_the_launch() {
    let ctx = Ctx::new().await;
    let attempt = ctx.claimed().await;
    // The revocation waits for this while it holds the run authorization lock.
    let hold = hold_lock(&ctx.env, RUN_APPEND, Some(attempt.run_id)).await;
    let mut revoke = pin!(ctx.revoke(attempt));
    tokio::select! {
        _ = &mut revoke => panic!("the revocation did not wait"),
        () = until_waiting(&ctx.env, 1, || false) => {}
    }
    let mut check = pin!(ctx.authorize(attempt));
    tokio::select! {
        result = &mut check => panic!("the check did not wait: {result:?}"),
        () = until_waiting(&ctx.env, 2, || false) => {}
    }
    hold.rollback().await.expect("release");
    let (revoked, result) = tokio::join!(revoke, check);
    assert_eq!(revoked, Stopped::Now);
    assert!(matches!(result, Err(BrokerError::Denied)), "{result:?}");
    ctx.assert_denied(attempt, "policy_revoked").await;
}

#[tokio::test]
async fn a_revocation_after_authorization_requests_cancellation() {
    let ctx = Ctx::new().await;
    let attempt = ctx.claimed().await;
    ctx.authorize(attempt).await.expect("authorize");
    ctx.revoke(attempt).await;
    let kinds: Vec<_> = ctx
        .decisions(attempt)
        .await
        .into_iter()
        .map(|d| d.0)
        .collect();
    assert_eq!(kinds, ["launch_authorized", "cancellation_requested"]);
    let create = request_create(&ctx.env.broker, &ctx.epoch, attempt.id).await;
    assert!(matches!(create, Err(BrokerError::Cancelled)), "{create:?}");
}

#[tokio::test]
async fn a_deactivation_in_progress_is_waited_for() {
    let ctx = Ctx::new().await;
    let attempt = ctx.claimed().await;
    let mut deactivation = ctx.env.migrator.begin().await.expect("begin");
    sqlx::query(DEACTIVATE)
        .bind(attempt.operator_id)
        .execute(&mut *deactivation)
        .await
        .expect("deactivate");
    let mut check = pin!(ctx.authorize(attempt));
    tokio::select! {
        result = &mut check => panic!("did not wait: {result:?}"),
        () = until_waiting(&ctx.env, 1, || false) => {}
    }
    deactivation.commit().await.expect("commit");
    let result = check.await;
    assert!(matches!(result, Err(BrokerError::Denied)), "{result:?}");
    ctx.assert_denied(attempt, "operator_not_active").await;
}

#[tokio::test]
async fn a_check_that_cannot_decide_records_nothing() {
    let ctx = Ctx::new().await;
    let pool = &ctx.env.broker;

    let missing = authorize_launch(pool, &ctx.epoch, Uuid::now_v7(), SystemTime::now).await;
    assert!(matches!(missing, Err(BrokerError::NotFound)), "{missing:?}");

    let unclaimed = ctx.reserved().await;
    let result = ctx.authorize(unclaimed).await;
    assert!(
        matches!(
            result,
            Err(BrokerError::OutOfOrder(LaunchProgress::Reserved))
        ),
        "{result:?}"
    );

    let cancelled = ctx.claimed().await;
    next_event(
        &ctx.env.control,
        cancelled.run_id,
        "cancellation_requested",
        "control_service",
        cancelled.id,
        "{}",
    )
    .await;
    let result = ctx.authorize(cancelled).await;
    assert!(matches!(result, Err(BrokerError::Cancelled)), "{result:?}");

    let ended = ctx.claimed().await;
    record_worker_end(pool, &ctx.epoch, ended.id, WorkerEnd::Absent, None)
        .await
        .expect("worker end");
    let result = ctx.authorize(ended).await;
    assert!(
        matches!(result, Err(BrokerError::WorkerEnded)),
        "{result:?}"
    );

    let owned = ctx.claimed().await;
    let later = register(&ctx.env).await;
    let result = ctx.authorize(owned).await;
    assert!(matches!(result, Err(BrokerError::Superseded)), "{result:?}");
    let result = authorize_launch(pool, &later, owned.id, SystemTime::now).await;
    assert!(matches!(result, Err(BrokerError::NotOwner)), "{result:?}");

    for attempt in [unclaimed, cancelled, ended, owned] {
        let recorded = ctx.decisions(attempt).await;
        assert!(
            recorded.iter().all(|d| d.0 == "cancellation_requested"),
            "{recorded:?}"
        );
    }
}

#[tokio::test]
async fn a_lost_commit_is_indeterminate_and_the_decision_stands() {
    let ctx = Ctx::new().await;
    let refused = ctx.claimed().await;
    ctx.change(DEACTIVATE, refused.operator_id).await;
    let permitted = ctx.claimed().await;
    for attempt in [refused, permitted] {
        let losing = commit_acknowledgement_losing_pool(
            &ctx.env,
            neoraptor_db::roles::BROKER,
            Phases::start(),
        )
        .await;
        let lost = authorize_launch(&losing, &ctx.epoch, attempt.id, SystemTime::now).await;
        assert!(
            matches!(
                lost,
                Err(BrokerError::Storage(StorageError::Indeterminate(_)))
            ),
            "{lost:?}"
        );
    }
    assert_eq!(
        ctx.authorize(permitted).await.expect("retry"),
        Recorded::Already
    );
    let retry = ctx.authorize(refused).await;
    assert!(matches!(retry, Err(BrokerError::Denied)), "{retry:?}");
    for attempt in [refused, permitted] {
        assert_eq!(ctx.decisions(attempt).await.len(), 1);
    }
}

/// Without the command: a denied attempt can never be authorized, or the reverse.
#[tokio::test]
async fn the_database_keeps_one_decision_for_each_attempt() {
    const INSERT: &str = "INSERT INTO neoraptor.run_events \
         (id, run_id, event_sequence, schema_version, kind, actor, actor_reference, \
          attempt_id, payload, recorded_at) \
         SELECT $1, $2, max(event_sequence) + 1, 1, $3::neoraptor.event_kind, 'broker', 'test', \
                $4, $5::jsonb, now() \
         FROM neoraptor.run_events WHERE run_id = $2";
    let insert = async |ctx: &Ctx, attempt: Attempt, kind: &str, payload: &str| {
        let mut tx = begin_as(&ctx.env, &ctx.epoch).await;
        sqlx::query(INSERT)
            .bind(Uuid::now_v7())
            .bind(attempt.run_id)
            .bind(kind)
            .bind(attempt.id)
            .bind(payload)
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    };
    const REASON: &str = r#"{"reason":"policy_expired"}"#;
    let ctx = Ctx::new().await;

    let authorized = ctx.claimed().await;
    ctx.authorize(authorized).await.expect("authorize");
    let denied = ctx.claimed().await;
    for payload in ["{}", r#"{"reason":"other"}"#] {
        let err = insert(&ctx, denied, "launch_denied", payload)
            .await
            .unwrap_err();
        assert_eq!(sqlstate(&err), CHECK_VIOLATION, "{payload}: {err}");
    }
    insert(&ctx, denied, "launch_denied", REASON)
        .await
        .expect("deny");
    for attempt in [authorized, denied] {
        for (kind, payload) in [("launch_authorized", "{}"), ("launch_denied", REASON)] {
            let err = insert(&ctx, attempt, kind, payload).await.unwrap_err();
            assert_eq!(sqlstate(&err), UNIQUE_VIOLATION, "{kind}: {err}");
        }
    }
}

const OLDEST_US: u64 = 30_000_000;

#[tokio::test]
async fn an_attempt_of_exactly_30_seconds_may_launch() {
    static NOW_US: AtomicU64 = AtomicU64::new(0);
    fn clock() -> SystemTime {
        UNIX_EPOCH + Duration::from_micros(NOW_US.load(Ordering::SeqCst))
    }
    let ctx = Ctx::new().await;
    let attempt = ctx.claimed().await;
    NOW_US.store(ctx.admitted_us(attempt).await + OLDEST_US, Ordering::SeqCst);
    let result = authorize_launch(&ctx.env.broker, &ctx.epoch, attempt.id, clock).await;
    assert_eq!(result.expect("authorize"), Recorded::Now);
}

#[tokio::test]
async fn an_older_attempt_is_denied_as_expired() {
    static NOW_US: AtomicU64 = AtomicU64::new(0);
    fn clock() -> SystemTime {
        UNIX_EPOCH + Duration::from_micros(NOW_US.load(Ordering::SeqCst))
    }
    let ctx = Ctx::new().await;
    let attempt = ctx.claimed().await;
    NOW_US.store(
        ctx.admitted_us(attempt).await + OLDEST_US + 1,
        Ordering::SeqCst,
    );
    let result = authorize_launch(&ctx.env.broker, &ctx.epoch, attempt.id, clock).await;
    assert!(matches!(result, Err(BrokerError::Denied)), "{result:?}");
    ctx.assert_denied(attempt, "dispatch_expired").await;
}

/// The more specific reason is recorded.
#[tokio::test]
async fn a_revoked_old_attempt_is_denied_as_revoked() {
    fn clock() -> SystemTime {
        SystemTime::now() + Duration::from_secs(60)
    }
    let ctx = Ctx::new().await;
    let attempt = ctx.claimed().await;
    // Without a cancellation, which would be refused before the check.
    ctx.change(
        "INSERT INTO neoraptor.policy_revocations \
         (id, run_id, policy_revision_id, operator_id, reason_code, revoked_at) \
         SELECT id, run_id, id, created_by, 'operator_requested', now() \
         FROM neoraptor.scope_policies WHERE id = $1",
        attempt.policy_id,
    )
    .await;
    let result = authorize_launch(&ctx.env.broker, &ctx.epoch, attempt.id, clock).await;
    assert!(matches!(result, Err(BrokerError::Denied)), "{result:?}");
    ctx.assert_denied(attempt, "policy_revoked").await;
}

#[tokio::test]
async fn a_cancellation_is_seen_after_a_revocation() {
    let ctx = Ctx::new().await;
    let attempt = ctx.claimed().await;
    ctx.authorize(attempt).await.expect("authorize");
    // Seeded second: its newer fixture revision would supersede the first approval.
    let other = ctx.claimed().await;
    let requested = async |attempt: Attempt| {
        cancellation_requested(&ctx.env.broker, attempt.id)
            .await
            .expect("read")
    };
    assert!(!requested(attempt).await);
    ctx.revoke(attempt).await;
    assert!(requested(attempt).await);
    assert!(!requested(other).await);
}
