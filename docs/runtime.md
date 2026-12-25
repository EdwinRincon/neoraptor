# Runtime

**Audience:** engineers building the services. **Scope:** how the running
processes behave: startup, overload, failure, cancellation, and shutdown.
Transactions, lock order, claims, and time budgets are in the
[M1 protocol](m1-protocol.md).

**Status:** `Proposed`. No service, queue, or worker exists yet.

M1 uses ordinary coordinated services and supervised tasks. No actor framework is
required ([ADR-004](adr/ADR-004-bounded-queues.md)).

## Startup

Execution stays disabled until the broker has inspected the workers owned by this
deployment and finished any required cleanup. Startup checks show that
dependencies were available at that moment, not that they stay healthy, so
readiness and permission to dispatch are separate, continuously evaluated states
([ADR-006](adr/ADR-006-startup-typestate.md)).

## Overload and backpressure

There is no execution backlog: a start that cannot run now is answered `Busy`,
not queued. Internal queues and every payload in them are bounded. A full queue,
closed channel, send timeout, or failed receiver has an explicit result, and a
successful in-memory send never counts as persistence or processing.

What may be dropped depends on what is being carried:

| Traffic | Rule |
|---|---|
| Domain facts and execution outcomes | Never dropped silently. If they cannot be stored, new work stops. |
| Execution commands | Tracked explicitly; sending can fail and the failure is handled. |
| UI updates | May be coalesced or dropped, because projections can be rebuilt. |
| Telemetry | May be sampled or dropped under a stated policy. |

Reading worker output never blocks on a pipe and never drains without a limit.

## Persistence failure

If required persistence fails, stop admitting and dispatching, and cancel active
work within its termination budget. The failure itself may be impossible to
record, so nothing may depend on a failure event existing.

Infrastructure retries are bounded and must never repeat a target-facing action.
M1 does not claim exactly-once or at-most-once execution against a target.

## Cancellation

Cancellation has its own bounded signalling path, so a full work queue cannot
delay it, and failure of that path is reported. It starts immediately on request,
expiry, revocation, or an exceeded deadline.

Cancellation is best effort until the broker confirms the worker stopped. It
cannot undo effects already produced on the target. Dropping a future does not
stop a container.

## Shutdown

Within the [shutdown budget](m1-protocol.md#initial-engineering-defaults):

1. Stop admitting work and stop dispatching.
2. Record the stop intent if persistence is available; cancel either way.
3. Stop workers gracefully, then forcibly.
4. Await supervised tasks and record terminal or unknown outcomes.
5. Flush persistence and diagnostics.
6. Exit, reporting any incomplete cleanup.

A live coordinator must await this sequence; it cannot run in `Drop`. If Tokio's
`TaskTracker` is used, `close()` does not prevent new spawns, so admission needs
its own gate.

A crash skips all of this. Deadlines held in memory are lost, so the next startup
finds and stops surviving workers. Panic hooks are best-effort diagnostics only.
