# Project Status

## Current state

- **M0: closed** at `7ce5b0b` (see the [M0 exit record](#m0-exit-record)).
  Closing M0 grants no implementation or execution permission; each task still
  needs explicit authorization.
- **M1: not started end-to-end.** It is a single-operator, single-tenant,
  locally deployed workflow.
- **Domain/storage readiness (Gate A): design closed; implementation open.**
  PostgreSQL durability settings are recorded and the roles and transaction
  design is accepted
  ([closure criteria](../m1-protocol.md#design-and-verification-boundary)).
  Gate A stays open until the [required coverage](../testing.md#gate-a-required-coverage-domain-and-storage)
  is implemented and passes.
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
- `decide_admission` is a pure pre-check over a `RunEligibility`, an
  `ExecutionSlotState`, and a `CaptureBudget`: an ineligible run is
  `Rejected(RunNotEligible)`; otherwise an occupied or recovery-disabled slot
  is `Busy`, an exhausted budget is `Rejected(CaptureBudgetExhausted)`, and the
  rest is `Accepted`. It is not authorization, idempotency handling, or
  permission to execute.
- `ApprovalBinding::try_new` requires a `PrincipalId` identifying the
  approving principal and exposes it through `approving_principal_id()`
  (ADR-018). The id carries no semantic validation and no human/agent
  type-level distinction; `actor_kind` and principal-type machinery remain
  unchanged, consistent with ADR-018's narrower scope.
- `crates/db` holds the first migration (schema, three service roles, grants,
  and triggers for actor kind, finalized-row immutability, finalized byte
  accounting, and cleanup-log pairing), per-run event append, admission
  with start idempotency, and integration tests for them, privileges, concurrency, and row scoping.
- `run_events` check constraints enforce
  [event ownership](../domain-model.md#event-ownership), including three
  scoped reconciliation kinds so ingestion cannot write an execution fact.
- Admission denies an approval whose policy revision is not the run's highest
  (`StartError::PolicySuperseded`, non-durable).

Verification, run 2026-12-20 with cargo 1.95.0 (`~/.cargo/bin` on `PATH`) and
Docker 29.10.2:

- `cargo fmt --all -- --check`: passed (exit 0).
- `cargo clippy --all-targets --all-features -- -D warnings`: passed (exit 0).
- `cargo deny check advisories bans sources`: passed (`advisories ok, bans ok,
  sources ok`), with cargo-deny's default configuration (the repository has no
  `deny.toml`).
- **Verified: ownership and admission.** `cargo test --workspace
  --no-fail-fast` passed once on the final code: 123 passed, 0 failed, 0
  ignored (48 domain, 74 `crates/db` against a digest-pinned
  `postgres:18-alpine` container, 1 container-free proxy test). This covers
  all 64 forbidden actor/kind pairs, every documented writer, operator
  attribution of execution reconciliation, rejection of the unscoped
  reconciliation kind, and the superseded-policy denial. Single full-suite
  run; none of these was repeated.
- **Verified: lost-commit behavior.** The two lost-commit tests (admission and
  append; a test TCP proxy drops the commit acknowledgement) were repeated with
  `cargo test -p neoraptor-db --test <admission|append> a_lost_commit --
  --nocapture`, `RUST_BACKTRACE=1`, one output file per run: 240 runs in two
  batches (200, then 40 after the proxy's upstream-connect error branch changed
  from a panic to closing that client). In all 239 that reached the test body,
  the proxy dropped the reply, the call returned `Indeterminate`, and a retry
  returned the committed result; there were no proxy or logic failures.
- **Not verified stable: the suite.** The one failing run (append, 31.65 s) was
  in the harness before the proxy existed: `connect as migrator (container
  superuser): PoolTimedOut` at the first connection to the container. The
  harness has the same failure mode for every database test (see open items).
- No API or operational verification was performed.

## Not implemented

The persistence layer beyond event append and admission (run creation,
revocation and abort commands, capture accounting, artifact finalization, recovery); replay; API and
authentication; broker; Docker worker; network enforcement; fixture execution;
frontend; target-facing actions.
Multi-tenancy, row-level security, remote runners, policy engines, evidence
signing, outbox, and agents are not M1 scope. Apart from `crates/db`, the M1 protocol and ADR-010 and ADR-011 are design
only, and most test specifications in [testing](../testing.md) are not
implemented. ADR states
are in the [ADR decision map](../adr/README.md).

Ownership integrity requirement: when a run is created, loaded, or referenced
by RunId, the persistence/control-service boundary must verify that the stored
tenant_id and engagement_id match the authorized tenant and engagement
context. A mismatch is an integrity error and must fail closed; it must not be
resolved by comparing Run values with ==.

## Open items

- Cleanup-log pairing does not check `deleted_row_count` against the rows
  actually removed.
- Every database test starts its own container, and the container
  intermittently fails before the test body: `WaitContainer(StartupTimeout)`
  (about 60 s; 3 of 80 earlier lost-commit runs) and `PoolTimedOut` on the
  first connection (about 31.7 s; 1 of 240 later runs, none in the last 40,
  and 1 of 80 earlier runs with no captured message but the same duration).
  Root cause not established; no `PoolTimedOut` has yet been caught with the
  container logs attached. The
  harness now keeps the container's logs when that connection fails; a
  candidate to check against them is that the image's temporary init server
  satisfies the readiness message before the real server listens.
- Event-kind owners for `request_proposed`, `policy_evaluated`, and
  `attempt_interrupted`, and how an operator reconciles accounting that
  ingestion cannot verify, are undecided
  ([ADR-023](../adr/ADR-023-event-ownership-and-scoped-reconciliation.md#pending-decisions)).
- The broker's final permission check must require an active operator, and the
  broker role has no `SELECT` on `operators` yet.
- A revocation command, when written, must take the run authorization lock;
  its race with admission is untested until then.
- Accepted for M1: `NeedsReconciliation` is permanent and means unresolved;
  slot release appends no event.

## Deferred items

| Item | Closed when | Needed before |
|---|---|---|
| Worker-to-ingestion channel | The path by which untrusted worker output reaches bounded ingestion, its authentication, and its trust boundary are specified and reviewed | Gate B |
| Claim transitions and fencing | `execution_claims` updates are forward-only, enforced in the database, and every broker write and Docker call carries a monotonic fencing epoch that a superseded broker incarnation cannot use; specified, reviewed, and tested | Gate B (blocking) |
| Slot release guard | Clearing `deployment_execution_slot.active_attempt_id`, or leaving `recovery_disabled`, is refused unless the claim records the worker stopped or absent and cleanup established; enforced in the database, not only by the coordinator; specified, reviewed, and tested | Gate B (blocking) |
| Scope-model generalization (ADR-014) | Scope beyond a single fixture key — reviewed destination sets with deny rules and scope distance — is specified in versioned policy and reviewed | M2 web/API and recon work |
| Authorization attestation (ADR-022) | The signed attestation format, its derivation from enforced policy and principal facts, and its place in the evidence bundle are specified and reviewed | Evidence export |

Other open design choices and their closure criteria are in the
[M1 protocol](../m1-protocol.md#design-and-verification-boundary).

## Next eligible task

Pure-domain ADR-010 capture accounting. Then run creation with its accounting
row, artifact finalization, recovery, and replay.

Other persistence work, broker/network, fixture execution, and frontend
implementation are not started.

## M0 exit record

- Baseline: `7ce5b0b`.
- Review findings: resolved, except the accepted and deferred items above.
- Blockers: none.
- M0 status: closed.
