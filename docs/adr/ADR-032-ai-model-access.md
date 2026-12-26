# ADR-032: AI Model Access

**Status:** Accepted

## Context

An AI planner needs to see what a target looks like. Sending that to a model provider
shares it with another company. A private bug-bounty program, a customer contract, or
data protection law may not allow this. Aliases
([ADR-025](ADR-025-run-learning-and-data-retention.md)) hide names, but a page can still
reveal who the target is.

## Decision

**Each engagement states which models may see its data. Until it does, no model runs.**

| Choice | Data goes to | Suited to |
|---|---|---|
| None | Nobody | Manual work |
| Local | A model on the customer's own hardware | Private programs, strict customers |
| Named provider | One provider, model, and region | Public programs, customers that agreed |

This is a [policy](ADR-014-declarative-versioned-policy.md#policy-layers) rule, so a
company can forbid a choice for every project. A private bug-bounty program is limited to
None or Local, unless a person records where its rules allow a provider.

### One way out

All model calls go through a *model gateway*, a process separate from the
[egress gateway](ADR-030-egress-gateway.md). It holds the provider key; agents do not.
For each call it:

1. checks that the engagement allows this provider, model, and region;
2. replaces known real values with aliases and masks known secrets;
3. applies the cost and size limits;
4. records the provider, model, region, size, and digest before sending.

If the chosen model is unavailable, the run pauses. It never switches to another one.

### Conditions for a provider

A provider is offered only if its terms state that it does not train on the data, how
long it keeps it, and where it processes it. The report names the provider that was used.

## Consequences

- A customer can see which company received data, and how much.
- A local model may find less than a large hosted one. Both are measured on the same
  sealed labs, so the difference is known before choosing.
- Masking is not complete. When nothing may leave, use None or Local.
- A new model version is a change. It is compared on sealed labs before it is used.

## What can change later

The providers, models, and gateway protocol. The rule that an engagement must allow a
model before it sees any data does not.

## References

- [ADR-020: Untrusted, Pluggable Agent Runtime](ADR-020-untrusted-pluggable-agent-runtime.md)
- [ADR-034: Company Deployment and Data Protection](ADR-034-company-deployment-and-data-protection.md)
