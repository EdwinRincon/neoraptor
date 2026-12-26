//! Gate A: capturing, finalizing, and observing one attempt's evidence
//! (docs/m1-protocol.md#artifact-staging-and-bounded-storage).

mod common;

use common::{
    Phases, SEEDED_CAPTURE_LIMIT, TestEnv, commit_acknowledgement_losing_pool, hold_lock,
    overlapping, seed_attempt_chain_with, seed_deployment_identity, seed_operator, seed_run,
    start_env,
};
use neoraptor::domain::CaptureReasonCode;
use neoraptor_db::StorageError;
use neoraptor_db::evidence::{
    AppendBytes, BeginCapture, CaptureError, Completeness, FinalizeCapture, Finalized,
    MAX_APPEND_BYTES, MAX_CHUNK_BYTES, Unavailable, append_bytes, begin_capture, finalize_capture,
    record_unavailable,
};
use uuid::Uuid;

const EMPTY_DIGEST: &str =
    "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
const ABC_DIGEST: &str = "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
const CUT_OFF: Completeness = Completeness::Incomplete(CaptureReasonCode::WorkerTerminated);

struct Ctx {
    env: TestEnv,
    operator_id: Uuid,
    tenant: (Uuid, Uuid),
}

/// An attempt, and the artifact ID its capture uses.
#[derive(Clone, Copy)]
struct Attempt {
    run_id: Uuid,
    attempt_id: Uuid,
    artifact_id: Uuid,
}

