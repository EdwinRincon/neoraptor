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

## Out of scope

For M1: findings, assets, coverage, planner views, graphs, and signed exports.
3D visualization is not planned.
