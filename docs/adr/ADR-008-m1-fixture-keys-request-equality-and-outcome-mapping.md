# ADR-008: M1 Fixture Keys, Request Equality, and Outcome Mapping

**Status:** Accepted

**Date:** 2026-11-02

## Context

Three gaps needed one rule each. The domain accepted any non-empty UTF-8 fixture
key up to 128 bytes. The schema had `request_digest` fields whose encoding and
algorithm were never defined. The domain modelled
`NotStarted(Denied | Cancelled | LaunchFailed)`, but the schema had no
`not_started` value.

## Decision

### Fixture-key syntax

A fixture key matches `[A-Za-z0-9][A-Za-z0-9._-]{0,127}` and is case-sensitive.
No trimming, case folding, or normalization is applied. The same rule covers the
request key and the trusted configuration key, which must match exactly. An
invalid key fails structural validation, before policy evaluation or persistence.

### Request equality

Compare the complete normalized value by exact field equality: `schema_version`,
`fixture_key`, `method`, and `fixed_path`. This compares typed values, so no byte
encoding is defined, and no request digest is stored. An idempotency key compares
run and request IDs instead, because a stored request cannot change
([ADR-028](ADR-028-data-formats.md#schema-changes)). Any mismatch fails closed.

Approval stays bound to the exact request identity. Equal content or the same run
does not establish approval, and a changed value needs a new request, evaluation,
and approval.

### Execution outcome

An outcome is an authoritative recorded fact, carried by
`attempt_outcome_recorded`. Its `not_started` value has exactly one reason:
`denied`, `cancelled`, or `launch_failed`.

- `not_established` means no outcome has been recorded. `unknown` is a recorded
  outcome meaning the result could not be established. They are different.
- `not_started` needs accepted facts showing that the worker did not start. A
  cancellation request, an ambiguous Docker operation, a crash, or missing
  evidence is not enough.
- `execution_claims.outcome_knowledge` only mirrors accepted facts.
- Observation availability and completeness never determine the outcome.

The recording rules are in the
[M1 protocol](../m1-protocol.md#authoritative-execution-outcomes).

## Consequences

- Fixture keys are validated identically everywhere. Unicode names belong in a display
  label, not in the key.
- Comparison does not depend on serialization. It uses the typed columns, so no second
  copy of the request is needed ([ADR-028](ADR-028-data-formats.md#schema-changes)).
- Equality says nothing about who created a value; the approval record does.

## References

- [M1 protocol: fixed request](../m1-protocol.md#fixed-request-and-observation)
- [Domain model](../domain-model.md)
- [ADR-002: Structured Action Requests](ADR-002-typed-probes.md)
- [ADR-003: Fail-Closed Authorization](ADR-003-fail-closed-governance.md)
