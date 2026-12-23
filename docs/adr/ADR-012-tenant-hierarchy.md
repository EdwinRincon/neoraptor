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

- The `runs` table and the domain `Run` value both carry the two identifiers.
- **Isolation between customers is physical.** One deployment serves one tenant and,
  from M2, many engagements. If we host the product, each tenant gets its own database
  and signing key, so a query mistake cannot reach another customer, and deleting a
  customer means deleting one database.
- **Isolation between engagements is by query.** Every read takes the engagement from
  the authenticated context, never from the request alone.

## Alternatives considered

- **One shared database with row-level security:** better if we host hundreds of small
  tenants, when a database for each costs more to run than it protects.

## What can change later

Organizations above tenants, and the hosting model. The requirement that every run
carries tenant and engagement identity does not change.

## References

- [M1 deployment and execution protocol](../m1-protocol.md)
- [Proposed M1 schema](../../crates/db/schema.dbml)
