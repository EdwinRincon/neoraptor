# ADR-013: Control Plane and Execution Plane Separation

**Status:** Accepted — narrower scope

## Context

The [M1 protocol](../m1-protocol.md) separates a non-root control service from
a privileged local broker that launches workers. Later deployments may need target-facing execution in a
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

The control plane never launches workers or contacts targets directly. In M1 the
broker [reads admitted work from PostgreSQL](../m1-protocol.md#broker-process) and has
no socket, so a lost message cannot strand an attempt.

M1 introduces no runner trait, remote-runner protocol, runner enrollment, or
gRPC transport.

## Consequences

- The M1 broker design is unchanged; this decision names its role.
- A runner inside a customer's network, when one is needed, works like this:

| Concern | Design |
|---|---|
| Connection | The runner connects out to the control plane over mutual TLS. The customer opens no inbound port. |
| Enrollment | A single-use token that expires in 15 minutes. The runner creates its own key, which never leaves it. |
| Identity | A 24-hour certificate, renewed automatically and tied to one tenant |
| Revocation | The control plane refuses the runner and does not renew it |
| Lost contact | The runner stops target traffic after 60 seconds. Its attempts have no recorded outcome until it reconnects and reports; if it never does, an operator records `unknown`. |

The times are starting values. Nothing here is built until a customer needs it.

## What can change later

The remote protocol, scheduling across runners, and isolation backends, as long as
the runner rules above hold.

## References

- [ADR-003: Fail-Closed Authorization and Execution Enforcement](ADR-003-fail-closed-governance.md)
- [Security architecture](../security.md)
