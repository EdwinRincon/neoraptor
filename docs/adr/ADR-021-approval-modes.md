# ADR-021: Approval Modes Over One Enforced Core

**Status:** Proposed — not implemented; depends on ADR-014, ADR-015, ADR-018

## Context

The product direction describes two usages: supervised assessments for
business clients, and higher-autonomy use against authorized bug-bounty
targets. A naive design would build two execution paths with different
enforcement. That duplicates the authorization boundary and makes autonomous
use the weaker path.

[ADR-003](ADR-003-fail-closed-governance.md) defines a single fail-closed
authorization and execution-boundary enforcement. [ADR-018](ADR-018-principal-model.md)
states that only a human principal can approve and that agents and service
accounts can never approve.

## Decision

Model supervised and autonomous use as two **policy profiles over one enforced
core**, not two engines or two enforcement paths. A mode is a typed
configuration that selects an **approval policy** and a **budget profile**. A
mode never relaxes scope, destination, or execution-boundary enforcement; those
are evaluated identically regardless of mode, per ADR-003.

- **Supervised mode:** a human principal approves actions, gated by the action
  risk tier (the future amendment in [ADR-002](ADR-002-typed-probes.md),
  merged from [ADR-015](ADR-015-typed-action-contracts.md)).
- **Autonomous mode:** approvals within a pre-approved envelope are minted from
  a **standing human authorization** that fixes scope, validity window, budget,
  and the maximum self-approvable risk tier. Actions above that tier still
  require per-action human approval. The agent proposes; it never approves,
  changes policy, selects destinations, or holds credentials
  (ADR-018, [ADR-020](ADR-020-untrusted-pluggable-agent-runtime.md),
  [ADR-016](ADR-016-credential-custody.md)).

Autonomous mode's scope is ingested into the same policy representation that
the enforced core evaluates ([ADR-014](ADR-014-declarative-versioned-policy.md)).
Assets outside that scope are never target-facing.

## Consequences

- A single authorization boundary serves both usages; autonomous use is not a
  weaker path.
- Autonomous "run to completion" is bounded by the budgets of
  [ADR-004](ADR-004-bounded-queues.md) and the bounded shutdown of
  [ADR-006](ADR-006-startup-typestate.md).
- The standing authorization is attributable to the human principal who set it,
  consistent with ADR-018.
- Mode selection and the standing-authorization envelope become reviewable,
  versioned policy inputs rather than runtime flags.

## Alternatives considered

- **Separate autonomous and supervised engines:** rejected; it duplicates the
  enforcement boundary and tends to weaken the autonomous path.
- **A runtime or prompt-level "autonomous" flag on the agent:** rejected; it
  places a trust decision inside the untrusted component (ADR-020).

## What can change later

The set of modes, the risk-tier thresholds, and the budget-profile fields can
change through versioned policy schemas. The rules that mode never relaxes
scope or execution-boundary enforcement, and that agents never approve, do not.

## References

- [Product direction](../product.md)
- [ADR-003: Fail-Closed Authorization and Execution Enforcement](ADR-003-fail-closed-governance.md)
- [ADR-014: Declarative, Versioned Policy](ADR-014-declarative-versioned-policy.md)
- [ADR-018: Principal Model](ADR-018-principal-model.md)
- [ADR-020: Untrusted, Pluggable Agent Runtime](ADR-020-untrusted-pluggable-agent-runtime.md)
