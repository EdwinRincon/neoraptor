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
new principal type. Each approval binding records the identity of the approving
human principal so that approvals, including the standing authorization of hybrid
and auto modes ([ADR-021](ADR-021-approval-modes.md)), are attributable and can
anchor an [authorization attestation](ADR-022-authorization-attestation.md).

### Signed approvals

**Needed before M4; not implemented.** Today the control service stores approvals and
policies, so if it were compromised it could insert an approval in an operator's name.
To close that gap:

- The operator signs each approval and standing authorization with a passkey
  (WebAuthn). The signature covers the exact request or scope, its limits, and its
  expiry.
- The broker verifies the signature before `launch_authorized`. It reads operator
  public keys from its own configuration, which the control service cannot change.
- Hybrid and auto modes need one signature per standing authorization, not one per
  action.

## Consequences

- The database enforces the rule. An approval must reference a row in `operators`,
  which holds only humans. Agents and service accounts will get a table of their own,
  so they cannot approve even if application code has a bug.
- M1 needs no identity-model change.

## What can change later

Role definitions, external identity providers, and service-account
permissions can change. The rule that agents and service accounts never
approve does not.

## References

- [Product direction](../product.md)
- [ADR-003: Fail-Closed Authorization and Execution Enforcement](ADR-003-fail-closed-governance.md)
