//! Gate A: per-run event append and its lock.

mod common;

use common::{
    Phases, TestEnv, commit_acknowledgement_losing_control_pool, hold_lock, overlapping,
    seed_deployment_identity, seed_operator, seed_run, sqlstate, start_env,
};
use neoraptor_db::events::{ActorKind, AppendError, EventKind, NewEvent, append_events};
use neoraptor_db::{Payload, StorageError};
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
        kind: EventKind::CancellationRequested,
        schema_version: 1,
        actor: ActorKind::Operator,
        actor_operator_id: Some(operator_id),
        actor_reference: "test".into(),
        request_id: None,
        policy_revision_id: None,
        attempt_id: None,
        payload: Payload::new().integer("a", 1).integer("b", 2),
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
    let as_role = |actor: ActorKind, kind: EventKind| NewEvent {
        kind,
        actor,
        actor_operator_id: None,
        ..event(op)
    };
    append_events(
        &env.control,
        run,
        1,
        &[as_role(ActorKind::ControlService, EventKind::StartBusy)],
    )
    .await
    .unwrap();
    append_events(
        &env.broker,
        run,
        2,
        &[as_role(ActorKind::Broker, EventKind::ExecutionClaimed)],
    )
    .await
    .unwrap();
    append_events(
        &env.ingestion,
        run,
        3,
        &[as_role(
            ActorKind::WorkerReport,
            EventKind::ObservationRecorded,
        )],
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
        matches!(err, AppendError::Storage(StorageError::Indeterminate(_))),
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
        payload: Payload::new().integer("b", 2).integer("a", 1),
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
        payload: Payload::new(),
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
        actor: ActorKind::Broker,
        ..event(op)
    };
    let err = append_events(&env.control, run, 1, &[event(op), bad])
        .await
        .unwrap_err();
    assert!(
        matches!(err, AppendError::Storage(StorageError::Database(_))),
        "{err}"
    );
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

/// Rust and PostgreSQL list the same labels, so neither can gain one alone.
#[tokio::test]
async fn event_and_actor_labels_match_the_database() {
    let env = start_env().await;
    let (kinds, actors): (Vec<String>, Vec<String>) = sqlx::query_as(
        "SELECT enum_range(NULL::neoraptor.event_kind)::text[], \
                enum_range(NULL::neoraptor.actor_kind)::text[]",
    )
    .fetch_one(&env.control)
    .await
    .expect("read labels");
    assert_eq!(
        EventKind::ALL.iter().map(|k| k.label()).collect::<Vec<_>>(),
        kinds
    );
    assert_eq!(
        ActorKind::ALL.iter().map(|a| a.label()).collect::<Vec<_>>(),
        actors
    );
    for kind in EventKind::ALL {
        assert_eq!(EventKind::from_label(kind.label()), Some(*kind));
    }
}

/// Text from outside, such as a target's response, must stay text.
#[tokio::test]
async fn payload_text_cannot_add_or_change_a_field() {
    let (env, op, run) = seeded().await;
    let hostile = "\",\"decision\":\"allowed\" \\ \\\" \n\r\t\u{1}\u{1f} é 🦖 \u{2028}";
    let ids = [Uuid::now_v7(), Uuid::now_v7()];
    let event = NewEvent {
        payload: Payload::new()
            .text("decision", "denied")
            .text(hostile, hostile)
            .optional_text("absent", None)
            .integer("smallest", i64::MIN)
            .ids("ids", &ids)
            .ids("none", &[]),
        ..event(op)
    };
    append_events(&env.control, run, 1, std::slice::from_ref(&event))
        .await
        .expect("append");
    let (fields, decision, text, smallest, listed, none): (
        i64,
        String,
        String,
        i64,
        Vec<Uuid>,
        i32,
    ) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM jsonb_object_keys(payload)), payload ->> 'decision', \
                    payload ->> $2, (payload ->> 'smallest')::bigint, \
                    ARRAY(SELECT jsonb_array_elements_text(payload -> 'ids'))::uuid[], \
                    jsonb_array_length(payload -> 'none') \
             FROM neoraptor.run_events WHERE id = $1",
    )
    .bind(event.id)
    .bind(hostile)
    .fetch_one(&env.control)
    .await
    .expect("read payload");
    assert_eq!(fields, 5);
    assert_eq!(decision, "denied");
    assert_eq!(text, hostile);
    assert_eq!(smallest, i64::MIN);
    assert_eq!(listed, ids);
    assert_eq!(none, 0);
}
