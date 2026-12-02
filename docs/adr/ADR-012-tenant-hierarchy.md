# ADR-012: Tenant Hierarchy

**Status:** Accepted — narrower scope

## Context

The M1 design assumes one named operator and one deployment. The product
[strategy](../product.md#strategy) expands from design partners to
consultancies, MSSPs, and enterprises, which require isolation between
customers and engagements. Adding an ownership boundary to accepted event
history and evidence after data exists would require migrating or
reinterpreting authoritative records.

## Decision

Every persisted run carries a `tenant_id` and an `engagement_id`. Records that
belong to a run reach that ownership through the run. In M1, a deployment uses
one fixed tenant identifier and one fixed engagement identifier; it does not
omit them.

M1 does not implement row-level security, organizations, multi-tenancy, or
cross-tenant access control.

## Consequences

- The proposed M1 schema and the pure-domain run value need run ownership
  identifiers before persistence is implemented. That change is a separate
  task; this decision adds no column or migration.
- Later multi-tenant work can scope runs without rewriting accepted history.

## Alternatives considered

- **Add tenancy later:** rejected; accepted history and evidence would need
  retroactive ownership.
- **Tenant ID on every table now:** stronger isolation hooks, but more schema
  and query surface than one-tenant M1 needs.
- **Full `tenant -> organization -> engagement -> run` hierarchy with
  row-level security now:** deferred until multi-tenant use is validated.

## What can change later

Organizations, physical isolation (row-level security, schema per tenant, or
database per tenant), and hosting model each need a separate decision. The
requirement that every run carries tenant and engagement identity does not
change.

## References

- [M1 deployment and execution protocol](../m1-protocol.md)
- [Proposed M1 schema](../../crates/db/schema.dbml)
