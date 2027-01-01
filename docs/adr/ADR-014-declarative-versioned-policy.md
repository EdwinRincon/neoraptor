# ADR-014: Declarative, Versioned Policy

**Status:** Deferred — not implemented in M1; M1 keeps the Rust `ScopePolicy`

## Context

M1 policy is an immutable `ScopePolicy` revision evaluated by Rust domain code.
Reusable policy templates, per-engagement scope, delegated approval, and audit
review require policy that can be stored, versioned, inspected, and analyzed
independently of the application binary.

## Decision

Express authorization policy as declarative, schema-versioned data evaluated
by our own pure Rust function, with no policy engine or policy language. Each evaluation records the exact policy revision
and inputs it used, consistent with
[ADR-003](ADR-003-fail-closed-governance.md). Policy cannot be modified by
agent output.

This representation is the intended home for scope beyond a single fixture key
(for example reviewed destination sets with deny rules and scope distance) and
for the approval levels of
[ADR-021](ADR-021-approval-modes.md), including the standing-authorization
envelope they evaluate against. Those remain deferred design
work; M1 keeps the Rust `ScopePolicy`.

The rules are a short, fixed list, so data is enough:

| Rule | Example |
|---|---|
| Allowed destinations | `*.example.com`, `203.0.113.0/24` |
| Excluded destinations | `payments.example.com` |
| Forbidden test types | denial of service |
| Protected operations | on an allowed host: delete the test account, change its password or login method, pay, send mail to real people |
| Highest risk tier allowed | tier 3; anything above never runs |
| Highest risk tier that runs without asking | tier 1; set by the [level](ADR-021-approval-modes.md) |
| Rate, time, and cost budgets | 5 requests per second to one host |
| Validity window | start and end |
| AI models that may see the data | [none](ADR-032-ai-model-access.md) |
| Testing hours | 22:00 to 06:00 in the target's time zone |
| Approvers needed per risk tier | two different people for the highest tier |

Every destination has a [kind](ADR-035-attack-surface-coverage.md#destinations), such as a
domain name or a cloud account. An exclusion always beats an allowance. A destination or rule that nothing matches is
denied. An unknown rule makes the whole policy invalid.

`example.com` matches only that name. `*.example.com` matches every name below it, but not
`example.com` itself.

**Protected operations** exist because scope alone does not prevent harm: an
agent on an allowed host could delete its own test account or change the login method, and
then nobody can log in and the run cannot continue.
The person who sets up the engagement confirms the host, method, and path of each one. What
the gateway cannot classify [counts as a change](ADR-036-assessment-engine.md#4-workbench-agents-may-write-code).

### Policy layers

A company sets rules that no project can loosen. Policy has three layers: **company**,
**engagement**, and **run**. A lower layer can only make the result stricter:

| Rule | How layers combine |
|---|---|
| Allowed destinations, AI models, validity, testing hours | Only what every layer allows |
| Exclusions, forbidden test types, and protected operations | Everything any layer lists |
| Budgets and both risk tiers | The lowest value |
| Approvers needed | The highest value |

A layer that says nothing about a rule leaves it to the others, but a destination or an
AI model must be allowed by at least one layer. Each decision records the revision of every layer it used.
A stricter company rule applies to running work at its next check. A single researcher
needs only the engagement and run layers.

## Consequences

- `ScopePolicy` grows new typed fields in versioned revisions; M1 records stay valid.
- Any evaluation error is a denial.
- Because the evaluator is a security boundary of our own, property tests must show
  that adding an exclusion or a layer never allows more, and that the same input always gives
  the same answer.
- Reusable templates are saved policy data that a person copies into an engagement
  and approves.

## Alternatives considered

- **Cedar:** better if customers must write rules that depend on conditions, such as "two
  approvers only for production, and only on weekends". A fixed list cannot express those, and Cedar can analyze
  them before use.

## What can change later

Policy fields and templates can change through new policy schema versions. The requirements for determinism,
versioning, and recorded evaluation inputs do not.

## References

- [ADR-003: Fail-Closed Authorization and Execution Enforcement](ADR-003-fail-closed-governance.md)
- [Security architecture](../security.md)
