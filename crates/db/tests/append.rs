//! Gate A: per-run event append and its lock.

mod common;

use common::{
    Phases, TestEnv, commit_acknowledgement_losing_control_pool, hold_lock, overlapping,
    seed_deployment_identity, seed_operator, seed_run, sqlstate, start_env,
};
use neoraptor_db::events::{AppendError, NewEvent, append_events};
use uuid::Uuid;

/// A run at revision 1, which holds `run_created`.
async fn seeded() -> (TestEnv, Uuid, Uuid) {
    let env = start_env().await;
    let operator_id = seed_operator(&env).await;
    let (tenant_id, engagement_id) = seed_deployment_identity(&env).await;
    let run_id = seed_run(&env, operator_id, tenant_id, engagement_id).await;
    (env, operator_id, run_id)
}

fn event(operator_id: Uuid) -> NewEvent {
    NewEvent {
        id: Uuid::now_v7(),
        kind: "cancellation_requested".into(),
        schema_version: 1,
        actor: "operator".into(),
        actor_operator_id: Some(operator_id),
        actor_reference: "test".into(),
        request_id: None,
        policy_revision_id: None,
        attempt_id: None,
        payload: r#"{"a":1,"b":2}"#.into(),
    }
}

async fn event_count(env: &TestEnv, run_id: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM neoraptor.run_events WHERE run_id = $1")
        .bind(run_id)
        .fetch_one(&env.control)
        .await
        .expect("count events")
}

#[tokio::test]
async fn appends_take_consecutive_sequences() {
    let (env, op, run) = seeded().await;
    let first = append_events(&env.control, run, 1, &[event(op)])
        .await
        .unwrap();
    let rest = append_events(&env.control, run, 2, &[event(op), event(op)])
        .await
        .unwrap();
    assert_eq!(first.sequences, [2]);
    assert_eq!(rest.sequences, [3, 4]);
}

