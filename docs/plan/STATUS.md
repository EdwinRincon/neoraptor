# Project Status

## Where we are

- **M0: closed** (see [M0 exit record](#m0-exit-record)). Closing M0 grants no
  implementation or execution permission; each task still needs explicit
  authorization.
- **M1: not started end-to-end.** No persistence or SQLx/PostgreSQL integration,
  API, artifact store, broker, Docker, network, frontend, or fixture-execution
  workflow is implemented.
- **Domain/storage readiness: partially started.** The pure Rust domain slice
  is implemented and tested; persistence/storage readiness remains open.
- **Broker/network readiness, controlled fixture execution, and full M1
  acceptance: blocked.** Fixture execution remains unauthorized.

## Implemented and verified

- The pure Rust domain slice covers fixed request validation, request/policy/
  configuration/approval binding, resource limits, authorization decisions,
  Run lifecycle, and separate execution-outcome and observation values.
- `FixtureKey::try_new` enforces ADR-008 ASCII syntax through request and
  fixture-configuration constructors.
- `Run::new` requires a `TenantId` and an `EngagementId` (ADR-012); both are
  immutable and unchanged by valid or rejected lifecycle transitions.
- `decide_admission` is a pure ADR-011 admission pre-check over an
  `ExecutionSlotState` and a `CaptureBudget`: an occupied or
  recovery-disabled slot is `Busy` regardless of budget; a free slot with an
  exhausted budget is `Rejected(CaptureBudgetExhausted)`; otherwise
  `Accepted`. It is not authorization, policy evaluation, idempotency
  handling, or permission to execute.

Verification, run 2026-12-02 with cargo 1.95.0 (`~/.cargo/bin` on `PATH`):

- `cargo fmt --all -- --check`: passed (exit 0).
- `cargo clippy --all-targets --all-features -- -D warnings`: passed (exit 0).
- `cargo test --workspace`: passed; 43 passed, 0 failed, 0 ignored.
- No persistence, API, security, or operational verification was performed.

## Design and implementation state

- ADR dispositions are design decisions; implementation state per ADR is in
  the [ADR decision map](../adr/README.md):
  - Accepted: ADR-001 through ADR-006, ADR-008 through ADR-011.
  - Accepted — narrower scope: ADR-012, ADR-013, ADR-018, ADR-019.
  - Deferred: ADR-007, ADR-014, ADR-016, ADR-020, and ADR-017 except
    per-artifact digests.
  - Merged: ADR-015 into ADR-002 as a future amendment.
  - Proposed: none.
- The M1 protocol and DBML schema are design proposals; DBML notes do not
  enforce behavior. ADR-009 closes event append and ADR-011 closes admission
  idempotency at the design level; their concurrency/crash/replay cases are
  test specifications, not implemented tests. The proposed schema carries the
  ADR-012 ownership identifiers on `runs` only. Persistence, migrations,
  database enforcement, and operational verification remain unimplemented.
- Ownership integrity requirement: when a run is created, loaded, or
  referenced by RunId, the persistence/control-service boundary must verify
  that the stored tenant_id and engagement_id match the authorized tenant and
  engagement context. A mismatch is an integrity error and must fail closed;
  it must not be resolved by comparing Run values with ==.
- Exact request equality and outcome-event mapping are design-only. ADR-010
  accepts artifact lifecycle/accounting design closure as documented in the
  M1 protocol; persistence, migrations, database enforcement, proposed tests,
  and operational verification remain unimplemented. Recovery implementation,
  broker/network controls, and frontend behavior remain design-only or
  incomplete.
- Snapshots and recursive event-schema migration machinery are deferred.
- M1 remains a single-operator, single-tenant, locally deployed workflow.
  Multi-tenancy, row-level security, remote runners, declarative policy
  engines, credentials, evidence signing, outbox/webhooks, and agents are
  **not implemented** and not M1 scope.

## M0 exit record

- Design baseline: `7ce5b0b`.
- Owner approval: approved by the owner's instruction to close M0.
- Independent reviewer: none recorded. The reviews of this baseline (M0
  review, then focused re-reviews of `f26b02d`, `4869bbb`, and `82aa056`) were
  performed by the AI that authored the design, which does not meet the
  qualified non-author reviewer requirement. The owner closed M0 without that
  review; no qualified human review of the protocol and schema has occurred.
- Findings: R-01 to R-13, F-1 to F-7, N-01 to N-12, and V-01 to V-04 are
  resolved, except: accepted for M1 — N-07 (`NeedsReconciliation` is permanent
  and means unresolved) and N-11 (slot release appends no event); deferred
  with closure criteria in the M1 protocol — N-03 (worker-to-ingestion
  channel, before Gate B) and N-09 (per-service database roles, before Gate A);
  not applied — V-05 (naming them in the INDEX gate lists is optional).
- Open item outside design: the domain `AdmissionRejection` type lacks
  `run_not_eligible`.
- Blockers: none.
- M0 status: closed.

## Open gates

| Gate | State | Remaining work |
|---|---|---|
| M0 design baseline | Closed | Baseline `7ce5b0b`; see the M0 exit record below. Open design items carry closure criteria in the [M1 protocol](../m1-protocol.md#design-and-verification-boundary) and are needed before their own gates. |
| Domain/storage implementation | Partial; open | ADR-010 and ADR-011 close artifact accounting and admission idempotency at the design level; constraints/roles and host durability assumptions remain. The pure-domain `Run` and the proposed schema's `runs` carry ADR-012 ownership. The proposed `run_not_eligible` rejection is not yet in the domain `AdmissionRejection` type. Persistence, migrations, database enforcement, tests, and operational verification remain unimplemented. Any implementation needs separate authorization. |
| Broker/network implementation | Blocked | Resolve broker ownership/reconciliation and service boundary; review host/kernel/Docker/firewall compatibility and concrete egress controls. |
| Controlled fixture execution | Blocked | Requires implemented and inspected storage, broker, network, recovery, and cleanup safeguards plus controlled evidence. |
| Full M1 acceptance | Blocked | Requires end-to-end backend, evidence, failure/recovery, network, and frontend acceptance evidence. |

## Next eligible task

Design: close the Gate A design criteria in the M1 protocol (per-service
database roles and the one-attempt-per-run constraint) and review them.
Implementation, if separately authorized: pure-domain ADR-010 capture
accounting (remaining run budget and artifact reservation size) that yields
the `CaptureBudget` input of `decide_admission`, with tests.

Persistence, migrations, database enforcement, tests, and operational
verification remain unimplemented; the domain/storage readiness gate remains
open. M0 is closed, but persistence stays deferred until explicit
authorization. Do not start persistence, broker/network,
fixture execution, or frontend implementation.
