# ADR-016: Credential Custody

**Status:** Deferred — not implemented in M1; the rule that agents never
receive credentials is retained

## Context

Authenticated web/API assessments require test-account credentials, tokens,
or keys. Agent context can be influenced by untrusted target content, so any
secret visible to an agent may be disclosed or misused. The M1 design has no
target credentials.

## Decision

Target credentials are stored only in the broker, an egress proxy, or a vault
service, scoped to a tenant and engagement. They are injected into an
approved action at execution time by the runner. Agents, model prompts,
events, logs, and exported evidence never contain secret values; they may
reference a credential by identifier. Use of a credential is part of the
structured action request and is authorized like any other action.

## Consequences

- An agent compromised through prompt injection cannot exfiltrate stored
  credentials it never received.
- Redaction must run before evidence is persisted or exported.
- Runners need secure retrieval, short-lived handling, and revocation.

## Alternatives considered

- **Pass credentials to the agent or tool container:** simplest, but exposes
  secrets to untrusted content; rejected.
- **Operator supplies credentials per run:** reduces storage but still
  exposes secrets during execution unless injected by the runner.

## What can change later

The vault backend, key-management integration, credential rotation, and
injection mechanism can change. Agents never receiving secret values does not.

## References

- [ADR-012: Tenant Hierarchy](ADR-012-tenant-hierarchy.md)
- [ADR-013: Control Plane and Execution Plane Separation](ADR-013-control-and-execution-plane-separation.md)
- [ADR-002: Structured Action Requests and Explicit Schema Versioning](ADR-002-typed-probes.md)
