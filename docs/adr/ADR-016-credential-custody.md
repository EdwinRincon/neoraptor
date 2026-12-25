# ADR-016: Credential Custody

**Status:** Deferred — not implemented in M1; the rule that agents never
receive credentials is retained

## Context

Authenticated web/API assessments require test-account credentials, tokens,
or keys. Agent context can be influenced by untrusted target content, so any
secret visible to an agent may be disclosed or misused. The M1 design has no
target credentials.

## Decision

Target credentials are stored encrypted by the runner, scoped to a tenant and
engagement. Its [egress gateway](ADR-030-egress-gateway.md#credentials) injects them
into an approved request as it leaves. Agents, model prompts,
events, logs, and exported evidence never contain secret values; they may
reference a credential by identifier. Use of a credential is part of the
structured action request and is authorized like any other action.

## Consequences

- An agent compromised through prompt injection cannot exfiltrate stored
  credentials it never received.
- **Login sessions:** the gateway keeps one cookie store per test account. It replaces
  session cookies and tokens with an alias before the worker sees the response, so a
  session cannot be stolen or mixed with another account's.
- **Masking:** known secret values are replaced in the gateway, before evidence is
  stored. A secret the target reveals for the first time cannot be recognized with
  certainty, so captures stay restricted and expire
  ([ADR-025](ADR-025-run-learning-and-data-retention.md#6-retention)).
- **End of life:** a credential is usable only while the engagement is authorized, and
  is erased when it closes. The report reminds the customer to disable test accounts.

## Alternatives considered

- **The customer's own vault:** better when a customer already runs one and does not
  allow copies of credentials. The gateway then reads each secret when it needs it.

## What can change later

The vault backend, key-management integration, credential rotation, and
injection mechanism can change. Agents never receiving secret values does not.

## References

- [ADR-012: Tenant Hierarchy](ADR-012-tenant-hierarchy.md)
- [ADR-013: Control Plane and Execution Plane Separation](ADR-013-control-and-execution-plane-separation.md)
- [ADR-002: Structured Action Requests and Explicit Schema Versioning](ADR-002-typed-probes.md)