#[tokio::test]
async fn every_application_role_can_append() {
    let (env, op, run) = seeded().await;
    // Each role records a kind it owns (docs/domain-model.md#event-ownership).
    let as_role = |actor: &str, kind: &str| NewEvent {
        kind: kind.into(),
        actor: actor.into(),
        actor_operator_id: None,
        ..event(op)
    };
    append_events(
        &env.control,
        run,
        1,
        &[as_role("control_service", "start_busy")],
    )
    .await
    .unwrap();
    append_events(
        &env.broker,
        run,
        2,
        &[as_role("broker", "execution_claimed")],
    )
    .await
    .unwrap();
    append_events(
        &env.ingestion,
        run,
        3,
        &[as_role("worker_report", "observation_recorded")],
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_lost_commit_acknowledgement_is_indeterminate_and_a_retry_returns_the_original_result() {
    let t = Phases::start();
    let (env, op, run) = seeded().await;
    t.mark("environment seeded");
    let original = event(op);
    let lossy = commit_acknowledgement_losing_control_pool(&env, t).await;
    t.mark("lossy pool built");
    let err = append_events(&lossy, run, 1, std::slice::from_ref(&original))
        .await
        .unwrap_err();
    t.mark(format!(
        "lossy append returned {err:?} (pool size {}, idle {})",
        lossy.size(),
        lossy.num_idle()
    ));
    assert!(
        matches!(err, AppendError::Indeterminate(_)),
        "lossy append: {err:?}"
    );
    let retry = append_events(&env.control, run, 1, &[original])
        .await
        .expect("retry with identical events");
    t.mark("retry returned");
    assert_eq!(retry.sequences, [2]);
    assert_eq!(event_count(&env, run).await, 2);
}

#[tokio::test]
async fn a_stale_expected_revision_appends_nothing() {
    let (env, op, run) = seeded().await;
    append_events(&env.control, run, 1, &[event(op)])
        .await
        .unwrap();
    let err = append_events(&env.control, run, 1, &[event(op)])
        .await
        .unwrap_err();
    assert!(
        matches!(err, AppendError::StaleExpectedRevision { current: 2 }),
        "{err}"
    );
    assert_eq!(event_count(&env, run).await, 2);
}

#[tokio::test]
async fn an_identical_retry_returns_the_original_result() {
    let (env, op, run) = seeded().await;
    let original = event(op);
    let first = append_events(&env.control, run, 1, std::slice::from_ref(&original))
        .await
        .unwrap();
    let retry = NewEvent {
        payload: r#"{ "b": 2, "a": 1 }"#.into(),
        ..original
    };
    let second = append_events(&env.control, run, 1, &[retry]).await.unwrap();
    assert_eq!(first, second);
    assert_eq!(event_count(&env, run).await, 2);
}

#[tokio::test]
async fn reusing_an_event_id_with_different_content_conflicts() {
    let (env, op, run) = seeded().await;
    let original = event(op);
    append_events(&env.control, run, 1, std::slice::from_ref(&original))
        .await
        .unwrap();
    let changed = NewEvent {
        payload: "{}".into(),
        ..original
    };
    let err = append_events(&env.control, run, 2, &[changed])
        .await
        .unwrap_err();
    assert!(
        matches!(err, AppendError::EventUuidContentMismatch { .. }),
        "{err}"
    );
}

#[tokio::test]
async fn a_failing_event_rolls_back_the_whole_batch() {
    let (env, op, run) = seeded().await;
    let bad = NewEvent {
        actor: "broker".into(),
        ..event(op)
    };
    let err = append_events(&env.control, run, 1, &[event(op), bad])
        .await
        .unwrap_err();
    assert!(matches!(err, AppendError::Database(_)), "{err}");
    assert_eq!(event_count(&env, run).await, 1);
}

#[tokio::test]
async fn appending_to_an_unknown_run_is_rejected() {
    let (env, op, _run) = seeded().await;
    let err = append_events(&env.control, Uuid::now_v7(), 0, &[event(op)])
        .await
        .unwrap_err();
    assert!(matches!(err, AppendError::UnknownRun), "{err}");
}

#[tokio::test]
async fn concurrent_appends_serialize_on_the_run() {
    let (env, op, run) = seeded().await;
    let one = [event(op)];
    let two = [event(op)];
    let hold = hold_lock(&env, 7, Some(run)).await;
    let (a, b) = overlapping(
        &env,
        hold,
        append_events(&env.control, run, 1, &one),
        append_events(&env.control, run, 1, &two),
    )
    .await;
    let loser = match (a, b) {
        (Ok(_), Err(e)) | (Err(e), Ok(_)) => e,
        other => panic!("exactly one append must win, got {other:?}"),
    };
    assert!(
        matches!(loser, AppendError::StaleExpectedRevision { current: 2 }),
        "{loser}"
    );
}

/// A row lock needs UPDATE, which no role holds on `runs`: the reason the
/// per-run lock is advisory.
#[tokio::test]
async fn no_application_role_can_row_lock_a_run() {
    let (env, _op, run) = seeded().await;
    for pool in [&env.control, &env.broker, &env.ingestion] {
        let err = sqlx::query("SELECT 1 FROM neoraptor.runs WHERE id = $1 FOR UPDATE")
            .bind(run)
            .execute(pool)
            .await
            .expect_err("row lock must be denied");
        assert_eq!(sqlstate(&err), "42501");
    }
}

/// A batch is atomic, so a retry that is only partly stored is not a retry.
#[tokio::test]
async fn a_batch_mixing_stored_and_new_events_conflicts() {
    let (env, op, run) = seeded().await;
    let stored = event(op);
    append_events(&env.control, run, 1, std::slice::from_ref(&stored))
        .await
        .unwrap();
    let stored_id = stored.id;
    let err = append_events(&env.control, run, 2, &[stored, event(op)])
        .await
        .unwrap_err();
    assert!(
        matches!(err, AppendError::EventUuidContentMismatch { event_id } if event_id == stored_id),
        "{err}"
    );
    assert_eq!(event_count(&env, run).await, 2);
}
