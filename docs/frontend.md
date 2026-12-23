# Frontend Contract

**Audience:** engineers building the client and its API. **Scope:** delivery,
client state, and synchronization. Screens and wording are in
[frontend design](frontend-design.md); credentials and stream authentication are
in the [M1 protocol](m1-protocol.md#authentication-and-approval).

**Status:** `Proposed`. No client, API, or frontend dependency exists yet.

## Delivery

The client is a statically built SvelteKit app served same-origin by the Rust
control service, with no Node server. Prerendered output contains no run data.
The server owns authentication, authorization, projections, and readiness; the
client only displays them. It uses the same authenticated API as any other
client ([ADR-019](adr/ADR-019-api-first-integration-surface.md)).

No API contract exists yet. It must be reviewed before the first endpoint or
screen is built.

## Client state

The client holds one bounded page of events, the current projection with its
cursor, the synchronization state, and view controls. It never keeps a run's full
history or raw artifact contents in global state.

## Synchronization

The per-run event sequence is the only ordering key and cursor. Timestamps are
for display.

1. **Start** from a projection and page that share one `as_of_sequence`, then
   subscribe strictly after it. If the projection lags the server's high-water
   mark, fetch the missing pages before showing the view as synchronized.
2. **Duplicates:** discard by `(run_id, sequence)`.
3. **Gap:** stop applying events, show `syncing`, fetch the missing bounded
   pages, then resume.
4. **Reconnect** after the last contiguous sequence. If that cursor is no longer
   available, replace the projection, page, and cursor together.
5. **Run switch:** abort requests, close the stream, clear the previous run's
   data and selections, then start again from step 1.

If synchronization cannot be established, show the view as stale. A working
connection does not prove that the history is complete.
