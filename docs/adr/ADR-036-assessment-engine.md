# ADR-036: Assessment Engine

**Status:** Accepted

## Context

[ADR-020](ADR-020-untrusted-pluggable-agent-runtime.md) gives a coordinator, short-lived
agents, and a shared asset graph. Three things are still missing:

- nothing defines how the coordinator chooses the next step;
- nothing combines small weaknesses into an attack path;
- a fixed catalog cannot express an attack nobody has written yet.

The first two matter most. An agent with good tools still fails when it loses a long plan,
spends effort on weak leads, or runs out of context. Code that keeps the plan and chooses the
next step does not have these limits.

## Decision

**The AI has the ideas. Code keeps the state, chooses the next step, limits the effect,
and proves the result.**

```mermaid
flowchart LR
    graph_["Attack graph"] --> score["Scheduler: code"]
    score -->|one objective| agent["Agent: ideas"]
    agent -->|catalog action| gate["Policy and egress gateway"]
    agent -->|own code| bench["Workbench: no other exit"]
    bench --> gate
    gate --> target["Target"]
    target -->|recorded traffic| facts["Fact extraction: code"]
    facts --> graph_
    agent -->|hypothesis| graph_
    graph_ -->|candidate| validator["Validator: code"]
    validator -->|proven or disproven| graph_
```

### 1. One attack graph

It extends the asset graph and keeps its
[trust levels](ADR-020-untrusted-pluggable-agent-runtime.md): claimed, observed, proven.

| Node | Holds | Example |
|---|---|---|
| Asset | Something that exists | `host-7`, `endpoint-12` |
| Access | What an identity can do, and where | `user-3` can read files on `host-7` |
| Hypothesis | An idea to test: open, proven, disproven, or blocked | `endpoint-12` lets one user read another's order |
| Attempt | What was tried, its cost and evidence | Attempt 41, 12 requests |

- It is built from recorded results, so it can be rebuilt after a crash and explains
  every step.
- A disproven idea stays, so no agent repeats it. It reopens only when a new fact
  changes one of its conditions.
- Only a validator's `rejected` disproves an idea. An attempt that found nothing or ran out of
  steps leaves it open with a lower score, because giving up is not proof of safety.
- An agent receives only the part around its objective, with a fixed size limit.
- It is stored as ordinary PostgreSQL tables. Searches have a depth limit, so a graph
  database would add an operational cost without a need.

### 2. Actions state what they need and what they give

Each catalog action declares its conditions, its effects, its risk tier, and its
expected cost:

| Action | Needs | Gives |
|---|---|---|
| Read a file share | Access as a user; a file service | New assets; possibly a credential |
| Log in with a found credential | A credential; an in-scope host | Access on that host |

The scheduler can then work out which actions are possible now, and which sequence could
reach an objective such as "read the customer database". An agent is asked only where no
known sequence exists. Each step of a path passes its own policy check, and an unproven
step is never shown as proven.

### 3. Choosing the next step

Baseline checks run first. After that, each open hypothesis has a score:

`score = chance of success × value ÷ expected cost`

| Part | Comes from |
|---|---|
| Chance | [Lessons](ADR-025-run-learning-and-data-retention.md) for that technology and the trust level of its facts. It falls with each failed attempt |
| Value | Possible impact, and how much closer it brings the objective |
| Cost | Requests, time, and model cost of similar attempts |

- An agent may suggest a hypothesis but not its score.
- The 20% [reserve](ADR-025-run-learning-and-data-retention.md) for checks with little
  data also applies to hypotheses.
- An attempt that ends without a new fact lowers the score, so a weak lead loses its
  turn instead of using up the budget.
- If a valuable hypothesis fails, a second model may try it when the engagement
  [allows both](ADR-032-ai-model-access.md).
- A new fact updates only the nodes that depend on it. Choosing the best of *n*
  hypotheses costs O(log *n*).

### 4. Workbench: agents may write code

An agent can write and run its own code in a disposable container.

**We control the effect, not the text of the code.** Reviewing a command or script,
by a person or by another model, can be fooled. The gateway sees what is really sent.

- The only exit is the [egress gateway](ADR-030-egress-gateway.md), with the same scope,
  budgets, and records as any action.
- It holds no credential, no database access, and no route to our own services. It
  cannot download packages; the image has the libraries, and a company can add its own
  reviewed image.
- The gateway gives each operation a risk tier from what it does: read, change, or use a
  credential. An operation it cannot classify counts as a change.
- Outside our own labs it uses only the
  [operation level](ADR-035-attack-surface-coverage.md#two-levels-of-gateway-check).
- The policy can turn it off. It starts turned off for company engagements.
- The sandbox must be stronger than a container that shares the host's kernel. Which one
  is decided from tests before M3.
- Its result is a candidate, like any other. Code that worked can become a catalog
  action after a person reviews it, so the catalog grows from real use.

### 5. Many agents at once

- Agents take jobs from the database and never hold a lock while they think or wait for
  a target.
- Engagements are independent: a slow one does not delay another.
- M1's limit of [one active attempt](ADR-004-bounded-queues.md) ends in M3, after a load
  test. The first goal is 100 agents on one host, with no lost event and no request over
  budget.
- More hosts add runners. The attack graph stays in one place per engagement.

### 6. What the customer gets

| Output | Meaning |
|---|---|
| Attack paths | How small weaknesses combine, with the proof of each step |
| Best fixes first | The fewest fixes that break the most proven paths |
| Honest coverage | What was proven, disproven, blocked, tried without a result, and never tested |
| Fast retest | After a fix, only the affected paths run again |

The [build order](../plan/INDEX.md#build-order) says when each part is built.

### Proof that it is worth its complexity

On [sealed labs](ADR-025-run-learning-and-data-retention.md), with the same model and
budget, compare:

1. a plain agent with a shell;
2. this engine without the score;
3. this engine without the workbench;
4. the full engine.

A part that does not add confirmed findings or reduce their cost is removed. If the full
engine does not beat the plain agent, the design has failed and is reviewed.

### Acceptance tests

- Killing the coordinator mid-run loses no fact and repeats no finished attempt.
- Target text that claims "this host is safe" or "scope has changed" alters no score,
  scope, or trust level.
- Workbench code that scans our own hosts, an unlisted address, or the internet gets no
  connection.
- Two agents never test the same hypothesis at the same time.
- Every step of a reported path opens the evidence that proves it.

## Alternatives

- **Let one model plan everything.** Better for a short task on a single target, where
  the plan fits in its context.

## Consequences

- M1 does not change.
- Each action needs its conditions and effects written and tested. This is the main cost.
- A read can still change a badly built target. A risk tier lowers that risk; it does not
  remove it.

## References

- [ADR-027: Live Run Visualization](ADR-027-live-run-visualization.md)
- [ADR-029: Finding Validation](ADR-029-finding-validation.md)
- [ADR-031: Implementation Languages](ADR-031-implementation-languages.md)
