# ADR-004: Bounded Queues and Explicit Overload Handling

**Status:** Accepted

**Date:** 2026-05-31

**Context:**

Unbounded internal queues and payloads can exhaust memory or delay control
signals. Conversely, silently dropping authoritative facts or treating
overload as a security decision can corrupt run history or mislead operators.

**Decision:**

Use bounded internal queues and bounded payload sizes, with an explicit
outcome for overload and channel failure. Do not require actors, priority
scheduling, or a particular channel implementation.

For M1:

1. Permit only one active target-facing attempt at a time and maintain no
   waiting execution backlog. A new distinct start request while the slot is
   occupied is rejected explicitly as busy; it is not queued for later.
2. A duplicate is not automatically a new busy request or a new attempt.
   Duplicate requests follow
   [ADR-011](ADR-011-admission-idempotency-and-retry.md); duplicate dispatch
   follows the execution-claim protocol.
3. Bound both internal queue capacity and the size of each queued payload.
   Exact capacities and numeric send deadlines are implementation/deployment
   decisions and must be justified there.
4. Never silently shed required domain facts or execution outcomes. Required
   persistence failure blocks new dispatch and initiates cancellation of
   active work under bounded termination; an in-memory queue is not durable
   delivery.
5. Optional telemetry may be dropped under an explicit policy. Reconstructable
   UI updates may be coalesced when they can be rebuilt from authoritative
   facts.
6. Cancellation uses a dedicated bounded signaling path independent of the
   normal work backlog. Saturation or failure of that path is surfaced and
   invokes the defined bounded termination/escalation behavior.
7. Channel closure, send timeout, receiver failure, full capacity, and
   successful acceptance have explicit outcomes. A successful in-memory send
   does not promise processing, persistence, or delivery across a crash.
8. Capacity exhaustion in a future human-review workflow must not silently
   turn a pending item into a substantive security rejection. Items waiting for
   a person are database rows, not queue entries. When too many wait, the run
   pauses; nothing is approved, rejected, or dropped.

**Consequences:**

**Positive:**
- Queue and payload memory use can be bounded when configured and enforced.
- Overload, cancellation, and channel failures are visible states rather than
  silent success-shaped drops.
- Authoritative facts remain distinct from discardable telemetry and
  reconstructable UI updates.

**Negative:**
- A busy rejection makes the operator retry. The response names the active attempt,
  and the client offers the start again when the slot is free.
- Capacities and deadlines are configuration with a safe default and a hard maximum.
  Startup refuses a missing, zero, or larger value.
- A crash loses whatever is in a channel. No fact depends on one: it is committed to
  PostgreSQL before anyone is told it happened.

**Deferred:**

More than one execution slot is needed for M3 ([ADR-020](ADR-020-untrusted-pluggable-agent-runtime.md)).
Each slot keeps the M1 release rule: it is not reused until its worker is confirmed
gone. Priority scheduling, capacity-based human-review behavior, escalation
auto-dispute, multi-run throughput policy, and any queue sizing or latency
guarantee require separate evidence and design. No actor framework is required
for M1.

**Revision note:**

This revision supersedes the earlier mandatory-actor mailboxes, numeric
per-role capacities, drop-by-priority behavior, `PriorityShedder` example,
automatic escalation dispute, and unsupported latency/capacity guarantees.
The historical proposal's useful bounded-queue and overload-handling intent
is retained.

**References:**

- [Runtime](../runtime.md) — overload and cancellation behavior.
