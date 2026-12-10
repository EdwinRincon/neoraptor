# ADR-018: Principal Model

**Status:** Accepted — narrower scope

## Context

M1 records one named operator. Later stages may add service accounts for
integrations and AI agents. The product direction states that AI output is a
proposal and cannot grant permission; the identity model must keep that
distinction.

## Decision

Only a human principal can approve actions. Agents and service accounts can
never approve actions, change policy, or change scope, whatever their
configuration.

In M1 the only approving principal is the named operator. The proposed
schema's `actor_kind` enum stays unchanged. Principal types, enum variants,
and identity abstractions are added only when a second principal type is
actually implemented.

Recording *which* human principal approved an action is distinct from adding a
new principal type. Each approval binding is planned to record the identity of
the approving human principal so that approvals, including the standing
authorization of an autonomous mode ([ADR-021](ADR-021-approval-modes.md)), are
attributable and can anchor an [authorization attestation](ADR-022-authorization-attestation.md).
This is a near-term `Proposed` addition and is not yet implemented.

## Consequences

- Any future service-account or agent principal must be rejected by approval
  and policy authorization checks.
- M1 needs no identity-model change.

## Alternatives considered

- **Treat agents as service accounts with configurable rights:** rejected; it
  makes agent approval possible by configuration.
- **Define human, service-account, and agent types now:** deferred; nothing in
  M1 uses them.

## What can change later

Role definitions, external identity providers, and service-account
permissions can change. The rule that agents and service accounts never
approve does not.

## References

- [Product direction](../product.md)
- [ADR-003: Fail-Closed Authorization and Execution Enforcement](ADR-003-fail-closed-governance.md)
