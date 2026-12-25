# ADR-005: Bounded Artifact Capture and Output Limits

**Status:** Accepted

**Date:** 2026-05-31

**Context:**

Worker output can exhaust memory or storage if it is buffered or retained
without limits.

**Decision:**

Use configurable capture defaults of **10 MiB per artifact** and **100 MiB
per run**, where 1 MiB is exactly 1,048,576 bytes. Enforce these limits while
ingesting output. Configuration must remain within approved implementation
and deployment ceilings. One artifact can be at most **64 MiB**: PostgreSQL computes its
digest over the whole value and cannot build one over 1 GB, so this leaves a wide margin
and bounds the memory a finalization uses.

The ingestion contract is:

1. Read bounded chunks into bounded intermediate buffers. Never buffer the
   complete artifact in memory or accept unbounded chunks from a source.
2. Reserve aggregate per-run capacity transactionally before capture. The
   effective artifact limit cannot exceed the remaining run budget; the
   canonical [M1 protocol](../m1-protocol.md) specifies reservation sizing,
   release, and recovery accounting.
3. Write incrementally to controlled staging storage. Retain no bytes beyond
   the configured artifact or run limit.
4. Track exact retained-byte count and compute the content digest over the
   retained bytes.
5. Record explicit observation-completeness metadata, including whether the
   capture completed normally or became incomplete and why.
6. Finalize artifacts through a controlled storage operation and establish
   the required event-to-artifact linkage, as specified in the
   [M1 protocol](../m1-protocol.md#artifact-staging-and-bounded-storage).
7. On storage failure, cancellation, or termination, perform bounded cleanup
   and preserve known execution facts independently from capture completeness.
   Do not claim that cleanup or a failure event can always be persisted.
8. If the stream ends normally after exactly the configured limit, the
   capture is not necessarily truncated. Exceedance is established only when
   additional data is observed; that excess data is not retained. Bounded
   reads may retain only the remaining permitted bytes from a bounded chunk,
   then stop retention, mark the capture incomplete, initiate attempt
   termination, and perform bounded stream cleanup. No unbounded lookahead is
   required.

**Consequences:**

**Positive:**
- Retained artifact bytes and per-run aggregate capture can be bounded.
- Completeness, exact retained size, and digest refer to the same captured
  bytes.
- Capture truncation does not erase or redefine known execution outcomes.

**Negative:**
- A partial artifact may not show enough. It keeps its reason code and is never used
  as proof that something is absent. A new run with a higher approved limit can
  capture it again.
- Concurrent captures compete for one budget. Every reservation locks the run's
  accounting row, and a database check refuses a total above the limit.

**Deferred:**

Other numeric timeout/resource ceilings, retention, and any policy for changing
limits require applicable design and deployment evidence.

**Revision note:**

This revision supersedes the earlier full-artifact `Vec` buffering,
cap-sized preallocation, `Bytes`-based storage-safety claims, deferred-event
return pattern, and claim that returning events ensures durability. The
historical goal of streaming size enforcement is retained.

**References:**

- [M1 protocol](../m1-protocol.md) — transaction, recovery, and accounting
  mechanics.
- [ADR-010](ADR-010-artifact-lifecycle-and-capture-accounting.md) — reservation
  and reconciliation.
