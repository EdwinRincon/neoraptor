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
   `accounting_reconciliation_recorded`, and `artifact_cleanup_reconciliation_recorded`. It never records an execution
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

6. `control_service` owns `request_proposed` and records who proposed the request. An
   agent never writes events itself.
7. `attempt_interrupted` and `capture_incomplete` are removed. `attempt_outcome_recorded`
   with `interrupted`, and `observation_recorded` with `incomplete`, already record the
   same facts, and two events for one fact can disagree.

### Closing a run's capture

When ingestion cannot verify a run's accounting, an operator may not correct the
counters, because nobody can know the right values. They may only close that run's
capture for good, with an operator-only kind, `capture_closed_unverified`. The slot
can then be released, so one damaged run does not stop the deployment. The conditions
and effects are in the [M1 protocol](../m1-protocol.md#closing-a-runs-capture).

## Consequences

- A new event kind needs a decided owner, a constraint, and a negative test for
  each other actor before it is written.
- A compromised service can still write its own kinds. No single role can write a
  whole false history, because an execution needs matching events from the control
  service, the broker, and ingestion. The offline verifier reports any that are
  missing ([ADR-017](./ADR-017-evidence-format.md)).
- The migration was edited in place because no deployment exists. After the
  first deployment, an ownership change is a new migration.

## References

- [Event ownership](../domain-model.md#event-ownership)
- [M1 protocol: recovery and cleanup accounting](../m1-protocol.md#recovery-and-cleanup-accounting)
- [M1 schema](../../crates/db/schema.dbml)
- [Initial migration](../../crates/db/migrations/0001_initial_schema.sql)
