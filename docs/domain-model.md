# Domain Model

**Audience:** engineers working on domain code, events, or projections.
**Scope:** what each concept means, which events exist and who may record them,
and how run state is derived. Transactions and storage are in the
[M1 protocol](m1-protocol.md).

**Status:** the pure types in [`domain.rs`](../crates/domain/src/domain.rs) are
implemented. Sections and concepts marked `Proposed` are not.
[Status](plan/STATUS.md) lists what is verified.

## Concepts

| Concept | Meaning |
|---|---|
| `Run` | One operator-triggered workflow. Carries immutable tenant and engagement identifiers ([ADR-012](adr/ADR-012-tenant-hierarchy.md)). |
| `ScopePolicy` | An immutable policy revision for one run: permitted fixture, validity window, and resource limits. A change is a new revision. |
| `ProbeRequest` | The one supported check, as a structured value. A change is a new request that needs fresh evaluation and approval. |
| `Approval` | Binds one exact request to its policy revision, both configuration revisions, the approved limits, and the approving principal. Equal content or the same run is not enough. |
| `AuthorizationDecision` | The result of evaluating that exact combination at one moment. It is not permission to execute later. |
| `StartIdempotency` | The durable result for one start key. It is neither an attempt outcome nor permission. |
| `ExecutionAttempt` | One attempt, bound to its request and approval. Its record and identifier are implemented; its lifecycle is `Proposed`. |
| `ArtifactMetadata` | `Proposed`. Describes stored evidence: identifiers, byte count and limit, digest, lifecycle, completeness and reason, capture time, tool version, and redaction status. Never holds a live stream. |
| `CheckObservation` | `Proposed` as a type; the status is stored with the artifact. The HTTP status that was observed. It is not a vulnerability. |
| `FindingValidation` | `Proposed`, after M1. Tries to prove a candidate finding; confirmed, rejected, or inconclusive ([ADR-029](adr/ADR-029-finding-validation.md)). It is not the human verdict. |