impl Attempt {
    fn begin(&self) -> BeginCapture<'static> {
        BeginCapture {
            run_id: self.run_id,
            attempt_id: self.attempt_id,
            artifact_id: self.artifact_id,
            http_status: 200,
            content_type: Some("text/plain"),
            content_length: None,
        }
    }

    fn body<'a>(&self, first_chunk: u32, bytes: &'a [u8]) -> AppendBytes<'a> {
        AppendBytes {
            run_id: self.run_id,
            artifact_id: self.artifact_id,
            first_chunk,
            bytes,
        }
    }

    fn finalize(&self, completeness: Completeness) -> FinalizeCapture {
        FinalizeCapture {
            run_id: self.run_id,
            artifact_id: self.artifact_id,
            completeness,
        }
    }

    fn unavailable(&self, reason: CaptureReasonCode) -> Unavailable {
        Unavailable {
            run_id: self.run_id,
            attempt_id: self.attempt_id,
            reason,
        }
    }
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

    async fn unlaunched(&self, approved: &[(&str, Option<i64>)]) -> Attempt {
        let run_id = seed_run(&self.env, self.operator_id, self.tenant.0, self.tenant.1).await;
        let chain = seed_attempt_chain_with(&self.env, run_id, self.operator_id, approved).await;
        Attempt {
            run_id,
            attempt_id: chain.attempt_id,
            artifact_id: Uuid::now_v7(),
        }
    }

    /// `approved` overrides the approval's limits. The run's own limit is
    /// [`SEEDED_CAPTURE_LIMIT`].
    async fn launched_with(&self, approved: &[(&str, Option<i64>)]) -> Attempt {
        let a = self.unlaunched(approved).await;
        sqlx::query(
            "INSERT INTO neoraptor.run_events \
             (id, run_id, event_sequence, schema_version, kind, actor, actor_reference, \
              attempt_id, payload, recorded_at) \
             VALUES ($1, $2, 2, 1, 'launch_authorized', 'broker', 'test', $3, '{}'::jsonb, now())",
        )
        .bind(Uuid::now_v7())
        .bind(a.run_id)
        .bind(a.attempt_id)
        .execute(&self.env.broker)
        .await
        .expect("record launch_authorized");
        a
    }

    async fn launched(&self) -> Attempt {
        self.launched_with(&[]).await
    }

    /// An open capture that can hold `limit` bytes.
    async fn open(&self, limit: i64) -> Attempt {
        let a = self
            .launched_with(&[("artifact_capture_bytes", Some(limit))])
            .await;
        self.begin(&a.begin()).await.expect("begin");
        a
    }

    /// An open capture that can hold [`MAX_APPEND_BYTES`].
    async fn open_large(&self) -> Attempt {
        let limit = i64::try_from(MAX_APPEND_BYTES).unwrap();
        let a = self
            .launched_with(&[
                ("artifact_capture_bytes", Some(limit)),
                ("run_capture_bytes", Some(limit)),
            ])
            .await;
        sqlx::query(
            "UPDATE neoraptor.run_capture_accounting SET capture_limit = $2 WHERE run_id = $1",
        )
        .bind(a.run_id)
        .bind(limit)
        .execute(&self.env.migrator)
        .await
        .expect("raise the run's limit");
        self.begin(&a.begin()).await.expect("begin");
        a
    }

    async fn begin(&self, request: &BeginCapture<'_>) -> Result<u64, CaptureError> {
        begin_capture(&self.env.ingestion, request).await
    }

    async fn append(&self, request: &AppendBytes<'_>) -> Result<u32, CaptureError> {
        append_bytes(&self.env.ingestion, request).await
    }

    async fn finalize(&self, request: &FinalizeCapture) -> Result<Finalized, CaptureError> {
        finalize_capture(&self.env.ingestion, request).await
    }

    async fn unavailable(&self, request: &Unavailable) -> Result<(), CaptureError> {
        record_unavailable(&self.env.ingestion, request).await
    }

    /// (reserved, retained) bytes of the run.
    async fn counters(&self, a: Attempt) -> (i64, i64) {
        sqlx::query_as(
            "SELECT reserved_bytes, retained_bytes FROM neoraptor.run_capture_accounting \
             WHERE run_id = $1",
        )
        .bind(a.run_id)
        .fetch_one(&self.env.control)
        .await
        .expect("read counters")
    }

    async fn chunks(&self, a: Attempt) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM neoraptor.artifact_chunks WHERE artifact_id = $1")
            .bind(a.artifact_id)
            .fetch_one(&self.env.control)
            .await
            .expect("count chunks")
    }

    /// Kinds recorded after `launch_authorized`, in order.
    async fn events(&self, a: Attempt) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT kind::text FROM neoraptor.run_events \
             WHERE run_id = $1 AND event_sequence > 2 ORDER BY event_sequence",
        )
        .bind(a.run_id)
        .fetch_all(&self.env.control)
        .await
        .expect("read events")
    }

    /// The attempt's (availability, reason, artifact).
    async fn observation(&self, a: Attempt) -> Option<(String, Option<String>, Option<Uuid>)> {
        sqlx::query_as(
            "SELECT availability::text, reason_code::text, artifact_id \
             FROM neoraptor.attempt_observations WHERE attempt_id = $1",
        )
        .bind(a.attempt_id)
        .fetch_optional(&self.env.control)
        .await
        .expect("read observation")
    }

    async fn close(&self, a: Attempt) {
        sqlx::query(
            "INSERT INTO neoraptor.run_events \
             (id, run_id, event_sequence, schema_version, kind, actor, actor_operator_id, \
              actor_reference, payload, recorded_at) \
             SELECT $1, $2, max(event_sequence) + 1, 1, 'capture_closed_unverified', 'operator', \
                    $3, 'test', '{}'::jsonb, now() \
             FROM neoraptor.run_events WHERE run_id = $2",
        )
        .bind(Uuid::now_v7())
        .bind(a.run_id)
        .bind(self.operator_id)
        .execute(&self.env.control)
        .await
        .expect("close the run's capture");
    }
}

#[tokio::test]
async fn begin_reserves_the_smallest_limit() {
    let ctx = Ctx::new().await;
    for (approved, expected) in [
        (("artifact_capture_bytes", Some(30)), 30),
        (("run_capture_bytes", Some(40)), 40),
        (("run_capture_bytes", Some(1_000)), SEEDED_CAPTURE_LIMIT),
    ] {
        let a = ctx.launched_with(&[approved]).await;
        let limit = ctx.begin(&a.begin()).await.expect("begin");
        assert_eq!(i64::try_from(limit).unwrap(), expected);
        assert_eq!(ctx.counters(a).await, (expected, 0));
    }
}

