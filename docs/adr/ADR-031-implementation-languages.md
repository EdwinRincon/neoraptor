# ADR-031: Implementation Languages

**Status:** Accepted

## Context

The platform has parts with different needs. The core decides what may run and
records what happened, so a mistake there can cause an out-of-scope request or false
evidence. Agents and security checks depend on libraries that exist mainly in
Python. The client runs in a browser.

## Decision

| Part | Language |
|---|---|
| API, policy, coordinator, broker, runner, ingestion, egress gateway, callback listener, report, evidence signer, offline verifier | Rust |
| The M1 worker, which makes one fixed HTTP request | Rust |
| Agents (M3); security checks and validators, including browser proofs (M2) | Python |
| Web client | TypeScript, with SvelteKit ([frontend contract](../frontend.md)) |
| `neoraptor-host`, which installs and removes the host's network rules | POSIX shell, short and checked by `shellcheck`. Any other logic is Rust |
| Existing third-party scanners | Used as they are: a program pinned by digest |

**The line between Rust and Python is the trust boundary.** Python code and
third-party scanners always run in a restricted container and are untrusted. They
never hold a credential, connect to the database, evaluate policy, or reach a target
except through the [egress gateway](ADR-030-egress-gateway.md). Code that needs any
of these is written in Rust.

**The parts share formats, not code.** They exchange data only in the formats of
[ADR-028](ADR-028-data-formats.md) and through the API contract of
[ADR-019](ADR-019-api-first-integration-surface.md). The Rust side validates
everything it receives.

**Why Rust for the core.** Safe Rust rejects data races when it compiles, and an
exhaustive `match` turns a forgotten case into a build error. Neither replaces tests:
logic errors and deadlocks are still possible.

**Why Python for agents and checks.** Browser automation, AI, and security libraries
are available there, and the container limits the damage a mistake can do.

## Consequences

- Three languages need three sets of checks. The first Python or TypeScript change
  adds its formatter, type checker, tests, and pinned dependencies to CI.
- A validator written in Python can report a wrong result. The repeats and negative
  control of [ADR-029](ADR-029-finding-validation.md) and the human verdict cover this.
- Rust builds get slower as the code grows. Splitting the code into crates keeps
  rebuilds small.

## Alternatives considered

- **Go for the egress gateway only:** better if no Rust proxy library passes the
  acceptance tests of [ADR-030](ADR-030-egress-gateway.md#acceptance-tests). A small
  prototype settles this before the gateway is built in M2. The gateway is a separate
  process, so nothing else would change.

## References

- [Architecture](../architecture.md)
- [ADR-013: Control Plane and Execution Plane Separation](ADR-013-control-and-execution-plane-separation.md)
- [ADR-020: Untrusted, Pluggable Agent Runtime](ADR-020-untrusted-pluggable-agent-runtime.md)
