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

**How agents work together**

- A **coordinator**, written in ordinary Rust, owns the plan, budgets, and stop
  conditions. It never reads target text as instructions.
- Each **agent** is short-lived: one objective, a fresh context, and at most 80 steps
  (starting value). It ends with a structured result, so a confused or manipulated
  agent cannot affect the next one.
- They share the asset graph, which holds facts from recorded events under aliases
  ([ADR-025](ADR-025-run-learning-and-data-retention.md)), not each other's
  conversations.

**Parallel agents (M3).** The coordinator keeps the planned jobs in the database, and
each agent takes one.

- The same check with the same input on the same asset is one job, so two agents never
  repeat it.
- Jobs that only read can run together. Jobs that can change the target run one at a
  time per target account.
- Agents share the target's [request budget](ADR-030-egress-gateway.md#request-budgets).
  More agents never means more traffic than the policy allows.
- The number of agents has a fixed maximum. The default rises only when lab results show
  more confirmed findings for the same cost.

**Trust in shared facts.** One misled agent must not mislead the others, so every entry
in the asset graph carries its source:

| Level | Source | Use |
|---|---|---|
| Claimed | An agent said it | Can suggest a job. Never supports a finding. |
| Observed | Code extracted it from recorded traffic | Can support a finding |
| Proven | A [validator](ADR-029-finding-validation.md) repeated it | Supports a confirmed finding |

Only code raises a level. Observed text is still target data, never an instruction.

Agents reach a model only through the [model gateway](ADR-032-ai-model-access.md).

**No shell.** An agent picks actions from the reviewed catalog. Running code that an
agent wrote is a later capability with its own high risk tier; the
[egress gateway](ADR-030-egress-gateway.md) would then hold the scope, not a review of
the code. [ADR-036](ADR-036-assessment-engine.md#4-workbench-agents-may-write-code)
proposes it for M3.

## Consequences

- A compromised or misbehaving agent is limited to submitting proposals that
  policy and runners can reject.
- Agent and model identity and version are recorded with each proposal.
- Third-party agents can be supported without granting them trust.
- This rule is what makes running without asking safe: the agent may run a
  bounded loop to completion, but it never approves, authorizes, or holds
  credentials ([ADR-021](ADR-021-approval-modes.md)).
- A fixed catalog cannot express every attack. When an agent needs a missing action, it
  records the gap, and a person decides whether to add it to the catalog.
- An agent's claim that it found something is only a candidate until it is
  [validated](ADR-029-finding-validation.md).

## What can change later

The number of agents, the adapter protocol, supported agent frameworks and models, and whether
NEORAPTOR ships its own agent can change. Agents remaining untrusted does
not.

## References

- [ADR-018: Principal Model](ADR-018-principal-model.md)
- [Security architecture](../security.md)
