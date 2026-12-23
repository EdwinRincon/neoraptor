# ADR-022: Authorization Attestation

**Status:** Proposed — not implemented; extends ADR-017

## Context

A defender observing target-facing traffic cannot distinguish a legitimately
authorized assessment from an attack; a self-declared header such as a
"security-scan" user agent is trivially forged and proves nothing. The product
direction values verifiable proof of what was authorized, and
[ADR-017](ADR-017-evidence-format.md) already plans signed, exportable
evidence.

## Decision

Define an **authorization attestation**: a signed statement that a specific run
is authorized, carrying the scope identity, the validity window, and the
authorizing human principal ([ADR-018](ADR-018-principal-model.md)), bound to
the policy revision the enforced core evaluated
([ADR-003](ADR-003-fail-closed-governance.md),
[ADR-014](ADR-014-declarative-versioned-policy.md)).

- The attestation is produced from the same policy and principal facts used for
  authorization; it is not an independent claim an operator can type.
- It is signed with the tenant-scoped signing keys of ADR-017 and included in
  the exported evidence bundle.
- Optionally, a verifiable reference to the attestation may be attached to
  outbound target-facing requests so a recipient can confirm authorization
  out of band. Attaching a reference is a presentation concern and never
  substitutes for the enforced authorization check.

A valid attestation shows that the run was authorized under the referenced
policy at signing time. It does not prove that executed actions stayed within
scope; that remains the job of enforcement and recorded evidence.

## Consequences

- Clients, their vendors, and third parties can verify that a run was
  authorized, reducing "was this traffic us?" disputes.
- **A copied reference does not help an attacker.** The statement lists the source
  addresses and time window of the run, so traffic from elsewhere or at another time
  does not match it.
- Keys, rotation, and revocation are those of
  [ADR-017](ADR-017-evidence-format.md).
- The attestation format is a versioned part of the evidence bundle.

## What can change later

The envelope and signature formats, the out-of-band presentation mechanism, and
transparency-log anchoring can change through versioned formats. The rule that
the attestation derives from enforced policy and principal facts, not operator
assertion, does not.

## References

- [ADR-003: Fail-Closed Authorization and Execution Enforcement](ADR-003-fail-closed-governance.md)
- [ADR-017: Evidence Format](ADR-017-evidence-format.md)
- [ADR-018: Principal Model](ADR-018-principal-model.md)
- [Security architecture](../security.md)
