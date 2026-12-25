# ADR-009: Concurrent Per-Run Event Append

**Status:** Accepted

## Context

Uniqueness constraints on the event UUID and on `(run_id, event_sequence)` stop
corrupt history, but do not tell a caller what to do after a conflict or a lost
commit acknowledgement. Appends need a defined order and a safe retry.

## Decision

1. **Serialize per run** with a transaction-scoped advisory lock keyed by run ID.
   A row lock on `runs` is unavailable, because no application role holds
   `UPDATE` on it. `READ COMMITTED` is sufficient only because every append takes
   this lock before reading the revision.
2. **Expected revision.** The caller supplies the revision it read. A mismatch
   returns `StaleExpectedRevision` without appending.
3. **Stable identity.** The caller of an append generates the event UUID; a command
   with its own retry key generates them internally and relies on that key. An accepted UUID is
   resolved before the revision check: identical content returns the original
   result; different content is a permanent `EventUuidContentMismatch`. Payloads
   are compared as JSONB, so formatting and key order do not matter.
4. **Ambiguous commit.** Return `Indeterminate`. The caller retries with the same
   UUID and identical content, rereading the revision if it is stale.

An append retry never triggers a target-facing action. The full contract is in
the [M1 protocol](../m1-protocol.md#per-run-event-append).

## Consequences

- One run has one event order, and a caller with a stale revision gets an explicit
  conflict instead of a silent rebase.
- A lost acknowledgement is resolved without a duplicate while the caller still holds
  the event. If the caller crashes, recovery reads the run's history and continues
  from what was committed; it does not need the lost content.
- Delivery is not exactly-once. It does not have to be: a repeated append returns the
  original result, and no append triggers target-facing work.

## References

- [ADR-001: Event Sourcing](ADR-001-event-sourcing.md)
- [ADR-008: Fixture Keys, Request Equality, and Outcome Mapping](ADR-008-m1-fixture-keys-request-equality-and-outcome-mapping.md)
