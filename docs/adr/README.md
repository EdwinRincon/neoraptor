# Architecture Decision Records

ADRs explain decisions; they do not prove implementation or readiness. Status
is the decision state, while the implementation column describes repository
evidence. See [project status](../plan/STATUS.md) for current gates.

## Decision map

| ADR | Status | Milestone relevance | Implementation state | Purpose |
|---|---|---|---|---|
| [ADR-001: Event Sourcing for Authoritative Run Facts](./ADR-001-event-sourcing.md) | Accepted | M1 persistence/events | Design only; no event store or persistence | Accepted events are authoritative; projections are rebuildable and replay is side-effect-free. |
| [ADR-002: Structured Action Requests and Explicit Schema Versioning](./ADR-002-typed-probes.md) | Accepted | M1 request/domain/persistence | Partial pure-domain request validation; persisted schema enforcement is not implemented. | Validate structured requests and version stored data without overstating type or digest guarantees. |
| [ADR-003: Fail-Closed Authorization and Execution Enforcement](./ADR-003-fail-closed-governance.md) | Accepted | M1 and later execution gates | Design only at execution boundary; pure-domain authorization values exist. | Separate structural validation, policy evaluation, final permission, and execution-boundary enforcement. |
| [ADR-004: Bounded Queues and Explicit Overload Handling](./ADR-004-bounded-queues.md) | Accepted | M1 runtime | Design only; queues and runtime are not implemented. | Bound work and surface overload or cancellation failures without silently dropping authoritative facts. |
| [ADR-005: Bounded Artifact Capture and Output Limits](./ADR-005-output-size-caps.md) | Accepted | M1 evidence | Design only; artifact storage/accounting are not implemented. | Bound retained evidence and keep capture completeness distinct from execution outcome. |
| [ADR-006: Startup Validation and Explicit Bounded Shutdown](./ADR-006-startup-typestate.md) | Accepted | M1 startup/runtime | Design only; startup and shutdown mechanisms are not implemented. | Validate readiness and make shutdown behavior explicit and bounded. |
| [ADR-007: Macro Stability Testing](./ADR-007-macro-stability.md) | Deferred — outside M1 | No current milestone; reconsider only for an authorized need | Deferred; no custom procedural-macro implementation. | Revisit macro stability tests only if a future approved capability needs custom macros. |
| [ADR-008: M1 Fixture Keys, Request Equality, and Outcome Mapping](./ADR-008-m1-fixture-keys-request-equality-and-outcome-mapping.md) | Accepted | M1 domain/storage | ASCII fixture-key validation is implemented and unit-tested; persistence, request identity enforcement, and outcome events are design only. | Specify the fixture-key rule, exact normalized-request equality, and authoritative outcome mapping. |
| [ADR-009: Concurrent Per-Run Event Append](./ADR-009-concurrent-per-run-event-append.md) | Accepted | M1 persistence/events | Implemented in `crates/db`; see [STATUS](../plan/STATUS.md). | Define per-run serialization, expected-revision conflicts, stable event identity, and safe retry after commit uncertainty. |
| [ADR-010: Artifact Lifecycle and Capture Accounting](./ADR-010-artifact-lifecycle-and-capture-accounting.md) | Accepted | M1 evidence/storage | Design only; no persistence or accounting implementation. | Size capture reservations, reject exhausted capture budgets before admission, and fail closed on accounting mismatch. |
| [ADR-011: Admission Idempotency and Retry](./ADR-011-admission-idempotency-and-retry.md) | Accepted | M1 admission/storage | Pure-domain admission pre-check (`decide_admission`) is unit-tested; persistence, idempotency, and recovery are design only. | Return one durable result per start idempotency key across retries and recovery. |
| [ADR-012: Tenant Hierarchy](./ADR-012-tenant-hierarchy.md) | Accepted — narrower scope | M1 domain/storage | Pure-domain `Run` carries both identifiers and is unit-tested; the proposed schema carries them on `runs` only; persistence is not implemented. | Every run carries `tenant_id` and `engagement_id`; M1 uses one fixed value of each. |
| [ADR-013: Control Plane and Execution Plane Separation](./ADR-013-control-and-execution-plane-separation.md) | Accepted — narrower scope | M1 broker | Design only; no broker. | The local broker is the first runner; Unix socket remains the M1 transport. |
| [ADR-014: Declarative, Versioned Policy](./ADR-014-declarative-versioned-policy.md) | Deferred | After M1; M1 keeps `ScopePolicy` | Not implemented; engine not selected. | Declarative policy data; home of the richer scope model and the ADR-021 approval-mode seam; compare Cedar with alternatives before committing. |
| [ADR-015: Typed Action Contracts](./ADR-015-typed-action-contracts.md) | Merged into ADR-002 | M2 design | Not implemented. | Risk tier and contract version recorded as a future ADR-002 amendment. |
| [ADR-016: Credential Custody](./ADR-016-credential-custody.md) | Deferred | Authenticated web/API actions | Not implemented. | Runner-injected credentials; agents never receive them. |
| [ADR-017: Evidence Format](./ADR-017-evidence-format.md) | Deferred (per-artifact digests retained) | Evidence export | Not implemented beyond the ADR-010 digest design. | Export-time hash chain, signing, bundle, offline verifier; bundle includes the ADR-022 authorization attestation. |
| [ADR-018: Principal Model](./ADR-018-principal-model.md) | Accepted — narrower scope | Identity and approval | No approving-principal identity recorded on approvals yet; recording it is a `Proposed` near-term addition. | Agents and service accounts can never approve; `actor_kind` unchanged; approvals record the approving human principal. |
| [ADR-019: API-First Integration Surface](./ADR-019-api-first-integration-surface.md) | Accepted — narrower scope | M1 frontend/API | Design only; no API. | The UI uses the authenticated API; no outbox or webhooks in M1. |
| [ADR-020: Untrusted, Pluggable Agent Runtime](./ADR-020-untrusted-pluggable-agent-runtime.md) | Deferred | M3 planning | Not implemented. | Run agents behind an adapter as untrusted proposal sources; underpins autonomous-mode safety. |
| [ADR-021: Approval Modes Over One Enforced Core](./ADR-021-approval-modes.md) | Proposed | M2 policy / M3 autonomy | Not implemented. | Supervised and autonomous use as policy profiles over one enforced core; mode never relaxes enforcement. |
| [ADR-022: Authorization Attestation](./ADR-022-authorization-attestation.md) | Proposed | Evidence export | Not implemented. | Signed, verifiable proof that a run was authorized, derived from enforced policy and principal facts. |
| [ADR-023: Event Ownership and Scoped Reconciliation Events](./ADR-023-event-ownership-and-scoped-reconciliation.md) | Accepted | M1 persistence/events | Implemented as `run_events` check constraints in `crates/db`; see [STATUS](../plan/STATUS.md). | Each documented event kind has one allowed writer; ingestion never writes an execution fact; reconciliation is three scoped kinds. |

Statuses mean: **Accepted** records an agreed decision, not implementation;
**Accepted — narrower scope** accepts only the scope stated in the ADR;
**Proposed** awaits disposition; **Deferred** is intentionally outside current
scope, with its stated rules retained; **Merged** is folded into another ADR;
**Superseded** is replaced by another decision.
