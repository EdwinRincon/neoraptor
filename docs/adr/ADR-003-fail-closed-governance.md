# ADR-003: Fail-Closed Authorization and Execution Enforcement

**Status:** Accepted

**Date:** 2026-05-31

## Context

NEORAPTOR is intended to orchestrate authorized security assessments. A request can be structurally valid but not authorized; an earlier authorization decision can also become stale before execution. The initial implementation milestone is restricted to a dedicated local HTTP fixture and one predefined observation check.

The original proposal centered enforcement at planning time and claimed compile-time protection from `ScopeContract` ownership and typestate. Those mechanisms alone do not ensure current permission at the execution boundary.

## Decision

Use `ScopePolicy` for an immutable, per-run policy revision. A policy decision binds to the exact `ProbeRequest`, policy revision, fixture-configuration revision, and relevant execution-configuration revision. A changed request or configuration requires reevaluation before dispatch. An authorization decision is not a permanent execution token.

Enforcement has four distinct stages:

1. **Structural validation** checks syntax, bounds, supported capability, and parameter schema. It does not imply authorization.
2. **Policy evaluation** determines whether the exact request is permitted by a specific policy revision and records allow or deny. A rejection may reference the policy evaluated without implying authorization.
3. **Final execution-time permission** immediately before target-facing work verifies the [current](../m1-protocol.md#current-revisions) policy and configuration revisions, revocation status, run state, exact request identity, required approval, validity window, resource budget, fixture mapping, and execution configuration using a trusted clock.
4. **Execution-boundary restrictions** constrain the broker and worker to the permitted fixture, supported capability, and reviewed resource limits. Policy checks do not replace network or worker restrictions.

For the restricted fixture milestone, the fixture identifier resolves only through trusted configuration. The request and planner cannot redefine the endpoint. Policy creation for an authorized new run is permitted during service operation; previously approved policy revisions are not silently mutated. A policy denial or failed final check blocks dispatch.

These checks are evaluated deterministically by trusted code, never by a model or planner. Model or agent output is a proposal and is not part of any authorization or execution-boundary decision. This separation is what the product direction treats as the basis of competition, and it holds for every operating mode ([ADR-021](ADR-021-approval-modes.md)).

## Required configuration and semantic validity

Required-field presence and semantic validity are separate. A missing required value must be rejected during construction/configuration validation. Present values must still be checked for semantic consistency, including valid time bounds, supported capability, fixture mapping, and resource limits. Empty or malformed values must not silently mean “allow all.”

No particular authentication mechanism, storage mechanism, or builder/typestate pattern is selected by this ADR.

## Consequences

### Positive

- Structural validity, policy authorization, and permission to execute now are not conflated.
- Authorization is tied to the content and revisions that were actually evaluated.
- Configuration changes and revocation block stale work at admission, before it uses the run's only attempt, and again at the execution boundary.
- The broker/worker restrictions remain an independent enforcement layer.

### Trade-offs

- **Race with revocation:** the broker takes the run authorization lock, makes the final check, and records `launch_authorized` in one transaction. Revocation takes the same lock, so it either blocks the launch or arrives after it and cancels the work.
- **A configuration change makes every unstarted approval stale.** Each such run needs a new policy revision and approval, because its operator approved limits, images, or an endpoint that no longer apply.
- **Clock:** the check reads the clock after the last lock, as admission does ([ADR-024](ADR-024-recorded-authorization-decisions.md)).
- **One path to a target:** only the broker can launch a worker, and the worker's network is closed until it does. From M2 the [egress gateway](ADR-030-egress-gateway.md) repeats the scope check on every request.
- **Cancellation cannot undo what already happened on the target.** Tests use the least harmful proof, and record and clean up what they create ([ADR-029](ADR-029-finding-validation.md)).

## Revision note

This revision supersedes planning-only enforcement, the fixed startup `ScopeContract`, the claim that `Clone`/`Arc` prevents bypass, and compile-time typestate guarantees as the security boundary. It retains fail-closed authorization as the design intent and the historical decision date.

## References

- [Security architecture](../security.md) — policy and execution controls.
- [Domain model](../domain-model.md) — `ScopePolicy`, `ProbeRequest`, and authorization decisions.
- [Testing strategy](../testing.md) — required coverage.