#[tokio::test]
async fn an_exhausted_budget_still_keeps_the_response_status() {
    let ctx = Ctx::new().await;
    let a = ctx.launched().await;
    sqlx::query(
        "UPDATE neoraptor.run_capture_accounting SET retained_bytes = capture_limit \
         WHERE run_id = $1",
    )
    .bind(a.run_id)
    .execute(&ctx.env.migrator)
    .await
    .expect("exhaust the budget");
    assert_eq!(ctx.begin(&a.begin()).await.expect("begin"), 0);
    let err = ctx.append(&a.body(0, b"a")).await.unwrap_err();
    assert!(
        matches!(err, CaptureError::LimitExceeded { remaining: 0 }),
        "{err}"
    );
    ctx.finalize(&a.finalize(Completeness::Incomplete(CaptureReasonCode::CapExceeded)))
        .await
        .expect("finalize");
    assert_eq!(ctx.counters(a).await, (0, SEEDED_CAPTURE_LIMIT));
    assert_eq!(
        ctx.observation(a).await,
        Some((
            "incomplete".into(),
            Some("cap_exceeded".into()),
            Some(a.artifact_id)
        ))
    );
    assert_eq!(
        ctx.events(a).await,
        ["artifact_finalized", "observation_recorded"],
        "no outcome is recorded"
    );
}

#[tokio::test]
async fn an_unlaunched_attempt_is_refused() {
    let ctx = Ctx::new().await;
    let a = ctx.unlaunched(&[]).await;
    let err = ctx.begin(&a.begin()).await.unwrap_err();
    assert!(matches!(err, CaptureError::NotLaunched), "{err}");
    assert_eq!(ctx.counters(a).await, (0, 0));
}

#[tokio::test]
async fn an_attempt_of_another_run_is_not_found() {
    let ctx = Ctx::new().await;
    let a = ctx.launched().await;
    let other = ctx.launched().await;
    let mixed = BeginCapture {
        run_id: other.run_id,
        ..a.begin()
    };
    let err = ctx.begin(&mixed).await.unwrap_err();
    assert!(matches!(err, CaptureError::NotFound), "{err}");
}

#[tokio::test]
async fn unusable_response_metadata_is_refused() {
    let ctx = Ctx::new().await;
    let a = ctx.launched().await;
    let long = "a".repeat(256);
    for request in [
        BeginCapture {
            http_status: 99,
            ..a.begin()
        },
        BeginCapture {
            http_status: 600,
            ..a.begin()
        },
        BeginCapture {
            content_type: Some(""),
            ..a.begin()
        },
        BeginCapture {
            content_type: Some(&long),
            ..a.begin()
        },
        BeginCapture {
            content_type: Some("text/\0plain"),
            ..a.begin()
        },
        BeginCapture {
            content_length: Some(u64::MAX),
            ..a.begin()
        },
    ] {
        let err = ctx.begin(&request).await.unwrap_err();
        assert!(matches!(err, CaptureError::InvalidMetadata), "{request:?}");
    }
    let without_type = BeginCapture {
        content_type: None,
        ..a.begin()
    };
    ctx.begin(&without_type)
        .await
        .expect("a response may declare no content type");
}

#[tokio::test]
async fn an_identical_begin_returns_the_same_limit() {
    let ctx = Ctx::new().await;
    let a = ctx.open(30).await;
    assert_eq!(ctx.begin(&a.begin()).await.expect("retry"), 30);
    assert_eq!(ctx.counters(a).await, (30, 0));
    let changed = BeginCapture {
        http_status: 404,
        ..a.begin()
    };
    let err = ctx.begin(&changed).await.unwrap_err();
    assert!(matches!(err, CaptureError::Conflict), "{err}");
}

#[tokio::test]
async fn a_second_artifact_for_an_attempt_conflicts() {
    let ctx = Ctx::new().await;
    let a = ctx.open(30).await;
    let second = BeginCapture {
        artifact_id: Uuid::now_v7(),
        ..a.begin()
    };
    let err = ctx.begin(&second).await.unwrap_err();
    assert!(matches!(err, CaptureError::Conflict), "{err}");
    assert_eq!(ctx.counters(a).await, (30, 0));
}

#[tokio::test]
async fn a_chunk_past_the_limit_is_refused_and_not_stored() {
    let ctx = Ctx::new().await;
    let a = ctx.open(5).await;
    ctx.append(&a.body(0, b"abc")).await.expect("append");
    let err = ctx.append(&a.body(1, b"def")).await.unwrap_err();
    assert!(
        matches!(err, CaptureError::LimitExceeded { remaining: 2 }),
        "{err}"
    );
    assert_eq!(ctx.chunks(a).await, 1);
}

#[tokio::test]
async fn a_capture_ending_exactly_at_the_limit_can_be_complete() {
    let ctx = Ctx::new().await;
    let a = ctx.open(5).await;
    ctx.append(&a.body(0, b"abc")).await.expect("append");
    ctx.append(&a.body(1, b"de")).await.expect("append");
    let finalized = ctx
        .finalize(&a.finalize(Completeness::Complete))
        .await
        .expect("finalize");
    assert_eq!(finalized.retained_bytes, 5);
}

