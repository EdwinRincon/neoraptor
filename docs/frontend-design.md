# Frontend Design

**Audience:** designers and frontend engineers. **Scope:** what the operator sees
and can do. Client state and synchronization are in the
[frontend contract](frontend.md).

**Status:** `Proposed`. No client exists yet.

## Goal

One operator can see what was authorized, what actually ran, what evidence was
kept, and whether anything is unresolved. Prefer compact, predictable inspection
over decorative dashboards.

## Distinctions the UI must keep

| Show separately | Because |
|---|---|
| Approval and accepted execution facts | Approved work may not have run |
| Policy denial and internal failure | One is a normal decision, the other a fault |
| Execution outcome and evidence completeness | [Neither implies the other](domain-model.md#independent-dimensions) |
| Cancellation requested and worker stopped | Only the broker can confirm the stop |
| Browser connection and backend readiness | A live page does not prove that execution is safe |

## Screens

**Run list.** Bounded, paginated summaries from the server's projection.

**Run detail.** Attempt, lifecycle, outcome, policy and configuration revisions,
and whether dispatch is currently allowed. Label `NeedsReconciliation` as
"Unresolved outcome (M1: permanent)", and show reconciliation facts, worker
state, and slot state separately.

**Event history.** Bounded pages in sequence order. Selecting an event shows its
safe metadata, actor, and references.

**Attempt detail.** Validation, policy decision, approval, launch authorization,
worker lifecycle, cancellation, and reconciliation. An unknown outcome stays
visible after later evidence is added.

**Evidence.** State, retained bytes, limit, digest, content type, completeness and
reason, and the linked event. Staging data is never shown as evidence. Render
content as inert text.

**Finding review** (M2). One finding at a time: steps to reproduce, evidence,
action log, path graph, and draft report text side by side, with the three
verdicts from [ADR-021](adr/ADR-021-approval-modes.md). Confirm stays disabled
until the evidence has loaded, and an incomplete capture is stated next to it.

**Service state.** Which condition is blocking execution: recovery, broker
ownership, network policy, persistence, or cleanup.

## Controls

| Control | Effect |
|---|---|
| Pause auto-follow | Stops scrolling only; it does not pause the attempt |
| Browse history | Read-only |
| Cancel attempt | Requests cancellation; "stopped" appears only after broker confirmation |
| New run | The only way to retry; needs a new request, approval, and key |

Target-facing work cannot be paused or resumed, and rebuilding projections is not
a UI control.

## Accessibility

Use semantic, keyboard-accessible controls with visible focus. Never convey
status by color alone. Announce only critical changes, and never move focus or
the reading position of someone who paused auto-follow.

## Live run view

`Proposed` for M2 onward. In M1, live updates appear in the event history above.

| Panel | Question | Content |
|---|---|---|
| Status bar | Is it safe and on track? | Mode, scope, time and request budget used, request rate, and a stop button that is always visible |
| Run flow | What is it doing now? | Steps from left to right with state and duration; a waiting approval is a step with its buttons |
| Timeline | What happened? | Events, filterable by host, check, and result, including denied actions and the rule that stopped them |
| Assets | What did it discover? | Table and map of domains, hosts, services, and endpoints, with source and scope status |
| Findings | What matters? | Drafts and confirmed findings; each opens its attack path, replayed step by step, and the finding review |

- Selecting a step, node, or row selects the same item in every panel.
- Put approvals waiting for a human first in supervised and hybrid modes.
- Mark out-of-scope assets clearly; they are listed but never tested.
- Show aliases by default. Showing a real value is a deliberate action and is
  recorded ([ADR-025](adr/ADR-025-run-learning-and-data-retention.md)).
- Do not show raw packet streams or model reasoning. Show actions, results, and
  evidence.

Libraries, limits, and stability rules are in
[ADR-027](adr/ADR-027-live-run-visualization.md).

## Out of scope

For M1: findings, assets, coverage, planner views, graphs, and signed exports.
3D visualization is not planned.
