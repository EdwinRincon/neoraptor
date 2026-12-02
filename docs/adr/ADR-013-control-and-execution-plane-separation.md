# ADR-013: Control Plane and Execution Plane Separation

**Status:** Accepted — narrower scope

## Context

The [M1 protocol](../m1-protocol.md) separates a non-root control service from
a privileged local broker that launches workers and is reached through a
Unix-domain socket. Later deployments may need target-facing execution in a
customer's network while the control plane runs elsewhere.

## Decision

Call the execution side a *runner*. The M1 local broker is the first runner.
A runner:

- accepts only identifiers and bounded structured data for already-authorized
  work, never caller-selected images, commands, or destinations;
- performs the authoritative final permission check defined by
  [ADR-003](ADR-003-fail-closed-governance.md) before launch;
- reports results as untrusted input to control-plane ingestion;
- owns worker isolation and network enforcement for its host.

The control plane never launches workers or contacts targets directly. The
Unix-domain socket remains the M1 transport.

M1 introduces no runner trait, remote-runner protocol, runner enrollment, or
gRPC transport.

## Consequences

- The M1 broker design is unchanged; this decision names its role.
- A non-local runner needs a separate decision covering identity, enrollment,
  revocation, transport, and unreachable-runner recovery.

## Alternatives considered

- **Control service launches workers directly:** rejected by the existing
  privilege-separation design.
- **Transport-independent runner protocol now:** deferred; no second runner
  exists to validate it.

## What can change later

Remote transport, runner enrollment, scheduling across runners, and isolation
backends can be added by a later decision that keeps the runner rules above.

## References

- [ADR-003: Fail-Closed Authorization and Execution Enforcement](ADR-003-fail-closed-governance.md)
- [Security architecture](../security.md)
