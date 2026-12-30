# Testing Strategy

**Audience:** engineers writing or reviewing tests. **Scope:** what must be
covered before each M1 gate. The behavior itself is defined in the contracts;
results are recorded only in [status](plan/STATUS.md). A requirement listed here
is not evidence that a test exists.

## Gate A: domain and storage

**Requests and authorization**

- Fixture keys: byte limits, ASCII syntax, both constructors, and exact
  case-sensitive binding. Unsupported schema version, method, and path are
  rejected.
- An approval binds the exact request, policy, and configuration revisions.
  Resource-limit ceilings hold.
- Policy validity just before, at, and after each end of the window. A policy
  that expires while admission waits for a lock is denied.
- An unknown or inactive operator is refused, including on a key retry.
  Deactivation and admission are strictly ordered.
- An approval of a superseded policy, fixture configuration, or execution
  configuration is denied. A revocation or new policy revision is strictly ordered
  against admission.
- Tenant or engagement mismatch fails closed.

**Admission**

- Precedence of `run_not_eligible`, `Busy`, and capture budget. A `Busy` start
  leaves the run eligible under a new key.
- One attempt per run, including under concurrent starts.
- Key reuse: an identical request returns the original result; a different run
  or request conflicts; concurrent first use commits one result; recovery
  after a lost acknowledgement and after restart.
- Recorded decisions: one `allowed` event per accepted admission, referencing its
  attempt; the first of identical denials recorded and repeats not; a denial
  leaves the key unused; no decision recorded for refusals that are not policy
  decisions; malformed decision payloads rejected by the database.

**Events and lifecycle**

- Concurrent append, stale revision, UUID retry with identical content only
  (JSONB-equivalent payloads are equal), and multi-event rollback.
- Every command takes its advisory locks in the
  [documented order](m1-protocol.md#transaction-and-ordering-requirements), and no others.
- Lifecycle derivation, with replay reaching the same state and causing no
  authorization, execution, slot, accounting, artifact, or idempotency change. Replay
  refuses a gap, a contradiction, an unknown kind or version, and another tenant's run.
- The abort predicate, including a run that never started, and serialization of abort
  against outcome append.
- Each event kind rejects every actor that does not own it.

**Capture and artifacts**

- Accounting is created with `run_created`; a reservation never exceeds the approved
  artifact limit, the approved run limit, or the remaining budget, stays correct under concurrency, and is
  released exactly once on completion, failure, abandonment, and recovery.
- Zero budget opens a zero-byte artifact that ends as `Incomplete(cap_exceeded)`, with no outcome.
- Ending exactly at the cap differs from observed excess. Zero-byte, unavailable,
  and incomplete observations stay distinct.
- Interrupted staging is recovered only after its worker stops. Unverifiable
  evidence is refused and left as it was. Finalization and event linkage are atomic, and require
  chunk bytes to equal retained bytes without gaps. An identical retry changes nothing.
- An operator can [close the capture](m1-protocol.md#closing-a-runs-capture) of a run
  whose accounting cannot be verified. Closing is refused while the worker or a capture owner may still run, when accounting is
  consistent, and a second time. Afterwards every reservation, chunk write, and
  finalization fails, including one racing the close, and no counter changes.
- Observation, outcome, and finding stay independent; an HTTP status is not a
  finding.

**Failure**

- A failed or unacknowledged commit is never reported as success, and missing
  accounting refuses a start.

**Database privileges**

- Every service connection has `current_user = session_user`.
- Each role can update only its documented tables; every other table is append-only.
  No role can assert another role's actor kind.
- Finalized artifacts and chunks are immutable for every role, including a chunk
  insert that races finalization.
- No role can delete anything.

## Gate B: broker and network

- The broker accepts only its fixed operations; claim transitions and ownership
  hold; a duplicate command creates no second launch.
- A replaced broker cannot change a claim or append an event, including one whose
  transaction was in progress when its successor registered. Its successor can finish
  its claim but not launch it.
- A crash after each launch step leaves no container that can start, and the outcome in
  [claim fencing](m1-protocol.md#claim-fencing).
- Worker output reaches the attempt that the broker named, and no other caller can open
  the socket. A stream that is cut, malformed, too long, or unread ends as described in
  the [worker output channel](m1-protocol.md#worker-output-channel), and stops the worker.
- The final permission check rejects a stale request, approval, policy,
  configuration, or operator, and is ordered against revocation.
- Expiry or revocation during execution starts bounded cancellation, and the
  deadline never exceeds policy expiry or the runtime limit.
- Owned workers are recovered before dispatch is enabled. A crash after intent
  leaves the outcome unknown and is never redispatched. An ambiguous start is not
  repeated.
- Persistence failure during execution cancels active work.
- The slot is not released while a worker may still run or the run's accounting is
  unresolved, and its release is serialized against an abort.
- Queue overload and send timeouts return explicit results.
- Cancellation has its own bounded path and is not reported as successful when it
  fails.
- The default-deny policy is inspected, and reachability is tested separately for
  worker loopback, host services, private and public addresses, metadata
  endpoints, other workers, and the approved fixture.
- The worker cannot reach the database, the broker socket, or the host.

## Gate C: controlled fixture execution

- Execution reaches only the approved fixture.
- Capture limits, cleanup, bounded shutdown, and recovery hold against real output.
- Low storage stops new work.
- Missing, invalid, and expired credentials cannot read API, artifact, or stream
  data.
- HTML and terminal control sequences render inertly, and the raw capture stays
  available separately.
- A statement for a different run or attempt affects zero rows.

## Gate D: authenticated acceptance

- The full operator workflow: authorization, execution, evidence, and recovery.
- Stream expiry, authenticated closure, and bounded cursor recovery.
- The content security policy on pages that hold the credential.

## Rules

- Run database tests on a disposable PostgreSQL instance. Apply migrations as the
  migration role and connect as the real service role, never as a superuser.
- Assert the exact error for a denial: `SQLSTATE 42501`, or the specific trigger
  or constraint. "It failed" can pass for the wrong reason.
- Pair each privilege denial with a positive control under the permitted role.
- Use controlled clocks and synchronization instead of sleeps.
- Make racing commands certainly overlap: hold a lock that both need, and release it
  once both wait.
- A test shows only what it exercises. Finite reachability tests do not prove that
  every address is blocked.
