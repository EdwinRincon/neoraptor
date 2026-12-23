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

**Checkpoints.** When a run closes, sign the head of its hash chain and its event
count, and store that checkpoint outside PostgreSQL. A signed event that is later
changed or removed no longer matches, even if a database administrator did it. Facts
accepted after closing, such as cleanup, get a new checkpoint that extends the last.

**Keys**

| Concern | Design |
|---|---|
| Type | One Ed25519 key per tenant, with a key ID in every signature |
| Custody | A separate signer process. It accepts only a statement to sign and never returns the key. The control service, broker, and workers cannot read it. |
| Trust | The customer receives the public key fingerprint outside the bundle, for example in the contract |
| Rotation | Every year. Old public keys stay published, so old bundles still verify. |
| Compromise | A signed revocation list gives the time from which the key is not trusted. Checkpoints stored before that time stay valid. |

A verified bundle shows that its contents are unchanged since signing. It
does not prove that the recorded actions are complete or truthful if the
signing system was compromised.

M1 implements none of the export-time chain, signing, bundle, or verifier.

## Consequences

- Tamper evidence becomes a design goal for exported evidence; the current
  documentation's disclaimer of tamper resistance still applies to the
  running system until this is implemented and verified.
- M1 artifact storage is unchanged.

## Alternatives considered

- **Public transparency log for checkpoints:** better when a regulator or court needs
  proof of time that does not depend on us or the customer.

## What can change later

The envelope format ([ADR-028](ADR-028-data-formats.md)), storage backend, transparency-log anchoring, and key hierarchy can
change through versioned bundle formats.

## References

- [ADR-001: Event Sourcing for Authoritative Run Facts](ADR-001-event-sourcing.md)
- [ADR-005: Bounded Artifact Capture and Output Limits](ADR-005-output-size-caps.md)
- [ADR-009: Concurrent Per-Run Event Append](ADR-009-concurrent-per-run-event-append.md)
- [ADR-010: Artifact Lifecycle and Capture Accounting](ADR-010-artifact-lifecycle-and-capture-accounting.md)
- [ADR-012: Tenant Hierarchy](ADR-012-tenant-hierarchy.md)