#[tokio::test]
async fn a_gap_is_refused() {
    let ctx = Ctx::new().await;
    let a = ctx.open(30).await;
    let err = ctx.append(&a.body(1, b"a")).await.unwrap_err();
    assert!(
        matches!(err, CaptureError::ChunkOutOfOrder { expected: 0 }),
        "{err}"
    );
    ctx.append(&a.body(0, b"a")).await.expect("first chunk");
    let err = ctx.append(&a.body(2, b"c")).await.unwrap_err();
    assert!(
        matches!(err, CaptureError::ChunkOutOfOrder { expected: 1 }),
        "{err}"
    );
}

#[tokio::test]
async fn a_chunk_retry_is_safe_only_with_the_same_bytes() {
    let ctx = Ctx::new().await;
    let a = ctx.open(3).await;
    ctx.append(&a.body(0, b"abc")).await.expect("append");
    ctx.append(&a.body(0, b"abc"))
        .await
        .expect("identical retry");
    assert_eq!(ctx.chunks(a).await, 1);
    let err = ctx.append(&a.body(0, b"abd")).await.unwrap_err();
    assert!(matches!(err, CaptureError::Conflict), "{err}");
}

#[tokio::test]
async fn an_empty_or_oversized_append_is_refused() {
    let ctx = Ctx::new().await;
    let a = ctx.open(30).await;
    for bytes in [vec![], vec![0; MAX_APPEND_BYTES + 1]] {
        let err = ctx.append(&a.body(0, &bytes)).await.unwrap_err();
        assert!(matches!(err, CaptureError::InvalidLength), "{err}");
    }
}

/// More than two chunks, and the last one shorter.
fn long_body() -> Vec<u8> {
    (0..=250).cycle().take(2 * MAX_CHUNK_BYTES + 5).collect()
}

#[tokio::test]
async fn a_long_append_is_stored_as_consecutive_chunks() {
    let ctx = Ctx::new().await;
    let a = ctx.open_large().await;
    let body = long_body();
    assert_eq!(ctx.append(&a.body(0, b"abc")).await.expect("first"), 1);
    assert_eq!(ctx.append(&a.body(1, &body)).await.expect("second"), 4);

    let (numbers, stored): (Vec<i32>, Vec<u8>) = sqlx::query_as(
        "SELECT array_agg(chunk_number ORDER BY chunk_number), \
                string_agg(chunk_bytes, ''::bytea ORDER BY chunk_number) \
         FROM neoraptor.artifact_chunks WHERE artifact_id = $1",
    )
    .bind(a.artifact_id)
    .fetch_one(&ctx.env.control)
    .await
    .expect("read chunks");
    assert_eq!(numbers, [0, 1, 2, 3]);
    assert!(stored == [b"abc", body.as_slice()].concat());
}

#[tokio::test]
async fn a_long_append_is_retried_whole() {
    let ctx = Ctx::new().await;
    let a = ctx.open_large().await;
    let body = long_body();
    for _ in 0..2 {
        assert_eq!(ctx.append(&a.body(0, &body)).await.expect("append"), 3);
    }
    assert_eq!(ctx.chunks(a).await, 3);

    let mut changed = body.clone();
    changed[2 * MAX_CHUNK_BYTES] ^= 1;
    let longer = [body.as_slice(), &[0; MAX_CHUNK_BYTES]].concat();
    for (first_chunk, bytes) in [(0, &changed), (0, &longer), (1, &body)] {
        let err = ctx.append(&a.body(first_chunk, bytes)).await.unwrap_err();
        assert!(matches!(err, CaptureError::Conflict), "{err}");
    }
    assert_eq!(ctx.chunks(a).await, 3);
}

#[tokio::test]
async fn an_append_past_the_limit_stores_none_of_its_chunks() {
    let ctx = Ctx::new().await;
    let a = ctx.open_large().await;
    let body = vec![0; MAX_APPEND_BYTES];
    ctx.append(&a.body(0, &body[..MAX_CHUNK_BYTES]))
        .await
        .expect("first");
    let err = ctx.append(&a.body(1, &body)).await.unwrap_err();
    let left = (MAX_APPEND_BYTES - MAX_CHUNK_BYTES) as u64;
    assert!(
        matches!(err, CaptureError::LimitExceeded { remaining } if remaining == left),
        "{err}"
    );
    assert_eq!(ctx.chunks(a).await, 1);
}

