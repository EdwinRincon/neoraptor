# ADR-011: Admission Idempotency and Retry

**Status:** Accepted

## Context

Each start key needs one durable result that the caller can see again after a
retry or restart. [ADR-010](ADR-010-artifact-lifecycle-and-capture-accounting.md)
requires an exhausted capture budget to be rejected before an attempt exists, but
left open how that rejection survives retries and how it differs from `busy`.

## Decision

- Store `accepted`, `busy`, and `rejected` results in one `start_idempotency`
  record scoped to the operator and operation.
- Authenticate and validate the request before looking up the key. Compare the
  run and request identifiers; a stored request never changes, so they stand for its
  content ([ADR-028](ADR-028-data-formats.md#schema-changes)).
- `rejected` has two codes. `run_not_eligible` means the run is not `Created` or
  already has an attempt, and is checked before the slot.
  `capture_budget_exhausted` is defensive in M1 and kept for a future
  multi-attempt design. Neither creates an attempt, reservation, or event.
- `Busy` takes precedence over an exhausted budget and appends `start_busy`.
- `Accepted` is durable admission, not permission to execute.

Evaluation order, arbitration, and recovery are in the
[M1 protocol](../m1-protocol.md#admission-and-start-idempotency). How a policy
denial is recorded is decided in
[ADR-024](ADR-024-recorded-authorization-decisions.md).

## Consequences

- The same key and request always return the original result; any mismatch fails
  closed.
- Retrying a busy or rejected key cannot turn it into future work.
- The result, attempt, and intent commit together. Dispatch stays outside the
  transaction.
- Each new key on a busy deployment stores a row. The API limits start requests to 10
  per minute per operator (starting value), which bounds that growth.
- A start is not delivered exactly once. The broker's execution claim is what prevents
  a second launch.

## References

- [ADR-003: Fail-Closed Authorization and Execution Enforcement](ADR-003-fail-closed-governance.md)
- [ADR-009: Concurrent Per-Run Event Append](ADR-009-concurrent-per-run-event-append.md)
