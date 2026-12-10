# ADR-020: Untrusted, Pluggable Agent Runtime

**Status:** Deferred — M3 scope; not implemented in M1

## Context

AI planning begins at M3. Agents process untrusted target content and can be
manipulated through prompt injection. Agent frameworks and models change
quickly, and customers may want to use agents not built by NEORAPTOR.

## Decision

Agents run behind an adapter interface and are treated as untrusted
components. An agent can submit proposals for structured actions and read results it is
permitted to see. It cannot evaluate policy, approve, access credentials, write
authoritative events, or launch execution. All proposals pass the same policy
and runner checks regardless of which agent produced them. Proposals use the
structured requests of [ADR-002](ADR-002-typed-probes.md).

## Consequences

- A compromised or misbehaving agent is limited to submitting proposals that
  policy and runners can reject.
- Agent and model identity and version are recorded with each proposal.
- Third-party agents can be supported without granting them trust.
- This rule is what makes an autonomous approval mode safe: the agent may run a
  bounded loop to completion, but it never approves, authorizes, or holds
  credentials ([ADR-021](ADR-021-approval-modes.md)).

## Alternatives considered

- **Embed one agent framework with direct tool access:** faster to build,
  but scope and safety then depend on that framework; rejected.
- **No agent support until later:** avoids the risk but leaves the M3
  interface undefined.

## What can change later

The adapter protocol, supported agent frameworks and models, and whether
NEORAPTOR ships its own agent can change. Agents remaining untrusted does
not.

## References

- [ADR-018: Principal Model](ADR-018-principal-model.md)
- [Security architecture](../security.md)
