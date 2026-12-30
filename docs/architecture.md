# Architecture

**Audience:** engineers new to the codebase. **Scope:** components, their trust
boundaries, and how data flows between them. Exact mechanics are in the
[M1 protocol](m1-protocol.md).

**Status:** no service runs yet. The [data flow](#data-flow) shows what is built;
[status](plan/STATUS.md) has the details.

## Components

These are responsibilities, not a required crate or actor layout. M1 runs on one
dedicated Linux VM.

| Component | Responsibility | Trust |
|---|---|---|
| Control service | Authenticates operators, evaluates policy, records events, serves the API and static client | Trusted; non-root; no Docker access |
| Execution broker | Claims an attempt, makes the final permission check, starts and stops the worker | Trusted and privileged; separate process and account |
| Worker | Runs the one predefined HTTP observation in a restricted container | Untrusted, including its output |
| Ingestion | Validates and bounds worker output before anything is recorded | Trusted; own account and database role. Receives output through the [worker output channel](m1-protocol.md#worker-output-channel) |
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
    pg -->|admitted attempt, cancellation| broker["Execution broker"]
    broker -->|start / inspect / stop| worker["Restricted worker"]
    worker -->|approved endpoint only| fixture["Local HTTP fixture"]
    worker -->|untrusted output| broker
    broker -->|same bytes, not parsed| ingest["Bounded ingestion"]
    api --> control_cmd["Control commands: configure, approve, start, stop"]
    broker --> broker_cmd["Broker commands: claim, launch steps, cleanup"]
    ingest --> evidence_cmd["Evidence commands: capture, recover"]
    control_cmd & broker_cmd & evidence_cmd --> domain["Domain rules: no I/O"]
    control_cmd & broker_cmd & evidence_cmd --> pg[("PostgreSQL: events, roles, triggers")]
    pg -->|accepted events| replay["Replay"]
    replay --> api

    classDef built fill:#d5f0e4,stroke:#1d9e75,color:#0b3d2c
    classDef planned fill:none,stroke:#888,stroke-dasharray:5 4
    class control_cmd,broker_cmd,evidence_cmd,domain,pg,replay built
    class operator,api,broker,worker,fixture,ingest planned
```

Green is built and tested; dashed is planned. Each group of commands runs under its own
database role, and PostgreSQL triggers refuse an unsafe write even if a command is wrong.

Three properties shape this flow:

- **Intent is durable before dispatch.** A crash can leave an outcome
  unknown, but the attempt is always on record.
- **Dispatch comes from the execution slot, not from events.** Replaying history therefore
  cannot start work ([replay rule](m1-protocol.md#postgresql-authorities-and-durability)).
- **Permission is checked twice.** Admission checks it before creating the
  attempt, and the broker checks it again just before launch, because policy can
  expire or be revoked in between ([security](security.md#authorization-and-execution-enforcement)).

## Deferred

Additional targets and tools, agent planning, escalation, coverage models,
snapshots, other sandbox backends, and external integrations are outside M1. See
[milestones](plan/INDEX.md) and the [ADR decision map](adr/README.md).
