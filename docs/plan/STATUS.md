# Project Status

## Current state

- **M0: closed** at `7ce5b0b` (see the [M0 exit record](#m0-exit-record)).
  Closing M0 grants no implementation or execution permission; each task still
  needs explicit authorization.
- **M1: not started end-to-end.** It is a single-operator, single-tenant,
  locally deployed workflow.
- **Domain/storage readiness (Gate A): partial; open.** Open until PostgreSQL
  durability settings are
  [recorded](../m1-protocol.md#design-and-verification-boundary) and the
  lock-order and append tests pass.
- **Broker/network (Gate B), controlled fixture execution (Gate C), and full
  M1 acceptance (Gate D): blocked.** Fixture execution remains unauthorized.

## Implemented and verified

- The pure Rust domain slice covers fixed request validation, request, policy,
  configuration, and approval binding, resource limits, authorization
  decisions, run lifecycle, and separate execution-outcome and observation
  values.
- `FixtureKey::try_new` enforces the ADR-008 ASCII syntax in both constructors.
- `Run::new` requires a `TenantId` and an `EngagementId` (ADR-012); both are
  immutable.
- `decide_admission` is a pure pre-check over an `ExecutionSlotState` and a
  `CaptureBudget`: an occupied or recovery-disabled slot is `Busy`; a free slot
  with an exhausted budget is `Rejected(CaptureBudgetExhausted)`; otherwise
  `Accepted`. It is not authorization, idempotency handling, or permission to
  execute.
- `ApprovalBinding::try_new` requires a `PrincipalId` identifying the
  approving principal and exposes it through `approving_principal_id()`
  (ADR-018). The id carries no semantic validation and no human/agent
  type-level distinction; `actor_kind` and principal-type machinery remain
  unchanged, consistent with ADR-018's narrower scope.
- `crates/db` holds the first migration (schema, three service roles, grants,
  and triggers for actor kind, finalized-row immutability, and cleanup-log
  pairing) and integration tests for privileges, actor binding, immutability,
  cleanup logging, concurrency, and row scoping.

Verification, run 2026-12-16 with cargo 1.95.0 (`~/.cargo/bin` on `PATH`):

- `cargo fmt --all -- --check`: passed (exit 0).
- `cargo clippy --all-targets --all-features -- -D warnings`: passed (exit 0).
- `cargo deny check advisories bans sources`: passed, with cargo-deny's default
  configuration (the repository has no `deny.toml`).
- `cargo test --workspace`: passed; 74 passed, 0 failed, 0 ignored (45 domain,
  29 `crates/db` against a digest-pinned `postgres:18-alpine` container, which
  needs a reachable Docker daemon).
- No API or operational verification was performed.

## Not implemented

The PostgreSQL persistence layer in the services; event store and replay; capture
accounting; artifact storage; API and authentication; broker; Docker worker;
network enforcement; fixture execution; frontend; target-facing actions.
Multi-tenancy, row-level security, remote runners, policy engines, evidence
signing, outbox, and agents are not M1 scope. Apart from the `crates/db`
migration and tests above, the M1 protocol and ADR-009 to ADR-011 are design
only, and most test specifications in [testing](../testing.md), including the
lock-order and append tests Gate A exit needs, are not implemented. ADR states
are in the [ADR decision map](../adr/README.md).

Ownership integrity requirement: when a run is created, loaded, or referenced
by RunId, the persistence/control-service boundary must verify that the stored
tenant_id and engagement_id match the authorized tenant and engagement
context. A mismatch is an integrity error and must fail closed; it must not be
resolved by comparing Run values with ==.

## Open items

- Cleanup-log pairing does not check `deleted_row_count` against the rows
  actually removed.
- The [M1 protocol](../m1-protocol.md#per-service-database-roles-and-table-privileges)
  both forbids deleting a finalized artifact's chunks and allows orphaned-chunk
  cleanup under a finalized artifact. The migration forbids it.
- The domain `AdmissionRejection` type lacks `run_not_eligible`.
- Accepted for M1: `NeedsReconciliation` is permanent and means unresolved;
  slot release appends no event.

## Deferred items

| Item | Closed when | Needed before |
|---|---|---|
| Per-service database roles | The protocol and schema specify roles and table privileges for the control service, broker, and ingestion, so only the owning broker advances a claim, and the design is reviewed and accepted. Specified in [the M1 protocol](../m1-protocol.md#per-service-database-roles-and-table-privileges) | Gate A |
| Worker-to-ingestion channel | The path by which untrusted worker output reaches bounded ingestion, its authentication, and its trust boundary are specified and reviewed | Gate B |
| Scope-model generalization (ADR-014) | Scope beyond a single fixture key — reviewed destination sets with deny rules and scope distance — is specified in versioned policy and reviewed | M2 web/API and recon work |
| Authorization attestation (ADR-022) | The signed attestation format, its derivation from enforced policy and principal facts, and its place in the evidence bundle are specified and reviewed | Evidence export |

Other open design choices and their closure criteria are in the
[M1 protocol](../m1-protocol.md#design-and-verification-boundary).

## Next eligible task

Record the PostgreSQL durability settings and add the lock-order and append
tests Gate A needs. Pure-domain ADR-010 capture accounting (remaining run
budget and artifact reservation size, yielding the `CaptureBudget` input of
`decide_admission`) is also eligible.

Other persistence work, broker/network, fixture execution, and frontend
implementation are not started.

## M0 exit record

- Baseline: `7ce5b0b`.
- Review findings: resolved, except the accepted and deferred items above.
- Blockers: none.
- M0 status: closed.
