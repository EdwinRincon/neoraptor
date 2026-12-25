# ADR-001: Event Sourcing for Authoritative Run Facts

**Status:** Accepted

**Date:** 2026-05-31

## Context

NEORAPTOR needs to represent run lifecycle and execution facts so current run state and operator-facing views can be reconstructed.

The historical proposal assumed a multi-actor assessment system, full audit guarantees, PostgreSQL, and snapshots. This revision retains PostgreSQL for M1, but not the historical schema, audit guarantees, or snapshot requirements.

## Decision

Use an event-sourced model for authoritative run lifecycle and execution facts. Accepted events are the authoritative recorded domain history; projections are derived views and may be rebuilt from that history. Immutable policy/configuration, approval, revocation, idempotency, broker-claim, worker-ownership, and active-slot records are separate authoritative configuration or operational coordination state; the event history alone does not recreate live lock ownership.

Persisted events must carry an explicit schema version from the first stored event. Event replay applies recorded facts only: it must not launch workers, contact targets, issue dispatch commands, or change authorization. The database enforces this: replay runs in a read-only transaction.

An event indicating dispatch intent records intent, not proof that a worker started. Worker reports become accepted facts only through the authorized control-plane ingestion path. A later reconciliation adds a new fact and preserves a previously recorded unknown outcome rather than overwriting history.

This decision does not guarantee append-only storage, establish tamper resistance, or promise a complete audit trail.

## Consequences

### Positive

- Run state and explicitly derived projections can be reconstructed from recorded facts.
- Causation, policy revision, request, and attempt references can support review of how recorded outcomes arose.
- A projection can be rebuilt without treating it as an independent authority.

### Trade-offs

- **Old event versions stay readable forever.** Each kind has a pure function that converts an old version to the current one, tested against a stored example of every version ever written.
- **Recovery stays short** because it reads only unfinished runs. Replaying every run is a consistency check, not a startup step.
- **History can be altered by a database administrator.** Signed checkpoints make that detectable ([ADR-017](ADR-017-evidence-format.md)).

## M1 persistence selection

PostgreSQL is selected for M1 event history, metadata, operational coordination, and bounded artifact chunks. Durability settings, transactions, and failure semantics are in the [M1 protocol](../m1-protocol.md#postgresql-authorities-and-durability). Concurrent appends are decided in [ADR-009](ADR-009-concurrent-per-run-event-append.md).

## Snapshots and projections

**A run's state is derived each time it is read, and never stored.** A stored copy can go stale or contradict the events, and one M1 run has few events. Add a stored projection when a measured query over many runs needs one.

Snapshots are added only if recovery takes more than 5 seconds for the largest run on the selected host. A **query projection** is a derived view optimized for inspection; it may be rebuilt and is not authoritative. A **recovery snapshot**, if introduced later, is a checkpoint of state used to reduce replay work; it does not replace the authoritative event history or make recovery cost independent of snapshot size and subsequent events.

A snapshot reference such as the last included event ID can identify a replay boundary. It is not an integrity proof.

## Migration

Recursive migration machinery is deferred. Schema versioning is required from the first persisted event. Any future upcasting must preserve historical meaning and provenance; facts unavailable in an older event remain unknown rather than being invented.

## Scope

Event sourcing does not require distributed actors. M1 may use coordinated services and supervised tasks in one process.

## References

- [M1 protocol](../m1-protocol.md) — persistence, transactions, and recovery.
- [Domain model](../domain-model.md) — event semantics and run lifecycle.

## Revision note

This revision resolves the historical PostgreSQL selection for M1 while replacing the obsolete schema assumptions. It supersedes earlier requirements for v0.1 snapshots, recursive `VersionedRunEvent` migration machinery, PostgreSQL schema as previously proposed, full/complete audit guarantees, snapshot-reference integrity, and actor architecture as a consequence of event sourcing. Snapshots remain deferred; query projections remain rebuildable and distinct from recovery snapshots.
