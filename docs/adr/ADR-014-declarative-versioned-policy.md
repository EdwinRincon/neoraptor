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
for the supervised, hybrid, and auto approval modes of
[ADR-021](ADR-021-approval-modes.md), including the standing-authorization
envelope that hybrid and auto modes evaluate against. Those remain deferred design
work; M1 keeps the Rust `ScopePolicy`.

The rules are a short, fixed list, so data is enough:

| Rule | Example |
|---|---|
| Allowed destinations | `*.example.com`, `203.0.113.0/24` |
| Excluded destinations | `payments.example.com` |
| Forbidden test types | denial of service |
| Highest risk tier without a human | set by the mode |
| Rate, time, and cost budgets | 5 requests per second |
| Validity window | start and end |

An exclusion always beats an allowance. A destination or rule that nothing matches is
denied. An unknown rule makes the whole policy invalid.

## Consequences

- `ScopePolicy` grows new typed fields in versioned revisions; M1 records stay valid.
- Any evaluation error is a denial.
- Because the evaluator is a security boundary of our own, property tests must show
  that adding an exclusion never allows more, and that the same input always gives
  the same answer.
- Reusable templates are saved policy data that a person copies into an engagement
  and approves.

## Alternatives considered

- **Cedar:** better if customers must write their own approval rules, such as "two
  approvers for production". A fixed list cannot express those, and Cedar can analyze
  them before use.

## What can change later

Policy fields and templates can change through new policy schema versions. The requirements for determinism,
versioning, and recorded evaluation inputs do not.

## References

- [ADR-003: Fail-Closed Authorization and Execution Enforcement](ADR-003-fail-closed-governance.md)
- [Security architecture](../security.md)
