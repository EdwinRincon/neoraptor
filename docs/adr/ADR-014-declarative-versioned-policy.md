# ADR-014: Declarative, Versioned Policy

**Status:** Deferred — not implemented in M1; M1 keeps the Rust `ScopePolicy`

## Context

M1 policy is an immutable `ScopePolicy` revision evaluated by Rust domain code.
Reusable policy templates, per-engagement scope, delegated approval, and audit
review require policy that can be stored, versioned, inspected, and analyzed
independently of the application binary.

## Decision

Express authorization policy as declarative, schema-versioned data evaluated
by a deterministic engine. Each evaluation records the exact policy revision
and inputs it used, consistent with
[ADR-003](ADR-003-fail-closed-governance.md). Policy cannot be modified by
agent output.

This representation is the intended home for scope beyond a single fixture key
(for example reviewed destination sets with deny rules and scope distance) and
for the supervised, hybrid, and auto approval modes of
[ADR-021](ADR-021-approval-modes.md), including the standing-authorization
envelope that hybrid and auto modes evaluate against. Those remain deferred design
work; M1 keeps the Rust `ScopePolicy`.

Cedar is the candidate engine. Do not commit to it until alternatives are
compared against these criteria: deterministic evaluation, Rust integration,
static analysis of policies, expressiveness for scope and approval rules,
performance, licensing, and maintenance.

## Consequences

- The M1 `ScopePolicy` domain type becomes one input to policy evaluation
  rather than the long-term policy representation.
- A language-selection comparison is required before implementation.
- Policy evaluation failure must fail closed.

## Alternatives considered

- **Policy in application code:** simplest for M1 but prevents reusable,
  reviewable policy templates.
- **Open Policy Agent (Rego):** a mature option; it is part of the required
  comparison.
- **Custom DSL:** full control, but high design and verification cost.

## What can change later

The selected engine, policy schema details, and template library can change
through new policy schema versions. The requirements for determinism,
versioning, and recorded evaluation inputs do not.

## References

- [ADR-003: Fail-Closed Authorization and Execution Enforcement](ADR-003-fail-closed-governance.md)
- [Security architecture](../security.md)
