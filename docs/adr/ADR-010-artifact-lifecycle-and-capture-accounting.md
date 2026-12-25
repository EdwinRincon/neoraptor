# ADR-010: Artifact Lifecycle and Capture Accounting

**Status:** Accepted

## Context

The M1 protocol defines bounded artifact capture, but reservation sizing and
the response to exhausted run capture capacity need an explicit rule. Recovery
also needs a fail-closed response when accounting counters cannot be reconciled
with staging and finalized artifacts.

## Decision

For each new capture, reserve the most that the approved artifact limit, the approved
run limit, and the remaining run capture budget all allow. The reservation is the effective artifact
capture limit. If no run budget remains, reject admission with an explicit
`capture_budget_exhausted` result before creating an attempt, reserving the
execution slot, dispatching a worker, or creating an artifact or observation.
Do not represent this admission failure as a capture reason or execution
outcome.

An artifact exists exactly when response headers arrived. If the budget runs out after
admission, the capture opens a zero-byte artifact. The status and headers are then kept,
and the rule has no exceptions that recovery or a reader must know about.

The database, not the writer, counts the retained bytes, computes the digest, and
refuses to commit a finalized artifact without matching events and observation. A bug
in ingestion can then not record evidence that disagrees with its stored bytes.

When recovery detects a mismatch between run accounting and artifact evidence,
reconcile only from independently verified artifact/chunk state and append an
actor-attributed reconciliation fact. Until consistency is established, do not
create reservations, expose unverifiable staging, release the execution slot,
or re-enable dispatch. Preserve accepted history and finalized artifact data.
Recovery never deletes: verified staging is finalized as incomplete, because partial
evidence is still useful and finalizing it stops any late writer. Event replay and projection rebuild cannot create
artifacts, change accounting, authorize execution, or launch workers.

The mechanics are in the
[M1 protocol](../m1-protocol.md#artifact-staging-and-bounded-storage).

## Consequences

- Per-run retained plus reserved bytes remain within the configured capture
  budget, including during concurrent capture and recovery.
- A stream may be complete when it ends exactly at its effective cap; observed
  excess is not retained and makes the observation incomplete.
- Exhausted capacity is rejected before an attempt exists, preserving the
  distinction between admission failure, unavailable/incomplete observation,
  and unknown execution outcome.
- The database does not compare a run's counters with all of its artifacts on each write,
  which would get slower as the run grows. Recovery compares them.
- Each chunk is its own transaction, about 640 for a 10 MiB artifact. Measure before
  batching them.
- An unresolved accounting discrepancy blocks capture and dispatch rather
  than guessing or silently rewriting accepted facts. The way out is
  [closing the run's capture](ADR-023-event-ownership-and-scoped-reconciliation.md#closing-a-runs-capture).

## References

- [ADR-005: Bounded Artifact Capture and Output Limits](ADR-005-output-size-caps.md)
  — accepted bounded-capture limits.
- [ADR-011: Admission Idempotency and Retry](ADR-011-admission-idempotency-and-retry.md)
  — how the budget rejection survives retries.
