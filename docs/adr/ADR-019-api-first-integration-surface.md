# ADR-019: API-First Integration Surface

**Status:** Accepted — narrower scope

## Context

Later consultancy and enterprise use may require integrations with ticketing,
reporting, and security tooling. If the UI uses private interfaces, every
integration needs separate server work and may bypass the authorization checks
applied to operators.

## Decision

The UI uses the same authenticated API as any other client and has no private
authorization path.

**Contract before code.** Every endpoint is described in a versioned OpenAPI
document, reviewed before its handler or screen is written. For each operation the
contract states its request and response schemas, error codes, authentication,
pagination limits, and whether it needs an idempotency key. The event stream's
message format is specified the same way.

The contract is then enforced, not just written: client types are generated from
it, and CI fails if the server's behavior and the contract differ. An incompatible
change needs a new API version.

M1 adds no outbox, webhooks, or integration code.

## Consequences

- An integration added later reuses the authentication and authorization
  already applied to the UI.
- The server and client can be built in parallel against one reviewed contract.
- Notification delivery needs a separate decision before the first external
  integration.

## Alternatives considered

- **Private UI endpoints:** faster initially, but duplicates authorization
  paths; rejected.
- **Transactional outbox and webhooks now:** deferred until an integration is
  needed.

## What can change later

The versioning scheme, contract tooling, and notification delivery can change.
Two rules do not: the UI uses the authenticated API, and the contract comes
first.

## References

- [ADR-001: Event Sourcing for Authoritative Run Facts](ADR-001-event-sourcing.md)
- [Frontend contract](../frontend.md)
