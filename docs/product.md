# Product Direction

**Audience:** everyone. **Scope:** who NEORAPTOR is for, the problem it addresses, and the hypotheses to validate. This is direction, not current capability or permission; those are in [status](plan/STATUS.md) and [milestones](plan/INDEX.md).

## Strategy

**Vision:** become a trusted platform for AI-assisted offensive security, covering web and API, source code, networks, Active Directory, containers, and cloud, and growing toward enterprise-scale continuous assessment. Web and API come first because the first user needs them and the other surfaces reuse what they build. The order and shared design are in [ADR-035](adr/ADR-035-attack-surface-coverage.md).

**Basis of competition (hypothesis):** NEORAPTOR leads with governance: scope enforced in code outside the model, and verifiable proof of what was authorized and done. Buyers choose it for that trust.

**Capability ambition:** governance is the reason to choose NEORAPTOR, not an excuse for weaker testing. The goal is to match and then exceed leading tools at finding and proving real vulnerabilities, with fewer false positives. Progress is measured on sealed lab targets, not asserted.

**Initial wedge:** a self-hosted workspace that turns an authorized web/API assessment into a reviewer-acceptable evidence pack and report draft, while keeping every action, including later AI-proposed actions, within approved scope.

**First user:** the project's author, using manual work and the auto level for authorized bug-bounty research. This tests the product on real programs before customers depend on it.

**Beachhead:** security consultancies and selected design partners. Small and medium-sized consultancies are a beachhead, not the market ceiling.

**Expansion path:** design partners -> consultancies/MSSPs -> mid-market -> enterprise.

**Long-term ambition:** serve enterprises, regulated industries, global consultancies, and MSSPs, and establish a strong position in AI-assisted offensive security. This is an objective, not a claim of current position. The architecture decisions that keep this expansion from requiring a rewrite, and their dispositions, are recorded in [ADR-012 through ADR-020](adr/README.md).

**Not built yet:** multi-tenant SaaS, cloud/AD/Kubernetes testing, a marketplace, custom models, a full UI, and continuous production assessment.

## Design commitments

What we build, and what each choice means for the user. These are commitments, not
current capability; the state of each is in the [decision map](adr/README.md).

