# ADR-027: Live Run Visualization

**Status:** Accepted

## Context

From M2 the operator follows a run as it happens: what is being tested, what was
discovered, and how a finding was reached. These are two different kinds of graph. A
run and an attack path are small and need rich, readable steps. An asset map can
reach thousands of nodes on a wildcard bug-bounty scope.

## Decision

Use the right renderer for each, over the same data:

| View | Library | Why |
|---|---|---|
| Run flow and attack path | Svelte Flow (`@xyflow/svelte`), layout by `@dagrejs/dagre` | Each step is a real component with status, time, and buttons, usable by keyboard |
| Asset map | Sigma.js with Graphology | WebGL draws thousands of nodes |
| Event log and asset table | HTML with `@tanstack/svelte-virtual` | Renders only the visible rows |
| Charts | LayerChart, as SVG | Svelte components, sharp at any size |

All are MIT-licensed, with no watermark or paid tier needed. Use the current major
versions: Svelte 5, Svelte Flow 2, Sigma 4.

### Design

| Taken from | Idea | In NEORAPTOR |
|---|---|---|
| [Windmill](https://www.windmill.dev/platform/flow-editor) | Each step shows its state, input, output, and logs; approval is a step | A run is a left-to-right flow. Selecting a step opens its request, evidence, and log. A waiting approval is a step with its buttons. |
| [Argus](https://github.com/tmarkovski/dbos-argus) | A read-only viewer over recorded workflow state | The graph is built only from recorded events and cannot change a run. |
| [NetSandbox](https://netsandbox.io/) | Follow one packet hop by hop and see why it was blocked | Replay an attack path step by step. A denied action shows the rule that stopped it. |

### Data

- The server builds both graphs from accepted events. The client loads a snapshot,
  then applies changes in sequence order
  ([synchronization](../frontend.md#synchronization)).
- Every edge in an attack path names the event or evidence that proves it. The client
  never guesses an edge.

### Rules that keep it stable

| Risk | Solution |
|---|---|
| Many events at once | Collect changes and draw at most once per animation frame |
| Nodes jumping around | The asset map is a radial tree: domain, host, service, endpoint. New nodes go next to their parent; existing ones do not move. The run flow is laid out again at most once per second and keeps the user's view. |
| Too many nodes | Svelte Flow shows at most 200 and Sigma at most 10,000. Beyond that, nodes are grouped by run phase or parent domain and open on click. |
| Lost WebGL context | Call `preventDefault()` on `webglcontextlost`, show the asset table, then `kill()` and rebuild Sigma from the Graphology data. After three losses in one session, stay on the table. |
| WebGL memory leaks | One Sigma instance, created when the map opens and removed with `kill()` when it closes |
| Accidental edits | Dragging, connecting, and Svelte Flow's default delete key are turned off |
| Unusable without sight or WebGL | Everything in a graph is also in a table, and selecting one selects the other |

### Acceptance tests

On a laptop with integrated graphics, before M2 exit:

- 10,000 nodes and 20,000 edges pan and zoom at 30 frames per second or more.
- 100 events per second for 10 minutes, with no missed event and stable memory.
- A context loss forced with `WEBGL_lose_context` recovers with the same selection.
  Repeat once with a real GPU reset, because the simulated loss can behave
  differently.

If a limit fails, lower the node limit. The design does not change.

## Consequences

- Two graph libraries to maintain. Each loads only when its view opens.
- Sigma has no documented recovery from a lost context, so that code is ours to test.

## References

- [Frontend design](../frontend-design.md#live-run-view)
- [Frontend contract](../frontend.md)
- [Losing and restoring a WebGL context](https://wikis.khronos.org/webgl/HandlingContextLost)
