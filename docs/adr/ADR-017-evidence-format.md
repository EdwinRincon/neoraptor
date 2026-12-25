# ADR-017: Evidence Format

**Status:** Deferred — signing, bundle, and offline verifier; per-artifact
digests are retained

## Context

[ADR-001](ADR-001-event-sourcing.md) and
[ADR-005](ADR-005-output-size-caps.md) define ordered events and bounded
artifacts, and the [security architecture](../security.md) states that a
digest alone does not prove provenance. Reviewers, auditors, and customers
need to verify a delivered evidence set without trusting the running system.

## Decision

- Keep the per-artifact digest required by
  [ADR-010](ADR-010-artifact-lifecycle-and-capture-accounting.md).
- Future requirement: compute a hash chain over each run's accepted events in
  per-run sequence order at export time. It needs no stored chain column.
- Sign exported evidence with tenant-scoped signing keys.
- Export an evidence bundle containing the relevant events, artifacts,
  policy revisions, approvals, and signatures.
- Include the run's [authorization attestation](ADR-022-authorization-attestation.md)
  in the bundle, signed with the same tenant-scoped keys.
- Provide an offline verifier that checks bundle integrity and signatures
  without access to the platform.

A verified bundle shows that its contents are unchanged since signing. It
does not prove that the recorded actions are complete or truthful if the
signing system was compromised.

M1 implements none of the export-time chain, signing, bundle, or verifier.

## Consequences

- Tamper evidence becomes a design goal for exported evidence; the current
  documentation's disclaimer of tamper resistance still applies to the
  running system until this is implemented and verified.
- Key management, rotation, and revocation need a separate design.
- M1 artifact storage is unchanged.

## Alternatives considered

- **Unsigned database records with digests:** detect accidental mismatch but
  cannot support third-party verification.
- **Append-only external transparency log for every event:** stronger, but
  operationally heavier than the initial need.

## What can change later

The envelope and signature formats (for example, an in-toto or DSSE-style
envelope), storage backend, transparency-log anchoring, and key hierarchy can
change through versioned bundle formats.

## References

- [ADR-001: Event Sourcing for Authoritative Run Facts](ADR-001-event-sourcing.md)
- [ADR-005: Bounded Artifact Capture and Output Limits](ADR-005-output-size-caps.md)
- [ADR-009: Concurrent Per-Run Event Append](ADR-009-concurrent-per-run-event-append.md)
- [ADR-010: Artifact Lifecycle and Capture Accounting](ADR-010-artifact-lifecycle-and-capture-accounting.md)
- [ADR-012: Tenant Hierarchy](ADR-012-tenant-hierarchy.md)
