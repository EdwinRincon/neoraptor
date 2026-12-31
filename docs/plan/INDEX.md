# Product and Engineering Milestones

**Audience:** anyone planning or authorizing work. **Scope:** what each milestone permits, requires, and excludes. Milestones are gates, not dates or version numbers.

**Current milestone: M1, Gate B.** M0 and M1 Gate A are closed. Progress is in [STATUS.md](STATUS.md).

Milestones are sequential unless a later decision records a justified dependency change:

```text
M0 -> M1 -> M2 -> P1 -> M3 -> S1 -> M4 -> S2 -> S3 -> S4 -> optional capabilities
                                    M4 -> M5
```

Finishing a design milestone does not mean its implementation or safeguards are ready. Keep design readiness, domain/storage implementation readiness, broker/network implementation readiness, controlled fixture execution readiness, and full acceptance as separate gates. Passing one gate does not grant permissions at another. No milestone grants permissions beyond its explicit scope below. Do not autonomously skip gates or start the next milestone.

## Roadmap overview

Milestone gates and the design decisions tied to them, in dependency order. Evidence is in [STATUS.md](STATUS.md); ADR states are in the [ADR decision map](../adr/README.md).

| Order | Scope | Item | Status | Depends on |
|---|---|---|---|---|
| 1 | M1 Gate A | Pure Rust domain slice, including the ADR-018 approving-principal id on approvals | Implemented and tested — see [STATUS.md](STATUS.md#implemented-and-verified) | — |
| 2 | M1 Gate A | Per-service database roles | Implemented and tested — see [STATUS.md](STATUS.md#implemented-and-verified) | — |
| 3 | M1 Gate A | ADR-010 pure-domain capture accounting | Implemented and tested — see [STATUS.md](STATUS.md#implemented-and-verified) | — |
| 4 | M1 Gate A | Persistence and migrations | Implemented and tested — see [STATUS.md](STATUS.md#implemented-and-verified) | — |
| 5 | M1 Gate B | Slot release guard; claim fencing (database part); launch authorization; worker-to-ingestion channel (design) | The first three implemented and tested; the channel design is approved — see [deferred items](STATUS.md#deferred-items) | — |
| 6 | M1 Gate B | Broker and network enforcement | In progress; see [status](STATUS.md) | Item 5 reviewed; separate authorization |
| 7 | M1 Gate C | Controlled fixture execution | Blocked | Gate B complete |
| 8 | M1 Gate D | Full M1 acceptance, including frontend | Blocked | Gate C complete |
| 9 | [ADR-014](../adr/ADR-014-declarative-versioned-policy.md) | Scope-model generalization beyond a single fixture key | Deferred | M1 core |
| 10 | [ADR-015](../adr/ADR-015-typed-action-contracts.md) | Risk tier on typed actions | Merged into ADR-002; deferred | Item 9 |
| 11 | [ADR-021](../adr/ADR-021-approval-modes.md) | Manual and assisted work, with approval levels, over one enforced core | Decided; not started | Items 9, 10, ADR-018 |
| 12 | [ADR-017](../adr/ADR-017-evidence-format.md) | Evidence signing, bundle, offline verifier | Deferred | M1 event/artifact work |
| 13 | [ADR-022](../adr/ADR-022-authorization-attestation.md) | Authorization attestation | Proposed | Item 12; ADR-018 |
| 14 | M2 | Curated web/API lab assessment, findings, report, retest | Entry gated on M1 exit | Items 1–8 |
| 15 | M3 | Governed AI planning; assisted work at every level | Entry gated on M2 exit | Item 14; items 10, 11 |
| 16 | M4 | Authorized non-lab pilots, including the author's bug-bounty research at the auto level | Entry gated on M3 exit | Item 15 |
| 17 | M5 | Continuous assessment and integrations | Entry gated on M4 exit | Item 16 |
| 18 | [ADR-025](../adr/ADR-025-run-learning-and-data-retention.md) | Learning from reviewed runs; aliases; retention | Decided; not started | Aliases, verdicts, and lessons: part of M2. Sealed labs: M2 exit. Retention: before P1 |
| 19 | [ADR-026](../adr/ADR-026-assessment-report.md) | Assessment report | Decided; not started | Part of M2 |
| 20 | [ADR-027](../adr/ADR-027-live-run-visualization.md) | Live run view: run flow, attack path, asset map | Decided; not started | Item 8; part of M2 |
| 21 | [ADR-030](../adr/ADR-030-egress-gateway.md) | Egress gateway: scope checked on every request | Decided; not started | Item 9; before any M2 target beyond the fixture |
| 22 | [ADR-029](../adr/ADR-029-finding-validation.md) | Finding validation | Decided; not started | Item 21; part of M2 |
| 23 | [ADR-018](../adr/ADR-018-principal-model.md#signed-approvals) | Approvals signed by the operator, verified by the broker | Decided; not started | Item 6; before M4 |
| 24 | [ADR-035](../adr/ADR-035-attack-surface-coverage.md) | Surfaces beyond web/API, in four tracks, then optional capabilities | Decided; not started | Destination kinds: with item 9. Tracks: M3 exit |
| 25 | [ADR-036](../adr/ADR-036-assessment-engine.md) | Assessment engine: attack graph, scheduler, workbench | Decided; not started | Graph: part of M2. The rest: M3 |

Items 1–8 follow the milestone gates below. Items 9–13 and 18–25 are sequenced by dependency; none of them authorizes skipping a gate.

### Build order

**One complete path first, then more of everything.** Every part is tried early on one
real case, so a design mistake is found while it is cheap to fix.

| Step | Work | Why here |
|---|---|---|
| 1 | M1 Gates B, C, and D | Everything later runs through the broker |
| 2 | Baseline: a plain AI agent on our own isolated labs, kept outside the product. After Gate C; can overlap Gate D | Gives the number the engine must beat, and shows which actions the catalog needs first |
| 3 | M2: policy with destination kinds and risk tiers | Adding them later would change the meaning of stored policies |
| 4 | M2: egress gateway and credential custody | Every check depends on both |
| 5 | M2: one flaw type, broken access control, from discovery to report | First full proof of the product, on a flaw that matters for bug bounty |
| 6 | M2: attack graph, more flaw types, lessons, live view | Widens what step 5 proved |
| 7 | P1: the author's manual work on real programs | Real feedback before any AI depends on the design |
| 8 | M3: scheduler, then workbench, then parallel agents | Each is measured against step 2 before the next starts |
| 9 | S1, then M4 pilots | Source code helps web findings, and needs no new network access |
| 10 | S2, S3, S4, then optional capabilities | Each plugs into a measured engine |

M5 starts after M4 and can overlap step 10.

**Read before starting.** These decisions bind the work in each milestone:

| Work | Decisions |
|---|---|
| Any API endpoint | [ADR-019](../adr/ADR-019-api-first-integration-surface.md): contract before code |
| Any new service, worker, agent, check, or client | [ADR-031](../adr/ADR-031-implementation-languages.md): which language, and why |
| M1 Gate A | ADR-001, 002, 003, 005, 008 to 012, 018, 023, 024, 028 |
| M1 Gates B and C | ADR-003, 004, 005, 006, 010, 013, 028 |
| M1 Gate D | ADR-019, and the [frontend contract](../frontend.md) |
| M2 | ADR-002 (risk tier), 014, 016, 021, 025, 026, 027, 029, 030, 033 (discovery), 035 (destinations), 036 (attack graph) |
| P1 | ADR-016, 021, 025 (retention), 030, 033 |
| M3 | ADR-016, 020, 021, 025, 029, 030, 032, 036 |
| S1 to S4, optional capabilities | ADR-035, 036, and those of M3 |
| M4 | ADR-016, 017, 018, 021, 022, 025, 030, 032, 033, 034 |

## Proposed 90-day plan

**Status:** Proposed. Week ranges are targets, not commitments. A deliverable starts only when its gate is met and the task is separately authorized. If a gate is not met, the deliverable moves; the gate does not. Web/API workflow implementation is not scheduled in this window; it requires M1 exit and M2 entry criteria.

| Weeks | Deliverable | Gate |
|---|---|---|
| 1–3 | 10–15 customer interviews; recruit 1–2 design partners; record each partner's baseline using the [measurable customer outcomes](../product.md#measurable-customer-outcomes). | M0: non-executing research permitted by M0 exclusions |
| 1–4 | Resolve M0 review findings; protocol and schema review; M0 exit review. | M0 exit |
| 3–6 | Pure-domain slices, then migrations, event append, admission, and capture accounting with isolated PostgreSQL tests. | M1 gate A |
| 6–9 | Broker and network enforcement with non-targeting tests. | M1 gate B |
| 9–12 | Dedicated fixture tests on the selected host; authenticated UI over the API. | M1 gates C and D |
| 12–13 | Design-partner review of M1 evidence output; go/no-go. After a go decision only, draft M2 entry inputs: curated lab inventory, check catalog, and finding criteria. | M1 exit; M2 entry criteria |

**Go:** at least one design partner commits in writing to an M2 lab pilot, at least one partner baseline is recorded, and evidence for each completed M1 gate, including negative authorization and network tests, is recorded in [STATUS.md](STATUS.md).

**No-go:** no committed design partner after 15 interviews, or partners report that existing tools are sufficient.

## M0 — Reconciled design baseline

**Purpose:** Agree on product destination, milestone boundaries, and a coherent design baseline before building the first workflow.

**Entry criteria**
- The repository baseline is identified as a scaffold.
- The current architecture, domain-model, security, and runtime proposals are available for reconciliation.

**Design exit criteria**
- Product hypotheses and the long-term workflow are recorded separately from milestone permissions.
- Roadmap gates, dependencies, exclusions, and current status are recorded.
- The four technical contracts use consistent concepts and do not claim unverified implementation or guarantees.
- Review is bounded to requirements governing the M1 slice; unresolved M1 design choices have explicit closure criteria.
- The canonical [M1 deployment and execution protocol](../m1-protocol.md) and its proposed [database schema](../../crates/db/schema.dbml) have been reviewed for consistency with the M1 contracts.
- Public entry-point documentation describes the actual scaffold and selected design without claiming nonexistent implementation.

**Required evidence**
- Reviewed product and next-slice contracts, a reviewed canonical M1 protocol/schema, a recorded list of decisions/blockers, and verified repository facts.
- M0 does not require execution tests for a feature that has not been implemented.

**Exclusions**
- No application implementation, expansion of target permissions, or declaration of product-market fit.
- Non-executing customer research and future-capability design may proceed in parallel when clearly labeled as hypotheses/proposals and when they do not grant current permissions.

## M1 — Restricted local HTTP observation, authorization, evidence, recovery

**Purpose:** Deliver the first narrowly scoped, end-to-end implementation foundation.

**Entry criteria**
- For general M1 implementation, M0 exits. Domain/storage work may use its separate readiness gate below without treating M0 as complete; each implementation task still requires explicit authorization and scope.
- **Design readiness before implementation:** Review the selected [M1 protocol](../m1-protocol.md) and schema, then close the design decisions applicable to the intended implementation gate with explicit assumptions and failure behavior. Selection alone is not implementation readiness.
- Review proposed test specifications with the design before implementation; passing execution tests are not required before those tests can be implemented and run.

**Separate readiness gates**

A. **Domain/storage implementation readiness**
- Review request/policy/configuration identity, exact approval binding, event ordering, artifact lifecycle/completeness/accounting semantics, and admission/idempotency transaction rules.
- Review proposed domain and isolated PostgreSQL tests for those invariants.
- Permits pure domain implementation, migrations/repositories in a separately authorized task, unit tests, and isolated database integration tests.
- Does not permit Docker worker launch, fixture calls, or target-facing execution.

B. **Broker/network implementation readiness**
- Review broker identity/privilege boundaries, claim and transition protocol, supported deployment compatibility target, network enforcement specification, worker ownership, cancellation, and deadlines.
- Permits broker/network implementation and non-targeting tests in a separately authorized task.
- Does not itself enable fixture execution.

C. **Controlled fixture execution readiness**
- Requires the relevant safeguards to be implemented and inspected on the selected host, with representative negative network tests and recovery/cleanup verified.
- Permits only the dedicated fixture tests under the fixed M1 request and authorization model.
- A complete SvelteKit interface is not a prerequisite; an authenticated integration-test client may exercise the backend.

D. **Full M1 acceptance**
- Requires reviewed backend, failure/recovery, evidence, network, and frontend acceptance evidence, including authenticated access, bounded synchronization, stream-expiry behavior, readiness reporting, and inert artifact rendering.
- Passing acceptance tests are completion evidence, not prerequisites for implementing or running those tests.
- A completed implementation-readiness gate does not imply controlled fixture or full M1 acceptance readiness.

**Exclusions**
- No arbitrary URLs or shell commands, public targets, exploitation, brute force, credential attacks, lateral movement, redirects, automatic target-facing retries, autonomous planning, or multi-agent orchestration.
- A successful HTTP observation is not a confirmed vulnerability. M1 is not the whole product.

## M2 — Curated web/API lab assessment, findings, report, and retest

**Purpose:** Expand from one fixture check to a curated, controlled lab workflow with reviewable findings and delivery.

**Entry criteria**
- M1 exits with evidence for its authorization, isolation, recovery, evidence, and shutdown gates.
- A curated lab inventory, supported check catalog, data-handling rules, and check-specific finding criteria are reviewed.

**Exit criteria**
- Supported discovery/modeling and approved checks operate only against explicitly authorized lab targets.
- Findings distinguish observed facts from conclusions, support inconclusive outcomes, and receive human review.
- The report meets [ADR-026](../adr/ADR-026-assessment-report.md), and the live view passes the acceptance tests in [ADR-027](../adr/ADR-027-live-run-visualization.md#acceptance-tests).
- Manual work goes through the egress gateway, and policy layers combine as in [ADR-014](../adr/ADR-014-declarative-versioned-policy.md#policy-layers).
- Verdicts produce lessons, and one lesson set has been compared on sealed labs ([ADR-025](../adr/ADR-025-run-learning-and-data-retention.md)).
- Lab boundaries, failures, duplicate behavior, and retest semantics have acceptance evidence.

**Required evidence**
- Test results across the curated lab, reviewer assessment of finding quality/report traceability, and documented remediation/retest examples.

**Exclusions**
- No unreviewed public targets, autonomous scope expansion, or production pilot permissions.

## P1 — Personal manual work on real programs

**Purpose:** Let the author use the product on real bug-bounty programs, by hand and without AI.

**Entry criteria**
- M2 exits.
- The program's rules are imported and approved, permission is recorded ([ADR-033](../adr/ADR-033-engagement-setup.md)), and data is deleted on schedule ([ADR-025](../adr/ADR-025-run-learning-and-data-retention.md)).
- The stop control and the refusal of out-of-scope requests are tested on a lab.
- The author authorizes each program separately.

**Exit criteria and evidence**
- One program tested with no request out of scope, and a report a person could submit.
- What slowed the work down is recorded and used to order M3.

**Exclusions**
- No AI, no automated checks, and no customer targets.

## M3 — Governed AI planning over supported actions

**Purpose:** Build the [assessment engine](../adr/ADR-036-assessment-engine.md): AI proposes, code schedules, limits, and proves.

**Entry criteria**
- P1 exits, and the plain-agent baseline is recorded; action schemas, policy enforcement points, and human approval requirements are stable and reviewed.

**Exit criteria**
- AI plans remain proposals and cannot grant authorization, change policy, redefine destinations, or bypass execution-time checks.
- A bounded, result-driven lab loop selects a next proposal based on recorded and validated outcomes, using explicit step-count, elapsed-time, cost, and supported-capability budgets.
- Several agents work in parallel within one shared request budget, and a claim from one agent never supports a finding ([ADR-020](../adr/ADR-020-untrusted-pluggable-agent-runtime.md)).
- The engine beats the plain-agent baseline on sealed labs, and each part passes [its comparison](../adr/ADR-036-assessment-engine.md#proof-that-it-is-worth-its-complexity).
- Plan rationale, selected supported actions, policy decisions, and results are operator-visible and reviewable.
- Evaluation covers policy-violating proposals, untrusted target/tool content, unsupported actions, and plan quality; failures fail closed.

**Required evidence**
- Recorded evaluation results, security review of authority boundaries, and operator review of representative plans and evidence links.

**Exclusions**
- No self-authorizing execution, agent-written code outside the workbench, unbounded loops, or widening of scope or risk tier by an agent. Agent count is not a success criterion.

## M4 — Authorized non-lab pilots

**Purpose:** Validate the product on explicitly authorized targets outside the curated lab: client pilots at the supervised or hybrid level, and the author's own bug-bounty research at the auto level.

**Entry criteria**
- M3 exits.
- Separate security, legal/authorization, privacy/data-handling, operational-readiness, incident-response, and customer approval gates are satisfied for each pilot.
- Target resolution, egress enforcement, revocation, retention, support, and rollback procedures are reviewed for the specific deployment.
- The [legal points](../adr/ADR-034-company-deployment-and-data-protection.md#rules-to-confirm-before-the-first-sale) are reviewed before a customer contract.
- The auto level on a real program additionally requires: a completed auto run on the lab with no out-of-scope request, a completed hybrid run on a non-lab target, a tested stop control, and program rules that allow automation.

**Exit criteria**
- Each pilot remains within its separately approved scope and produces reviewable execution and evidence records.
- Operators can stop work and investigate known/unknown outcomes.
- Pilot outcomes, customer feedback, incidents, and measured workflow outcomes are reviewed before further expansion.

**Required evidence**
- Per-pilot authorization and gate records, execution/evidence review, incident and reliability results, and customer feedback.

**Exclusions**
- M4 does not create general permission to test third parties. Client pilots do not use the auto level, and nothing is submitted to a program without human confirmation.

## M5 — Continuous assessment, integrations, remediation verification

**Purpose:** Support recurring authorized workflows and connect evidence to customer systems and remediation/retest processes.

**Entry criteria**
- M4 pilot evidence demonstrates customer value and acceptable risk.
- Recurrence, authorization renewal/revocation, integration data flows, access control, and operational support are separately designed and reviewed.

**Exit criteria**
- Recurring work honors renewed scope and policy changes; integrations preserve authorization and evidence provenance.
- Remediation and retest status is traceable, reviewable, and correctly distinguished from assessment coverage.
- Reliability, security, privacy, and customer-outcome evidence supports the intended deployment model.

**Required evidence**
- Operational/security reviews, integration acceptance evidence, customer-validated outcomes, and demonstrated renewal/revocation behavior.

**Exclusions**
- No unbounded continuous execution or automatic permission renewal.

## S1 to S4 and optional capabilities — More attack surfaces

**Purpose:** Add the surfaces and capabilities of [ADR-035](../adr/ADR-035-attack-surface-coverage.md) to the same core.

**Entry criteria**
- M3 exits, and S3 also needs S2.
- The surface has its own threat model, policy rules, validators, labs, and acceptance tests, reviewed before code.

**Exit criteria and evidence**
- Its checks solve sealed labs that were not used to build them, with no request out of scope.
- Real targets additionally pass the M4 gate for that surface.

**Exclusions**
- No capability is enabled for an engagement that does not allow it.

The technical contracts are listed in the [README](../../README.md#documentation).