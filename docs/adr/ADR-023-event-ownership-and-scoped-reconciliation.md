# ADR-023: Event Ownership and Scoped Reconciliation Events

**Status:** Accepted

## Context

A `run_events` trigger binds each database role to one actor kind, but an actor
kind did not limit which event kinds its role could write. The ingestion role
handles bytes from the untrusted worker, yet it could record
`launch_authorized` or `attempt_outcome_recorded`, and replay treats accepted
events as authoritative ([ADR-001](./ADR-001-event-sourcing.md)). Reconciliation
had a single kind, `reconciliation_recorded`, written both by ingestion
(capture accounting and staging cleanup) and by the broker or control plane
(execution reconciliation). Ingestion could therefore write an event with the
same type as an execution fact.

## Decision

1. Each event kind with a documented writer is restricted to that actor by
   check constraints on `run_events`. The kinds and their writers are in
   [event ownership](../domain-model.md#event-ownership).
2. `worker_report` records only `artifact_finalized`, `observation_recorded`,
   `capture_incomplete`, `accounting_reconciliation_recorded`, and
   `artifact_cleanup_reconciliation_recorded`. It never records an execution
   fact, including any reconciliation of execution.
3. Reconciliation is three kinds:
   - `execution_reconciliation_recorded`: `broker`, `control_service`, or
     `operator`.
   - `accounting_reconciliation_recorded`: `worker_report` only.
   - `artifact_cleanup_reconciliation_recorded`: `worker_report` only.

   Ingestion is the only role that can update the accounting row or delete
   staging data, so it is the only role that records those two facts.
4. An operator-recorded `execution_reconciliation_recorded` requires
   `actor_operator_id`. "Attributed" means that identifier is present.
5. `run_created`, `approval_recorded`, `policy_revoked`, and `run_aborted`
   remain operator-only, with `actor_operator_id` set.

`reconciliation_recorded` no longer exists; a reconciliation event cannot be
recorded without its scope.

## Consequences

- A new event kind needs a decided owner, a constraint, and a negative test for
  each other actor before it is written.
- The constraints bind the actor value a role may assert, not the process using
  the role. A compromised role can still write its own actor's kinds.
- The migration was edited in place because no deployment exists. After the
  first deployment, an ownership change is a new migration.

## Pending decisions

- Owners for `request_proposed` and `attempt_interrupted`. `worker_report` cannot
  record them; other actors can until they are decided. `policy_evaluated` is
  decided by [ADR-024](./ADR-024-recorded-authorization-decisions.md).
- How an operator reconciles accounting that ingestion cannot verify. The
  [M1 protocol](../m1-protocol.md#recovery-and-cleanup-accounting) surfaces that
  case for operator reconciliation, but no operator-attributed accounting kind
  exists and this decision adds none.

## Alternatives considered

- **A `reconciliation_scope` column with a check tying each scope to its
  actors:** equal enforcement, but the distinction would live in a column that
  every replay and query must remember to read. A distinct kind makes the
  distinction part of the event type.
- **One kind, scope in the payload:** the payload is not a type, and the
  database cannot constrain which actor writes which payload.

## References

- [Event ownership](../domain-model.md#event-ownership)
- [M1 protocol: recovery and cleanup accounting](../m1-protocol.md#recovery-and-cleanup-accounting)
- [M1 schema](../../crates/db/schema.dbml)
- [Initial migration](../../crates/db/migrations/0001_initial_schema.sql)
