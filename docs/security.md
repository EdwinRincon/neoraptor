# Security Architecture

**Audience:** engineers and security reviewers. **Scope:** what is trusted, what
must be checked before anything runs, how the worker is confined, and what the
design does not protect against. Transaction and network mechanics are in the
[M1 protocol](m1-protocol.md). To report a vulnerability, see
[SECURITY.md](../SECURITY.md).

**Status:** `Proposed`, except the admission checks and database privileges
listed in [status](plan/STATUS.md).

## Trust boundaries

| Component or data | Treatment |
|---|---|
| Operator and API request | Authenticate every read and mutation, then validate. Network placement does not replace authentication, and authenticated input is not inherently safe. |
| Control service | Trusted to evaluate policy and append events, but may still be defective or compromised. |
| Execution broker | Trusted and privileged. Process separation reduces direct access to Docker; it does not contain every control-service compromise. |
| Worker | Untrusted, even for the predefined check. It cannot write events, alter policy, or choose a destination. |
| Target content, worker messages, artifacts | Untrusted data, never instructions or approvals. They stay untrusted after validation. |
| Model or planner output | A proposal only. It cannot grant permission, change configuration, or approve an action. |
| PostgreSQL | Trusted store. Append-only grants do not make it tamper-proof. |

The local fixture is not assumed safe, and a read-only request can still cause
effects such as access-log entries.

## Authorization and execution enforcement

Four separate checks apply to every action
([ADR-003](adr/ADR-003-fail-closed-governance.md)). Passing one never implies the
next.

1. **Structural validation.** Syntax, bounds, supported check, and parameters.
2. **Policy evaluation, at admission.** The exact request against its approval,
   which must name the [current](m1-protocol.md#current-revisions) policy and
   configuration revisions. The decision is recorded with the
   revisions and time evaluated
   ([ADR-024](adr/ADR-024-recorded-authorization-decisions.md)).
3. **Final permission, at the broker.** After claiming the attempt and
   immediately before launch, recheck against current state: active operator,
   policy revision, revocation, validity, run state, request, approval, budget,
   and both configuration revisions.
4. **Execution boundary.** The network and container restrictions below, which
   hold even if an earlier check is wrong.

A policy is valid while `valid_from <= now < valid_until`, using a trusted,
injectable clock. A decision is not a reusable token. Expiry or revocation during
execution starts bounded cancellation.

A short race remains between the final check and the container start. The
[protocol](m1-protocol.md#idempotency-claims-launch-and-revocation-ordering)
orders revocation against launch authorization but cannot remove that race.

An approval records what the operator asserted. It does not prove ownership of, or
legal permission to test, a target. Private fields, `Clone`/`Arc` choices, and
typestate help prevent mistakes; they are not security boundaries.

## Destination and worker restrictions

A request names a configured fixture, never an address. Docker networking does
not enforce an allowlist by itself, so the broker verifies a separate
default-deny policy before any worker starts
([network enforcement](m1-protocol.md#network-enforcement-requirements)).

The worker container must have:

- a non-root user, no unneeded capabilities, no privileged mode,
  `no-new-privileges`, and Docker's default seccomp profile or a stricter one;
- no host namespaces, no shared IPC (`--ipc=none`), no Docker socket, and no
  broad host mounts;
- a read-only root filesystem and bounded temporary storage;
- limits on CPU, memory, processes, storage, and runtime;
- no published ports, no egress except the approved endpoint, and no contact with
  other workers;
- no secrets beyond its required inputs.

These must be configured and tested; Docker does not provide them automatically.
Containers are not claimed to be escape-proof. gVisor or microVM isolation would
need its own review.

## Evidence handling

Keep raw captures separate from any sanitized or redacted view. Render HTML,
terminal control sequences, and other active content inertly.

A digest detects a mismatch only against a trusted expected value. It does not
prove origin, and it does not stop someone who can rewrite both the content and
the digest. Signed evidence is deferred to
[ADR-017](adr/ADR-017-evidence-format.md).

## Limitations

M1 does not provide multi-tenant isolation, tamper-proof audit, backup or
replication, or production safety. No external audit or penetration test has been
done.