#[tokio::test]
async fn finalizing_records_artifact_event_link_and_observation() {
    let ctx = Ctx::new().await;
    let a = ctx.open(30).await;
    ctx.append(&a.body(0, b"ab")).await.expect("append");
    ctx.append(&a.body(1, b"c")).await.expect("append");
    let finalized = ctx
        .finalize(&a.finalize(Completeness::Complete))
        .await
        .expect("finalize");
    assert_eq!(finalized.retained_bytes, 3);
    assert_eq!(finalized.digest, ABC_DIGEST);
    assert_eq!(
        ctx.events(a).await,
        ["artifact_finalized", "observation_recorded"]
    );
    assert_eq!(
        ctx.observation(a).await,
        Some(("complete".into(), None, Some(a.artifact_id)))
    );
    let linked: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM neoraptor.artifact_event_links WHERE artifact_id = $1)",
    )
    .bind(a.artifact_id)
    .fetch_one(&ctx.env.control)
    .await
    .expect("read link");
    assert!(linked);
}

#[tokio::test]
async fn a_complete_empty_body_has_the_empty_digest() {
    let ctx = Ctx::new().await;
    let a = ctx.open(30).await;
    let finalized = ctx
        .finalize(&a.finalize(Completeness::Complete))
        .await
        .expect("finalize");
    assert_eq!(finalized.retained_bytes, 0);
    assert_eq!(finalized.digest, EMPTY_DIGEST);
}

#[tokio::test]
async fn an_incomplete_empty_body_keeps_its_status() {
    let ctx = Ctx::new().await;
    let a = ctx.open(30).await;
    ctx.finalize(&a.finalize(CUT_OFF)).await.expect("finalize");
    assert_eq!(
        ctx.observation(a).await,
        Some((
            "incomplete".into(),
            Some("worker_terminated".into()),
            Some(a.artifact_id)
        ))
    );
    let status: i32 =
        sqlx::query_scalar("SELECT http_status FROM neoraptor.evidence_artifacts WHERE id = $1")
            .bind(a.artifact_id)
            .fetch_one(&ctx.env.control)
            .await
            .expect("read status");
    assert_eq!(status, 200);
}

#[tokio::test]
async fn a_complete_capture_with_the_wrong_length_is_refused() {
    let ctx = Ctx::new().await;
    let a = ctx.launched().await;
    let declared = BeginCapture {
        content_length: Some(4),
        ..a.begin()
    };
    ctx.begin(&declared).await.expect("begin");
    ctx.append(&a.body(0, b"abc")).await.expect("append");
    let err = ctx
        .finalize(&a.finalize(Completeness::Complete))
        .await
        .unwrap_err();
    assert!(matches!(err, CaptureError::LengthMismatch), "{err}");
    ctx.finalize(&a.finalize(CUT_OFF))
        .await
        .expect("it can still be kept as incomplete");
}

#[tokio::test]
async fn finalizing_releases_the_reservation_once() {
    let ctx = Ctx::new().await;
    let a = ctx.open(30).await;
    ctx.append(&a.body(0, b"abc")).await.expect("append");
    let request = a.finalize(Completeness::Complete);
    let first = ctx.finalize(&request).await.expect("finalize");
    assert_eq!(ctx.counters(a).await, (0, 3));
    assert_eq!(ctx.finalize(&request).await.expect("retry"), first);
    assert_eq!(ctx.counters(a).await, (0, 3));
    assert_eq!(ctx.events(a).await.len(), 2);

    let err = ctx.finalize(&a.finalize(CUT_OFF)).await.unwrap_err();
    assert!(matches!(err, CaptureError::Conflict), "{err}");
    let err = ctx.append(&a.body(1, b"d")).await.unwrap_err();
    assert!(matches!(err, CaptureError::AlreadyFinalized), "{err}");
}

