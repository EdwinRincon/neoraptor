# ADR-021: Approval Levels Over One Enforced Core

**Status:** Accepted; depends on ADR-002, ADR-014, ADR-018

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

A person works in one of two ways, over **one enforced core**:

- **Manual:** the person tests. Their own browser or tool sends its traffic through the
  [egress gateway](ADR-030-egress-gateway.md), so scope, budgets, evidence, and the
  report work the same. No AI is needed. The gateway cannot tell what a hand-written
  request is meant to do, so forbidden test types stay the tester's responsibility.
- **Assisted:** the AI proposes actions. One policy value, the highest risk tier that runs
  without asking, decides which of them wait for a person.

That value has three named levels. They are names for a setting, not separate modes in
the code:

| Level | Runs without asking | Intended use |
|---|---|---|
| Supervised | Nothing | New targets, sensitive systems, first use of a check |
| Hybrid | Low-risk tiers | Default for companies and consultancies |
| Auto | Every tier the policy allows | Authorized bug-bounty programs and owned labs |

An action above the highest tier the policy allows never runs at any level. It is skipped
and reported. Risk tiers come from [ADR-002](ADR-002-typed-probes.md).

**Standing authorization.** A human grants it before a manual session or an assisted run
that does not ask every time. It fixes the scope, validity window, both risk tiers,
request rate, and time and cost budgets.

**In both ways, at every level:**

- Scope, destination, and execution-boundary checks are identical
  ([ADR-003](ADR-003-fail-closed-governance.md)).
- The agent proposes. It never approves, changes policy, picks a destination
  outside scope, or holds credentials ([ADR-018](ADR-018-principal-model.md),
  [ADR-020](ADR-020-untrusted-pluggable-agent-runtime.md),
  [ADR-016](ADR-016-credential-custody.md)).
- A human can stop the run at any time.
- Findings stay drafts until a human confirms them, and only a human submits.

**Human review before submission.** A run ends with draft findings, never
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

**Bug-bounty programs.** The program's rules are [imported](ADR-033-engagement-setup.md) into the
policy: in-scope and out-of-scope assets, forbidden test types, rate limit,
required headers, and whether automation is allowed. An assisted run
refuses to start if the program forbids automation or its answer is unknown; manual
work stays possible. A change in the program's
scope requires a new authorization.

## Consequences

- Auto is not a weaker path. It removes waiting, not checks.
- "Does everything" means discovery, testing, validation, evidence, and a draft
  report. Confirming and submitting stay human, which also protects the
  researcher's standing on the platform.
- The level and authorization are versioned policy, so each run shows which applied.
- Reviewing findings one by one takes time. [Validation](ADR-029-finding-validation.md)
  runs first, and proven findings are shown before inconclusive ones.

## What can change later

Levels, tier thresholds, and budget fields can change through versioned policy.
Three rules do not: a level never relaxes scope or boundary enforcement, agents
never approve, and the platform never submits.

## References

- [Product direction](../product.md#ways-of-working)
- [ADR-014: Declarative, Versioned Policy](ADR-014-declarative-versioned-policy.md)
