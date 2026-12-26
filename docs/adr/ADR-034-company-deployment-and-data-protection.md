# ADR-034: Company Deployment and Data Protection

**Status:** Accepted; the legal points need review by a lawyer before the first contract

## Context

A company must approve the platform before it can use it. Its network, security, legal,
and audit teams each ask different questions, and findings are among the most sensitive
data it has.

## Decision

### Two ways to install

| | Self-hosted | Hosted by us |
|---|---|---|
| Where it runs | Everything in the customer's network | Control plane in the EU; the runner in the customer's network |
| Who can read the data | The customer | The customer; our staff only as described below |
| Connection to us | None required | The runner connects out |
| Updates | Signed files the customer installs | Managed by us |
| Order | First | When a customer needs it |

Both run the same software. A hosted customer gets its own database and signing key
([ADR-012](ADR-012-tenant-hierarchy.md)). It can export everything and move to
self-hosted.

### Network

| Connection | Direction | Needed |
|---|---|---|
| Runner to the control plane, one host, TCP 443 | Out | Hosted only |
| Runner to targets in scope | Out, through the [egress gateway](ADR-030-egress-gateway.md) | Always |
| Control plane to an AI provider | Out, through the [model gateway](ADR-032-ai-model-access.md) | Only if the customer chose one |
| Target to the [callback listener](ADR-029-finding-validation.md#callback-listener) | In, one chosen port | Only for checks that need it |

Test traffic leaves from fixed addresses, so the customer's security team can recognize
it. A company with several networks puts a runner in each.

### People and permissions

People sign in with the company's identity provider (OpenID Connect), which also enforces
its own MFA. Approvals still need a [passkey signature](ADR-018-principal-model.md#signed-approvals).

| Role | Can |
|---|---|
| Administrator | Manage users and company policy; cannot approve tests |
| Lead | Set up an engagement and approve its scope |
| Tester | Run and review work inside an approved engagement |
| Auditor | Read decisions, evidence, and logs |
| Stop only | Stop work |

When policy asks for two approvers, they are two different people. Every sign-in, change,
approval, and data export is logged and can be sent to the company's own log system.

### Data protection

| Situation | Role under the GDPR (expected) |
|---|---|
| Self-hosted, company tests itself | The company is controller. We process nothing unless it sends us data. |
| Hosted, company tests itself | The company is controller; we are processor |
| Consultancy tests its client | The client is controller, the consultancy processor; if hosted, we are its sub-processor |

| Duty | How the design meets it |
|---|---|
| Act only on instructions ([Art. 28](https://gdpr-info.eu/art-28-gdpr/)) | The approved policy is the instruction, and every action is checked against it |
| Collect little | Proofs read the minimum; captures have size limits |
| Name sub-processors | A published list; 30 days' notice of a change, with a right to object |
| Report a breach without undue delay ([Art. 33](https://gdpr-info.eu/art-33-gdpr/)) | We commit to 24 hours, so the customer can meet its 72 |
| Delete | [Retention periods](ADR-025-run-learning-and-data-retention.md#6-retention), with a record of each deletion |
| Keep data in the EU | Storage, backups, support, and AI processing. Another region only if the customer chooses it. |

**Our staff have no standing access.** For support, the customer grants one named person
access for a limited time, and sees what that person opened.

### Contract documents

- Licence or service agreement, with support terms and liability.
- Data processing agreement with the sub-processor list, when we process data.
- Testing authorization for each engagement ([ADR-033](ADR-033-engagement-setup.md#2-prove-the-permission)).
- Security annex: controls, breach notice, exit, and deletion.
- For financial customers, the terms required by
  [DORA Article 30](https://www.digital-operational-resilience-act.com/Article_30.html),
  such as data locations, audit rights, and an exit plan.

### Rules to confirm before the first sale

| Rule | Why it matters |
|---|---|
| [Cyber Resilience Act](https://digital-strategy.ec.europa.eu/en/policies/cyber-resilience-act) | Likely covers software we sell. Reporting duties apply since 11 September 2026, the rest from 11 December 2027. Needs a component list, signed releases, and a vulnerability process. |
| AI Act | Security testing is not listed as a [high-risk area](https://artificialintelligenceact.eu/annex/3/). AI-written report text may need a [label](https://artificialintelligenceact.eu/article/50/). |
| NIS2 | Customers must check their suppliers, and a hosted service may be covered itself |
| DORA | Adds contract terms, and conditions for testers in [threat-led tests](https://www.digital-operational-resilience-act.com/Article_27.html) |
| Licence and insurance | The repository has no licence yet, and testing needs professional liability cover |

## Consequences

- Self-hosting first means the least data for us to protect and the fewest legal duties.
  It also makes support harder, because we cannot see the customer's system.
- Hosting is a separate commitment: on-call staff, backups, and an external audit.
- No certification is claimed until an independent auditor has issued it.

## Alternatives considered

- **Hosted only, shared by all customers:** better for many small customers with
  low-risk targets, because one system is cheaper to run.

## References

- [ADR-013: Control Plane and Execution Plane Separation](ADR-013-control-and-execution-plane-separation.md)
- [ADR-017: Evidence Format](ADR-017-evidence-format.md)
