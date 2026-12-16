# Testing Strategy

## Purpose

This page defines the verification required before each M1 gate. Canonical behavior is in the [M1 protocol](./m1-protocol.md), [domain model](./domain-model.md), [security design](./security.md), and ADRs. Verified test evidence and gate status are recorded only in [STATUS](./plan/STATUS.md).

## Test levels

1. **Domain/unit/property:** validation, binding, state, limits, and outcome/evidence invariants without storage or worker side effects.
2. **Storage/crash integration:** transaction ordering, concurrency, ambiguous acknowledgements, restart, and replay.
3. **Controlled worker/network:** only after its readiness gate, against the approved local fixture on the intended isolated deployment.
4. **End-to-end acceptance:** authenticated operator workflow across all preceding gates.

## Gate A required coverage (domain and storage)

- Fixture-key validation (UTF-8 byte limits, ASCII syntax, both constructors) and exact, case-sensitive binding.
- Rejection of unsupported schema version, request method, and request path.
- Approval, policy, and configuration binding to exact request and revision identities.
- Resource-limit ceilings.
- Run lifecycle derivation; replay derives the same state.
- Admission eligibility, `Busy`, `run_not_eligible`, and capture-budget precedence; a `Busy` start leaves the run `Created` and admissible later under a new key.
- A start is admitted only for a `Created` run with no attempt; one attempt per run.
- An unknown or inactive operator is refused at admission, including on a key retry; a deactivation and an admission are strictly ordered.
- Run abort predicate and operator actor requirement; cancellation recorded only by permitted actors.
- Idempotency-key reuse: the same normalized request returns the original result; a changed request, different run, or different request identity conflicts; outcome nullability constraints; recovery by key after lost acknowledgements and restart; concurrent first use commits one result.
- Concurrent event append, stale-revision rejection, UUID retry only with identical content (JSONB-equivalent lexical representations compare as equal), multi-event rollback under one revision check, and lock order.
- Concurrent starts for one run create one attempt; abort is serialized against outcome append and slot release.
- Replay with no authorization, execution, slot, accounting, artifact, or idempotency side effects.
- Ownership integrity: tenant or engagement mismatch fails closed.
- Capture accounting: accounting row created with `run_created`; reservation at the minimum of artifact cap and remaining run budget; concurrent accounting; release exactly once on completion, failure, abandonment, and recovery; zero budget records `Incomplete(cap_exceeded)` with no artifact or execution outcome; late events after a terminal state are kept without changing the lifecycle.
- Reconciliation from verified artifacts; unresolved accounting keeps capture, dispatch, and the slot disabled; cleanup is attributed.
- Artifact staging: exact-cap completion is distinguished from observed excess; interrupted staging is recovered only after its owner stops; corrupt or unverifiable staging is rejected; finalization and event linkage are atomic.
- Observation independence: attempt outcome, observation, and finding remain separate; an HTTP status is not a finding; zero-byte, unavailable, and incomplete observations remain distinct.
- Slot row maps to free, occupied, and recovery-disabled; the slot is not released while a worker may run.
- Persistence failure blocks new work; restart recovery; storage low space stops admission; bounded queue overload and send timeout return explicit results.
- Bounded shutdown with worker cleanup attempted.
- Service connection identity: every service connection asserts `current_user = session_user`; no role ever reaches the database through a transaction-pooling mode (or any other mechanism) that can detach a statement from its authenticating role.
- Per-service role privileges: no role holds `UPDATE` or `DELETE` on an append-only table (`run_events`, `scope_policies`, `probe_requests`, `approvals`, `policy_revocations`, `fixture_config_revisions`, `execution_config_revisions`, `start_idempotency`, `broker_instances`, `attempt_observations`, `artifact_event_links`, `artifact_cleanup_log`).
- Actor-kind binding: a `run_events` insert asserting an `actor_kind` outside the connecting role's permitted set is rejected.
- Finalized-row immutability: an update or delete against a finalized `evidence_artifacts` row, or an insert or delete against a finalized artifact's `artifact_chunks` rows, is rejected regardless of role, including a chunk insert that races finalization; finalization is rejected unless the chunk bytes equal the retained bytes.
- Cleanup auditing: a bounded cleanup `DELETE` against `evidence_artifacts` or `artifact_chunks` commits only together with its paired `artifact_cleanup_log` row in the same transaction; a `DELETE` attempted without that insert is rolled back entirely; a failure forced between the two statements rolls back both, leaving neither committed.
- Test infrastructure: run storage/crash-integration tests against a disposable PostgreSQL instance, with migrations applied by the migration role and the test connecting as the actual application role, never as a superuser or the migration role; recreate the database between test files.
- Privilege-denial exactness: a denied `UPDATE` or `DELETE` is asserted by its exact error (`SQLSTATE 42501` for a plain privilege denial, or the specific trigger-raised error for a trigger-enforced rule), not merely that the statement failed.
- Positive control: every privilege-denial test has a matching positive-control test showing the same statement succeeds under the role the privilege table actually grants it to.

## Gate B required coverage (broker and network)

- Broker restricted to authorized fixed operations; ownership and claim transitions.
- Final authorization and revocation ordering; stale approval, request, policy, or configuration fails closed before launch.
- Worker ownership, cancellation, stop, and reconciliation; owned workers are recovered before dispatch is re-enabled; an ambiguous start is not blindly repeated.
- Cancellation has a separate bounded path and is not reported as successful when it fails.
- Network enforcement, fixture egress boundary, and representative negative reachability.
- Worker-to-ingestion trust boundary: the worker holds no database, broker-socket, or host access.

## Gate C required coverage (controlled fixture execution)

- Controlled fixture execution reaches only the approved fixture.
- Bounded capture and cleanup against real output, including exact-cap and excess behavior.
- Shutdown and recovery within configured bounds.
- Authentication: missing, invalid, and expired credentials cannot access protected API, artifact, or event-stream data.
- Evidence completeness status and inert rendering of untrusted artifacts.
- Row scoping under table-wide grants: a correctly-authenticated statement that targets the right table but a different run's or attempt's row affects zero rows.

## Gate D required coverage (authenticated acceptance)

- Authenticated end-to-end workflow.
- Authorization, execution, evidence, recovery, and user-visible results.
- Stream expiry and authenticated stream closure with bounded cursor recovery; bounded synchronization.
- Restrictive content security policy on pages that hold the bearer credential.

## Test principles

- Prefer deterministic clocks and synchronization over timing sleeps.
- A proposed test is not implementation or passing evidence.
- A test demonstrates only the conditions it exercises.
- Do not treat completed planned checks as vulnerability-discovery coverage.
