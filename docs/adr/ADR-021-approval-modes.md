# ADR-021: Approval Modes Over One Enforced Core

**Status:** Accepted; depends on ADR-014, ADR-015, ADR-018

## Context

NEORAPTOR serves two kinds of use. Companies and consultancies want speed but
need a human in control of risky actions. A bug-bounty researcher, starting with
the project's own author, wants the platform to run a whole assessment inside a
program's scope. Building a separate engine for each would duplicate the
authorization boundary and make the autonomous one the weaker path.

Bug-bounty platforms also set limits. HackerOne's
[Code of Conduct](https://www.hackerone.com/policies/code-of-conduct) (effective
2026-12-10) says automated hackers "must not operate in a fully autonomous
manner" and requires a human to validate every finding before submission.

## Decision

Offer three modes as **policy profiles over one enforced core**. A mode decides
only who approves an action and how much may run before a human looks.

| Mode | Who approves actions | Intended use |
|---|---|---|
| Supervised | A human approves every action | New targets, sensitive systems, first use of a check |
| Hybrid | Actions up to a chosen risk tier run under a standing authorization; higher tiers wait for a human | Default for companies and consultancies |
| Auto | All permitted actions run under a standing authorization until the work or a budget is finished | Authorized bug-bounty programs and owned labs |

**Standing authorization.** A human grants it before a hybrid or auto run. It
fixes the scope, validity window, highest risk tier, request rate, and time and
cost budgets. Risk tiers come from [ADR-002](ADR-002-typed-probes.md). Auto still
has a highest tier: an action above it is skipped and reported, not run.

**In every mode:**

- Scope, destination, and execution-boundary checks are identical
  ([ADR-003](ADR-003-fail-closed-governance.md)).
- The agent proposes. It never approves, changes policy, picks a destination
  outside scope, or holds credentials ([ADR-018](ADR-018-principal-model.md),
  [ADR-020](ADR-020-untrusted-pluggable-agent-runtime.md),
  [ADR-016](ADR-016-credential-custody.md)).
- A human can stop the run at any time.
- Findings stay drafts until a human confirms them, and only a human submits.

**Human review before submission.** Auto mode ends with draft findings, never
with a submission. For each finding the reviewer sees the steps to reproduce, the
captured evidence, the action log, the graph of how it was reached, and the draft
report text, and then chooses one verdict:

| Verdict | Effect |
|---|---|
| Confirm | The finding can be exported for submission or delivery |
| Reject, with a reason | The finding is kept in the run's history and left out of the report |
| Needs more evidence | The finding stays a draft; new checks run only inside the standing authorization |

- Verdicts are given one finding at a time. There is no "confirm all".
- Each verdict records who decided, when, and which version of the finding they
  saw. If its evidence, severity, or text changes, it becomes a draft again.
- The human submits to the program themselves. The platform holds no credentials
  for bug-bounty platforms and has no submit action. The human can record the
  program's reference and answer afterwards.

**Extra conditions for auto mode.** The program's rules are captured in the
policy: in-scope and out-of-scope assets, forbidden test types, rate limit,
required headers, and whether automation is allowed. Auto refuses to start if the
program forbids automation or its answer is unknown. A change in the program's
scope requires a new authorization.

## Consequences

- Auto is not a weaker path. It removes waiting, not checks.
- "Does everything" means discovery, testing, validation, evidence, and a draft
  report. Confirming and submitting stay human, which also protects the
  researcher's standing on the platform.
- Mode and authorization are versioned policy, so each run shows which applied.

## Alternatives considered

- **Separate autonomous and supervised engines:** duplicates the enforcement
  boundary and tends to weaken the autonomous side.
- **An "autonomous" flag on the agent:** puts a trust decision inside the
  untrusted component.
- **Automatic submission:** conflicts with platform rules and sends unverified
  reports to program owners.

## What can change later

Modes, tier thresholds, and budget fields can change through versioned policy.
Three rules do not: a mode never relaxes scope or boundary enforcement, agents
never approve, and the platform never submits.

## References

- [Product direction](../product.md#operating-modes)
- [ADR-014: Declarative, Versioned Policy](ADR-014-declarative-versioned-policy.md)