| Commitment | What it means | Rules |
|---|---|---|
| Scope is enforced outside the AI | All target traffic leaves through one gateway. It is closed by default and checks scope on every request. | [ADR-030](adr/ADR-030-egress-gateway.md) |
| Agents get no open shell | An agent submits structured requests from a reviewed catalog. Code it writes runs only in a sealed sandbox behind the gateway. It cannot approve, change policy, or see a credential. | [ADR-020](adr/ADR-020-untrusted-pluggable-agent-runtime.md) |
| No service holds every key | Separate services, each with its own database role. Only the broker can reach Docker. | [M1 protocol](m1-protocol.md#per-service-database-roles-and-table-privileges) |
| A company rule cannot be loosened | Company, engagement, and run rules combine, and a lower layer can only be stricter. | [ADR-014](adr/ADR-014-declarative-versioned-policy.md#policy-layers) |
| More agents never means more traffic | All agents share one request budget per target. | [ADR-030](adr/ADR-030-egress-gateway.md#request-budgets) |
| Every request is on record | The gateway stores a request before sending it. If it cannot store it, it does not send it. | [ADR-030](adr/ADR-030-egress-gateway.md#record-of-what-was-sent) |
| Findings are proven by code, not by AI | A validator repeats the proof and runs a negative control. Then a human decides. | [ADR-029](adr/ADR-029-finding-validation.md) |
| Only people approve | An agent or service account can never approve. From M4, the person signs each approval. | [ADR-018](adr/ADR-018-principal-model.md) |
| Evidence can be checked offline | A signed bundle and a separate verifier show whether signed history was changed or removed. | [ADR-017](adr/ADR-017-evidence-format.md) |
| Target data stays in its engagement | Models and plans see aliases instead of real names. No model is trained on customer data. | [ADR-025](adr/ADR-025-run-learning-and-data-retention.md) |
| You choose which AI sees the data | Each engagement names the models allowed, including none or only a local one. | [ADR-032](adr/ADR-032-ai-model-access.md) |
| We cannot read customer data by default | Self-hosted first. If we host, staff access is granted by the customer, for a limited time. | [ADR-034](adr/ADR-034-company-deployment-and-data-protection.md) |
| Runs on your own machine | One Linux host and PostgreSQL are enough. In a customer's network, the runner only connects outward. | [ADR-013](adr/ADR-013-control-and-execution-plane-separation.md) |

## Customer and problem

Target users in the beachhead are security consultancies and internal application-security teams performing supervised web/API assessments. This is a hypothesis, not validated market research.

These teams need to conduct authorized assessments while keeping humans responsible for scope, execution supervision, finding acceptance, and delivery. The product problem to validate is whether the work of authorizing actions, supervising execution, validating evidence, and producing reviewable results can be reduced without weakening control or evidence quality.

## Vision and intended workflow

NEORAPTOR's long-term vision is to help security teams conduct continuous, authorized adversarial assessments through governed AI orchestration, reviewable findings supported by an evidence trail, and an execution-to-remediation evidence trail.

The intended customer workflow is:

```text
Engagement and authorization
  -> application discovery/modeling
  -> approved test planning
  -> restricted execution
  -> finding validation
  -> human review and reporting
  -> remediation and retest
```

The workflow is a product destination, not a statement of current capability or permission. Future planning and execution remain bounded by explicit authorization, supported actions, human review requirements, and security/reliability gates.

The intended progression is from controlled, explicitly authorized execution, to AI proposing plans over reviewed supported actions, and later to bounded adaptive assessment that adjusts its next proposal based on validated results. AI does not grant permission, alter policy, or expand the approved action set. More agents are not a success metric; customer outcomes, execution control, and evidence quality are.

### Ways of working

- **Manual:** a person does the testing, through the same scope checks and records. No AI is needed.
- **Assisted:** the AI does the testing. One setting decides when it must ask a person first:

| Level | When the AI asks | For |
|---|---|---|
| Supervised | Every time | New or sensitive targets |
| Hybrid | For risky actions | The default for companies |
| Auto | Never, inside the authorized scope | Bug-bounty programs that allow automation, and owned labs |

Scope enforcement is always the same. The platform always stops at draft findings: a human reviews the evidence, logs, graphs, and report, confirms or rejects each finding, and does the submission. The rules are in [ADR-021](adr/ADR-021-approval-modes.md).

### Capability directions

Long-term directions, each subject to demonstrated value,
separate authorization, and security/reliability review, include:

- web/API and business-logic assessment, with source code review;
- network services, Active Directory, and pivoting;
- containers, Kubernetes, identity, and cloud assessment;
- [optional capabilities](adr/ADR-035-attack-surface-coverage.md#optional-capabilities) that need equipment or a specialist, such as Wi-Fi, mobile, and industrial systems;
- network topology, routing, segmentation, and management-plane validation;
- evidence-backed cross-layer investigation;
- [reporting](adr/ADR-026-assessment-report.md), remediation, and retest;
- [live views](adr/ADR-027-live-run-visualization.md) that improve understanding and review;
- [learning from every reviewed run](adr/ADR-025-run-learning-and-data-retention.md), measured on sealed labs, without reusing customer data.

These are product directions, not M1 requirements, approved capabilities, or
execution permissions. Do not design a separate speculative architecture for
each track or expand current execution scope in anticipation of them.

## Differentiation hypotheses

The differentiation hypothesis is that NEORAPTOR can reduce human effort to authorize, supervise, validate, and deliver assessments while preserving execution control and evidence quality.

Scope checks and parallel agents are becoming common, so neither is enough on its own.
The expected difference is that a security, legal, or audit team can approve the tool and
check its work without trusting the AI or us.

Supporting hypotheses to validate:

- Enforcing authorization in code outside the model, rather than through model
  prompts, yields provable scope compliance that buyers value.
- A verifiable [authorization attestation](adr/ADR-022-authorization-attestation.md)
  that distinguishes an authorized run from an attack is a capability buyers
  and their vendors want.
- One enforced core serving [manual and assisted work](#ways-of-working) broadens usage
  without weakening control.

Validate differentiation through customer interviews and supervised pilots,
comparing measured outcomes with each team's existing workflow and preserving
the limitations of those comparisons.

## Measurable customer outcomes

Establish baselines before setting targets. For each supervised engagement, consider measuring:

- operator time spent defining/reviewing authorization, supervising actions,
  validating findings (including human review), and preparing delivery;
- time to useful results: elapsed time from approved engagement to reviewable
  results, separated by workflow stage;
- proportion of proposed actions with an explicit authorization decision and traceable execution result;
- evidence completeness, provenance links, and the share of findings accepted, rejected, or left inconclusive by human reviewers;
- report preparation effort and the proportion of accepted findings linked to remediation and a recorded retest result;
- finding quality, including reviewer-confirmed validity and
  traceability to evidence;
- assessment cost, operational reliability, and customer workflow outcomes.

Measures should not confuse completed planned checks with vulnerability-discovery coverage, or faster execution with better assessment quality. Targets should be set only after baselines and customer validation.

## Non-goals and boundaries

- M1 is a restricted local-fixture foundation, not the complete product.
- Long-term goals do not grant current target permissions. Each milestone defines its own allowed capability and exclusions.
- AI suggestions are proposals, not authorization or execution permission. At the auto level a human authorizes the scope and limits before the run and confirms findings after it.
- NEORAPTOR does not promise complete vulnerability coverage, production safety, tamper-proof audit, exactly-once target execution, or full visibility into model-internal reasoning.
- The product is not intended to replace operator judgment, legal authorization, or independent human review of consequential findings.
- No comparative superiority claim is made without comparative evidence.

## Assumptions to validate

1. The initial customer groups experience material effort in authorization, supervision, validation, and delivery.
2. They will trust an orchestration system when execution is constrained and evidence is independently reviewable.
3. The proposed evidence-to-remediation-to-retest trail fits their existing workflows and tools.
4. The reduction in operator effort is meaningful without increasing false positives, missed findings, operational risk, or review burden.
5. Continuous assessment is valuable to these customers and can be introduced with suitable authorization renewal and change controls.

Validate these assumptions through interviews, workflow observation, and supervised pilots before treating them as market facts or expanding execution scope.
