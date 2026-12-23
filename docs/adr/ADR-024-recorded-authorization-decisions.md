# ADR-024: Recorded Authorization Decisions

**Status:** Accepted

## Context

[Security](../security.md#authorization-and-execution-enforcement) requires
policy evaluation to record allow or deny with the evaluated revision. Before
this decision, admission recorded neither: a denial rolled back, and an allow did
not store when it was evaluated. `policy_evaluated` was an event kind with no
owner ([ADR-023](./ADR-023-event-ownership-and-scoped-reconciliation.md)).

`run_events` is append-only, so a caller who can cause unlimited denial events
can cause permanent, unlimited storage growth. Each recorded denial also
commits while holding the deployment-wide slot lock.

## Decision

1. **Owner.** `control_service` records `policy_evaluated`, inside the
   admission transaction that made the decision. The broker does not record it;
   its final check is recorded as `launch_authorized` or `launch_denied`.
2. **Allow.** An accepted admission records one `allowed` decision, referencing
   the attempt, before `attempt_prepared`. `Busy` and `Rejected` results
   authorize no work and record no `allowed` decision.
3. **Deny.** The first denial for each combination of run, approval, requesting
   operator, and reason is recorded and committed. An identical later denial is
   still returned to the caller but writes nothing. Denials are never sampled.
4. **What counts as a denial.** Only a completed evaluation of a stored policy
   revision, for an authenticated, active operator. An invalid key, key
   conflict, unknown request or approval, inactive operator, unreadable state,
   or database failure is not a policy decision; it belongs in bounded
   diagnostics.
5. **Idempotency.** A denial writes no `start_idempotency` row, so the key stays
   unused and a later request is evaluated afresh. The event does not store the
   key.
6. **Evaluation time.** Admission reads an injected clock once, after it holds
   its last lock, evaluates with that value, and records the same value.
7. **Failure.** If the denial cannot be committed, the caller receives a
   database or indeterminate error, never an acceptance.

## Consequences

- Each run has at most one `allowed` event, and at most one `denied` event per
  approval, operator, and reason. A unique index enforces the denial bound.
- History shows that a denial happened and when it first happened, not how many
  times it was repeated. Repeat counts are a diagnostic metric.
- A new denial advances the run's stream revision, so a concurrent append may
  receive a stale-revision conflict and must reread.
- `policy_not_current` is split into `policy_not_yet_valid` and
  `policy_expired`. Otherwise an early denial would hide a later expiry.
- Events hold identifiers and codes only: no names, addresses, or free text.
  Operator identifiers can still be personal data; retention is undecided.
- A compromised control service can still write false decisions. This record is
  not tamper-evident; that is [ADR-017](./ADR-017-evidence-format.md).
- `Busy` results still write rows for every new key. Request rate limiting
  belongs to the API and is not decided here.

## Alternatives considered

- **Broker as owner:** a denied admission never reaches the broker, so those
  denials would be lost.
- **Separate audit writer:** it could fail or disagree independently of the
  decision, and needs another privileged role.
- **Record every denial:** complete, but storage growth is controlled by the
  caller.
- **Sample denials:** bounded, but a missing record would no longer mean that
  no such denial occurred.
- **Rate limiting only:** slows growth without bounding it, and no API exists
  to enforce it.
- **Separate decision table:** creates a second authority beside `run_events`.

## References

- [M1 protocol: admission and start idempotency](../m1-protocol.md#admission-and-start-idempotency)
- [`policy_evaluated` payload](../domain-model.md#policy_evaluated-payload) and
  [event ownership](../domain-model.md#event-ownership)
- [ADR-003: Fail-Closed Authorization and Execution Enforcement](./ADR-003-fail-closed-governance.md)
- [ADR-011: Admission Idempotency and Retry](./ADR-011-admission-idempotency-and-retry.md)
- [ADR-022: Authorization Attestation](./ADR-022-authorization-attestation.md)
