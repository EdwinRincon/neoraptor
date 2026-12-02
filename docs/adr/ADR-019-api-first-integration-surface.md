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

M1 adds no endpoints for this decision, and no outbox, webhooks, or
integration code.

## Consequences

- An integration added later reuses the authentication and authorization
  already applied to the UI.
- Public API versioning and notification delivery need a separate decision
  before the first external integration.

## Alternatives considered

- **Private UI endpoints:** faster initially, but duplicates authorization
  paths; rejected.
- **Transactional outbox and webhooks now:** deferred until an integration is
  needed.

## What can change later

API style, versioning policy, and notification delivery can be decided later.
The rule that the UI uses the authenticated API does not change.

## References

- [ADR-001: Event Sourcing for Authoritative Run Facts](ADR-001-event-sourcing.md)
- [Frontend contract](../frontend.md)