The fixture-key syntax and request-equality rules are in the
[fixed request](m1-protocol.md#fixed-request-and-observation) section.
`ResourceLimits` rejects a zero runtime, connect timeout, artifact capture, run
capture, memory, CPU, or process limit, and a connect timeout longer than the runtime.
The response header and temporary storage limits may be zero.

## Independent dimensions

These answer different questions, and none may be inferred from another:

| Dimension | Values |
|---|---|
| Attempt lifecycle (`Proposed`) | Prepared → DispatchIntent → Started → Terminal; any later stage may need recovery |
| Execution outcome | `not_started` (denied, cancelled, or launch_failed), `completed`, `interrupted`, `unknown` |
| Observation | `Unavailable(reason)`, `Complete`, `Incomplete(reason)` |
| Artifact storage | `staging`, `finalized` |

For example, incomplete evidence does not make an outcome unknown, and a stopped
worker may still have an unknown outcome. The recording rules are in
[execution outcomes](m1-protocol.md#authoritative-execution-outcomes).

## Events

An event records a fact that was accepted. It is never a command, and replaying
it has no side effects
([replay rule](m1-protocol.md#postgresql-authorities-and-durability)).

Each event carries a stable ID, run ID, per-run sequence, schema
version, kind, actor, recorded time, and payload, plus request, attempt, and
policy references where they apply. Order comes from the sequence, not from
timestamps.

Kinds that are easy to misread:

| Event | What it does not mean |
|---|---|
| `policy_evaluated` | `allowed` is not permission to launch; the broker decides that separately. |
| `attempt_prepared`, `dispatch_intent` | The worker has not necessarily started. |
| `cancellation_requested` | The worker has not necessarily stopped. |
| `worker_started` | An accepted report, not proof of what the target did. |
| Outcome `unknown` | Evidence is not necessarily missing; the result could not be established. |

Later evidence is appended as a new event and never rewrites an earlier one. If
an old event lacks a fact, that fact stays unknown when schemas change.

### `policy_evaluated` payload

**Implemented**, schema version 1
([ADR-024](adr/ADR-024-recorded-authorization-decisions.md)).

| Field | Value |
|---|---|
| `decision` | `allowed` or `denied` |
| `reason` | Present only when denied: `policy_revoked`, `policy_superseded`, `fixture_config_superseded`, `execution_config_superseded`, `policy_not_yet_valid`, `policy_expired`, `run_mismatch`, `request_mismatch`, `policy_revision_mismatch`, `fixture_config_mismatch`, `execution_config_mismatch`, `fixture_key_mismatch`, or `resource_limits_exceeded` |
| `approval_id`, `requested_by` | The approval used and the operator who asked |
| `fixture_config_revision_id`, `execution_config_revision_id` | The configuration evaluated |
| `evaluated_at_unix_us` | The clock value the decision used |

### Launch decision payloads

**Implemented**, schema version 1. `launch_authorized` and `launch_denied` name the
request, the policy revision, and the attempt.

| Field | Value |
|---|---|
| `reason` | Only in `launch_denied`: a [`policy_evaluated`](#policy_evaluated-payload) reason, `operator_not_active`, or `dispatch_expired` |
| `evaluated_at_unix_us` | The clock value the decision used |

### `attempt_outcome_recorded` payload

**Implemented** as a `run_events` check constraint, schema version 1. The event must
name its attempt.

| Field | Value |
|---|---|
| `outcome` | `not_started`, `completed`, `interrupted`, or `unknown` |
| `reason` | Present only for `not_started`: `denied`, `cancelled`, or `launch_failed` |

### Preparation payloads

**Implemented** in [`approval.rs`](../crates/db/src/approval.rs), schema version 1.
`request_proposed` names its request and the operator who proposed it, and has no fields.
`approval_recorded` names its request and policy revision and has one field,
`approval_id`.

### Stop payloads

**Implemented** in [`stop.rs`](../crates/db/src/stop.rs), schema version 1.
`policy_revoked` names its policy revision and has one field, `reason`:
`operator_requested` or `security_concern`. `run_aborted` has no fields.
`cancellation_requested` has none either, and names the attempt and the revoked policy
revision.

### Evidence payloads

**Implemented**, schema version 1. The database refuses a commit in which the payload of
one of the first two disagrees with the stored artifact or observation.

| Event | Field | Value |
|---|---|---|
| `artifact_finalized` | `artifact_id`, `http_status` | The artifact and its response status |
| | `completeness` | `complete` or `incomplete` |
| | `reason` | Present only when incomplete |
| | `retained_bytes`, `max_retained_bytes` | Bytes kept, and the limit that applied |
| | `digest` | `sha256:` and the hex digest of the retained bytes |
| `observation_recorded` | `availability` | `complete`, `incomplete`, or `unavailable` |
| | `reason` | Absent only when complete |
| | `artifact_id` | Absent only when unavailable |
| `accounting_reconciliation_recorded` | `prior_reserved_bytes`, `prior_retained_bytes` | The wrong counters |
| | `reserved_bytes`, `retained_bytes` | The corrected counters |
| | `artifact_ids` | The run's artifacts, all verified |
| `capture_closed_unverified` | `reason` | `chunks_disagree`, `digest_mismatch`, or `totals_exceed_limit` |
| | `reserved_bytes`, `retained_bytes` | The counters as found, left unchanged |
| | `artifact_reserved_bytes`, `artifact_retained_bytes` | The totals its artifact records state |
| | `artifact_ids` | The artifacts that failed verification |

### Event ownership

**Implemented** as `run_events` check constraints in the
[migration](../crates/db/migrations/0001_initial_schema.sql). Each kind may be
recorded only by the listed actor, in addition to the
[per-role actor binding](m1-protocol.md#per-service-database-roles-and-table-privileges).

| Event kind | Allowed actor |
|---|---|
| `run_created`, `approval_recorded`, `policy_revoked`, `run_aborted`, `capture_closed_unverified` ([effects](m1-protocol.md#closing-a-runs-capture)) | `operator`, with `actor_operator_id` set |
| `request_proposed`, `policy_evaluated`, `attempt_prepared`, `dispatch_intent`, `start_busy` | `control_service` |
| `execution_claimed`, `launch_authorized`, `launch_denied`, `worker_created`, `worker_started`, `worker_stopped`, `launch_failed` | `broker` |
| `attempt_outcome_recorded` | `broker` or `control_service` |
| `artifact_finalized`, `observation_recorded`, `accounting_reconciliation_recorded` | `worker_report` (the ingestion role), which may record no other kind |
| `execution_reconciliation_recorded` | `broker`, `control_service`, or `operator` with `actor_operator_id` set |
| `cancellation_requested` | `operator` for an operator request; `control_service` or `broker` for system-initiated cancellation |

The rationale is in
[ADR-023](adr/ADR-023-event-ownership-and-scoped-reconciliation.md).

## Run lifecycle derivation

**Implemented** in [`replay.rs`](../crates/domain/src/replay.rs), without I/O;
[replay](m1-protocol.md#replay) feeds it the stored events.

```text
Created -> Active -> Completed | Aborted | NeedsReconciliation
Created -> Aborted
```

| Transition | Accepted event |
|---|---|
| none → Created | `run_created` |
| Created → Active | the run's first `attempt_prepared` |
| Active → Completed | `attempt_outcome_recorded` with `completed` |
| Active → NeedsReconciliation | `attempt_outcome_recorded` with `interrupted` or `unknown` |
| Created or Active → Aborted | `run_aborted` |

- **Nothing else changes the lifecycle.** A denial, a busy or rejected start, and
  a `not_started` outcome leave it as it was. Events accepted after a terminal
  state are kept as history.
- **One attempt per run.** Only a `Created` run without an attempt can start. A
  `Busy` start leaves it eligible for a later start under a new key.
- **Retry means a new run**, with the same tenant and engagement and a new
  request, policy revision, approval, and attempt.
- **`Aborted` is an operator decision about the run.** It requires every attempt
  to have a recorded outcome and none to hold the slot. It does not cancel a
  worker, release the slot, or change an outcome; use cancellation to stop work
  in progress. A run that never started can be aborted, so an abandoned one does not
  stay open.
- **`NeedsReconciliation` is permanent in M1.** It means the outcome was
  unresolved, not that reconciliation is still pending. Reconciliation adds facts
  about the attempt without changing the run.
- **A terminal state describes the run only.** The worker may still be running,
  and cleanup, evidence, and slot release may be unfinished.

## Deferred

Domain and CIDR targets wait for the
[egress gateway](adr/ADR-030-egress-gateway.md), which covers DNS, address binding, and
redirects. Snapshots, recursive event
migrations, coverage models, and attack-chain models are also deferred.