#[tokio::test]
async fn a_lost_commit_is_indeterminate_and_a_retry_returns_the_result() {
    let ctx = Ctx::new().await;
    let a = ctx.open(30).await;
    let request = a.finalize(Completeness::Complete);
    let lossy = commit_acknowledgement_losing_pool(
        &ctx.env,
        neoraptor_db::roles::INGESTION,
        Phases::start(),
    )
    .await;
    let err = finalize_capture(&lossy, &request).await.unwrap_err();
    assert!(
        matches!(err, CaptureError::Storage(StorageError::Indeterminate(_))),
        "{err:?}"
    );
    let finalized = ctx.finalize(&request).await.expect("retry");
    assert_eq!(finalized.digest, EMPTY_DIGEST);
    assert_eq!(ctx.events(a).await.len(), 2);
}

#[tokio::test]
async fn an_unavailable_observation_changes_no_counter() {
    let ctx = Ctx::new().await;
    let a = ctx.launched().await;
    let request = a.unavailable(CaptureReasonCode::SourceUnavailable);
    ctx.unavailable(&request).await.expect("record");
    ctx.unavailable(&request).await.expect("identical retry");
    assert_eq!(ctx.events(a).await, ["observation_recorded"]);
    assert_eq!(
        ctx.observation(a).await,
        Some((
            "unavailable".into(),
            Some("source_unavailable".into()),
            None
        ))
    );
    assert_eq!(ctx.counters(a).await, (0, 0));

    let changed = a.unavailable(CaptureReasonCode::SourceError);
    let err = ctx.unavailable(&changed).await.unwrap_err();
    assert!(matches!(err, CaptureError::Conflict), "{err}");
    let err = ctx.begin(&a.begin()).await.unwrap_err();
    assert!(matches!(err, CaptureError::Conflict), "{err}");
}

#[tokio::test]
async fn an_open_artifact_must_be_finalized_instead() {
    let ctx = Ctx::new().await;
    let a = ctx.open(30).await;
    let err = ctx
        .unavailable(&a.unavailable(CaptureReasonCode::SourceError))
        .await
        .unwrap_err();
    assert!(matches!(err, CaptureError::ArtifactExists), "{err}");
    assert_eq!(ctx.observation(a).await, None);
}

#[tokio::test]
async fn a_closed_run_accepts_only_an_unavailable_observation() {
    let ctx = Ctx::new().await;
    let unopened = ctx.launched().await;
    ctx.close(unopened).await;
    let err = ctx.begin(&unopened.begin()).await.unwrap_err();
    assert!(matches!(err, CaptureError::CaptureClosed), "{err}");

    let a = ctx.open(30).await;
    ctx.close(a).await;
    let err = ctx.append(&a.body(0, b"a")).await.unwrap_err();
    assert!(matches!(err, CaptureError::CaptureClosed), "{err}");
    let err = ctx.finalize(&a.finalize(CUT_OFF)).await.unwrap_err();
    assert!(matches!(err, CaptureError::CaptureClosed), "{err}");
    ctx.unavailable(&a.unavailable(CaptureReasonCode::IntegrityFailure))
        .await
        .expect("record");
    assert_eq!(ctx.counters(a).await, (30, 0));
}

#[tokio::test]
async fn concurrent_finalizations_give_one_result() {
    let ctx = Ctx::new().await;
    let a = ctx.open(30).await;
    ctx.append(&a.body(0, b"abc")).await.expect("append");
    let request = a.finalize(Completeness::Complete);
    let hold = hold_lock(&ctx.env, 5, Some(a.run_id)).await;
    let (first, second) = overlapping(
        &ctx.env,
        hold,
        ctx.finalize(&request),
        ctx.finalize(&request),
    )
    .await;
    assert_eq!(first.expect("first"), second.expect("second"));
    assert_eq!(ctx.counters(a).await, (0, 3));
    assert_eq!(ctx.events(a).await.len(), 2);
}

#[tokio::test]
async fn a_chunk_racing_finalization_is_refused_or_included() {
    let ctx = Ctx::new().await;
    let a = ctx.open(30).await;
    let chunk = a.body(0, b"abc");
    let request = a.finalize(CUT_OFF);
    let hold = hold_lock(&ctx.env, 5, Some(a.run_id)).await;
    let (appended, finalized) =
        overlapping(&ctx.env, hold, ctx.append(&chunk), ctx.finalize(&request)).await;
    let finalized = finalized.expect("finalize");
    match appended {
        Ok(_) => assert_eq!(finalized.retained_bytes, 3),
        Err(CaptureError::AlreadyFinalized) => assert_eq!(finalized.retained_bytes, 0),
        Err(e) => panic!("unexpected {e}"),
    }
    assert_eq!(ctx.chunks(a).await > 0, finalized.retained_bytes > 0);
}
