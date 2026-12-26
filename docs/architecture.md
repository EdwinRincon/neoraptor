# Architecture

**Audience:** engineers new to the codebase. **Scope:** components, their trust
boundaries, and how data flows between them. Exact mechanics are in the
[M1 protocol](m1-protocol.md).

**Status:** `Proposed`, except the domain types in `crates/domain` and the persistence in
`crates/db` listed in [status](plan/STATUS.md).

## Components

These are responsibilities, not a required crate or actor layout. M1 runs on one
dedicated Linux VM.

| Component | Responsibility | Trust |
|---|---|---|
| Control service | Authenticates operators, evaluates policy, records events, serves the API and static client | Trusted; non-root; no Docker access |
| Execution broker | Claims an attempt, makes the final permission check, starts and stops the worker | Trusted and privileged; separate process and account |
| Worker | Runs the one predefined HTTP observation in a restricted container | Untrusted, including its output |
| Ingestion | Validates and bounds worker output before anything is recorded | Trusted; own database role. The worker-to-ingestion channel is an [open Gate B item](plan/STATUS.md#deferred-items) |
| PostgreSQL | Holds events, configuration, coordination state, and artifact chunks | Trusted; one role per service |
| Operator client | Shows projections, readiness, and evidence | Holds no authority |

The broker is separate because it needs Docker access, which is close to root on
the host. Keeping it out of the control service means a flaw in the
network-facing process does not directly grant that access
([ADR-013](adr/ADR-013-control-and-execution-plane-separation.md)).

Trusted components are written in Rust and the client in TypeScript. From M2,
untrusted checks and agents are written in Python
([ADR-031](adr/ADR-031-implementation-languages.md)).

## Data flow

```mermaid
flowchart LR
    operator["Operator browser"] -->|SSH tunnel; bearer header| api["Control service"]
    api -->|"admission: decision + attempt + slot + intent"| pg["PostgreSQL"]
    api -->|live dispatch, after commit| broker["Execution broker"]
    broker -->|claim + final permission check| pg
    broker -->|start / inspect / stop| worker["Restricted worker"]
    worker -->|approved endpoint only| fixture["Local HTTP fixture"]
    worker -->|untrusted output| ingest["Bounded ingestion"]
    ingest -->|chunks + finalization| pg
    pg -->|accepted events| projection["Rebuildable projections"]
    projection --> api
```

Three properties shape this flow:

- **Intent is durable before dispatch.** A crash can leave an outcome
  unknown, but the attempt is always on record.
- **Dispatch is a live command, not an event.** Replaying history therefore
  cannot start work ([replay rule](m1-protocol.md#postgresql-authorities-and-durability)).
- **Permission is checked twice.** Admission checks it before creating the
  attempt, and the broker checks it again just before launch, because policy can
  expire or be revoked in between ([security](security.md#authorization-and-execution-enforcement)).

## Deferred

Additional targets and tools, agent planning, escalation, coverage models,
snapshots, other sandbox backends, and external integrations are outside M1. See
[milestones](plan/INDEX.md) and the [ADR decision map](adr/README.md).
