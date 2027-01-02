# M1 Deployment and Execution Protocol

**Audience:** engineers implementing or reviewing M1. **Scope:** the exact
deployment, authentication, storage, transaction, broker, artifact, and recovery
rules. Other documents link here instead of restating them.

**Status:** `Proposed`, except where [status](plan/STATUS.md) lists the behavior as
implemented. Gates are in [milestones](plan/INDEX.md).

## M1 scope

M1 covers one named operator, one dedicated Linux VM, one local HTTP fixture, one
fixed HTTP observation, and one active target-facing attempt. Its exclusions are
in [milestones](plan/INDEX.md#m1--restricted-local-http-observation-authorization-evidence-recovery).

Every run carries a `tenant_id` and an `engagement_id`
([ADR-012](adr/ADR-012-tenant-hierarchy.md)). M1 uses one fixed value of each from
validated deployment configuration, and execution stays disabled if either is
missing or invalid.

## Fixed request and observation

The accepted request is one configured fixture identifier and the predefined
`GET /` observation; trusted configuration supplies one fixed IPv4 endpoint and
TCP port. Neither the request nor the browser can supply or change a URL, path,
method, body, query, cookie, credential, proxy, or custom header. The client
sends only protocol-required headers derived from the fixed endpoint and does
not forward browser headers or discover proxy settings.

Fixture keys are case-sensitive ASCII matching
`[A-Za-z0-9][A-Za-z0-9._-]{0,127}` (1–128 UTF-8 bytes). Reject empty keys,
whitespace, non-ASCII characters, and any other character; do not trim, fold
case, or normalize. The same validation applies to the trusted
`FixtureConfigRevision.fixture_key` and the request's `fixture_key`; invalid
keys fail structural validation before policy evaluation or persistence. The
Rust domain constructors enforce this rule (see STATUS).

The complete normalized request value consists of `schema_version`,
`fixture_key`, `method`, and `fixed_path`. M1 compares those typed values
exactly and defines no request-byte encoding or digest. A changed
execution-relevant field requires a new request identity and fresh evaluation
and approval.

M1 disables automatic redirects and HTTP decompression. Response headers are
limited by the parser to the aggregate budget in the defaults table; retain only
bounded metadata (status, content type, content-length) and no cookie or
authentication-related headers. Client behavior must be verified before fixture
testing.

Artifacts contain **application-level HTTP response data**, not wire bytes: the
parsed status and bounded metadata plus entity-body bytes after HTTP framing and
before decompression. Raw data stays untrusted and is displayed inertly. A
response ending normally exactly at its cap may be complete; observed excess is
never retained, marks capture incomplete, initiates attempt termination, and
requires bounded stream cleanup. Incomplete observation is independent of
execution outcome.

## Deployment and trust boundaries

M1 selects one dedicated Linux VM; a remote editor or browser connects through
an SSH tunnel to a loopback-only control API. The supported execution topology
is Linux rootful Docker with its iptables backend; no other configuration is
implied.

```text
Operator browser/editor
   | SSH tunnel; authenticated same-origin API requests
   v
Loopback Rust control service (dedicated non-root account)
   | PostgreSQL only; no direct connection to the broker
   v
Privileged execution broker (separate service/account; Docker access)
   | create / inspect / cancel / stop only fixed approved worker
   v
Restricted Docker worker
   | dedicated test bridge; approved IPv4:TCP fixture only
   v
Dedicated HTTP fixture
```

The control service cannot access the Docker socket or daemon. The broker
accepts no command: it [reads admitted attempts and cancellations](#broker-process)
from PostgreSQL, which hold identifiers and bounded structured data, never
caller-selected images, commands, mounts, networks, or Docker options.

Worker and fixture images are trusted configuration pinned by digest. A worker
cannot access PostgreSQL, the Docker socket, host
credentials, or host filesystem paths. The broker's privilege is a material
risk: separate accounts reduce direct access but do not make a compromised
broker or control plane harmless.

### Network enforcement requirements

The worker and fixture use a dedicated test bridge separate from control-plane
and database networks, with no published ports. Before any worker starts, the
broker verifies the selected firewall backend and required policy; inability to
inspect or install the policy disables execution. The independently owned
policy must constrain and test:

- forwarded traffic and traffic routed to the host;
- same-bridge traffic between worker, fixture, and other peers;
- worker loopback and host services;
- the one approved fixture IPv4 address and TCP port;
- IPv6 disabled for this worker network;
- DNS and proxy paths unavailable as alternate destinations.

Do not assume `DOCKER-USER`, an "internal" network label, or `ufw` alone covers
every path. Exact rules belong to the deployment specification; none are
claimed proven. Readiness is distinct from network enforcement health. Inspect
default-deny configuration and run representative negative reachability tests
before fixture tests; they evidence only the tested paths.

## Authentication and approval

The control API binds only to loopback and accepts one named operator identity
authenticated with a high-entropy bearer credential. The credential is
provisioned outside the repository and has an explicit expiry value checked by
the service (no lifetime is selected here). The service stores only a hash of
the credential, in a protected local file owned by the control-service account
with restrictive permissions, and compares a presented credential's hash
against it in constant time. Rotation issues a new credential and replaces the
stored hash before expiry, through the replacement procedure below.
Missing, invalid, or expired credential configuration blocks service
readiness. There is no default token or unauthenticated fallback. Authenticate
every API read (run history, readiness, configuration/policy inspection,
artifact access) and every mutation.

The credential never appears in an event, diagnostic, log, URL, cookie, or
persistent browser storage; record the operator identity, never credential
material. Replacement requires a controlled service reload/restart, which
invalidates streams using the old credential. Credential expiry or replacement
does not revoke approved run policies; revocation is a separate authenticated
action and recorded fact.

The static browser client serves no sensitive run data in prerendered output.
It keeps the bearer credential in memory only, sends it in the `Authorization`
header on every request (including artifact inspection and download, by
authenticated fetch, not a credential-bearing URL), and clears it on logout,
run-independent authentication failure, or page teardown. No query-string
token, URL credential, cookie, local storage, session storage, or IndexedDB
token is permitted. Access is same-origin; cross-origin browser access is not
enabled. The control service serves the client with a Content-Security-Policy
that restricts scripts, styles, and connections to the same origin, forbids
`unsafe-inline` and `unsafe-eval` for scripts, forbids framing, and loads no
third-party code in any page that holds the credential.

Live updates use authenticated `fetch` streaming (native `EventSource` cannot
set the authorization header) with the bearer header and last accepted event
cursor in headers, parsed as an SSE-compatible stream. Invalid or expired
credentials, before or on reconnect, receive an authentication rejection. If
expiry or revocation is detected on an open stream, the server sends a bounded
terminal `auth_expired` or `auth_revoked` control message where possible and
closes the stream; the message is not a domain event, consumes no per-run
sequence, and closure is enforced even if delivery fails. The client clears
credentials only on a confirmed authentication failure or explicit
expiry/revocation indication: a network EOF alone does not prove expiry, and
recovery never reuses credentials known to be invalid.

Creating a proposal is not execution approval. An explicit authenticated
approval/start action displays and binds the exact request identity, immutable
policy revision, fixture-configuration revision, execution-configuration
revision, validity interval, and resource limits. The same operator may
approve and initiate M1; separation of duties is not claimed. A manual retry is
a new run with a separately approved request, not timeline replay, reconnect,
or client retry.

## PostgreSQL authorities and durability

PostgreSQL 18 holds M1 metadata, accepted events, coordination, and bounded
artifact chunks. Tests and deployment use the official `postgres:18-alpine` image,
pinned by digest: it is smaller than the Debian image, and this schema has no
locale-sensitive collation or text search that musl could affect. A deployment sets
`synchronous_commit = on`, `fsync = on`, `full_page_writes = on`, and data
checksums; disposable test containers make no durability claim. These settings
prove neither that storage honors flushes nor provide backup, recovery,
replication, or tamper resistance.

Keep three authority classes distinct:

1. **Authoritative domain history:** accepted, schema-versioned events (intent,
   approvals, revocations, launch authorization, accepted worker reports,
   observations, reconciliation), ordered by a durable per-run sequence, not
   timestamps.
2. **Authoritative configuration and coordination:** immutable request, policy,
   configuration, approval, revocation, idempotency, claim, ownership, and
   active-slot records, not all reconstructed from events.
3. **Projections:** views derived from accepted facts, stating the last sequence they
   include; never an authority. None is stored: each is derived when it is read.

**Replay rule.** Replay only reads. It cannot authorize execution, launch a worker, contact a target, issue a dispatch
command, acquire or release a slot, create or change idempotency results,
outcome facts, artifacts, or accounting counters, mutate accepted events, or
change coordination state. Other sections refer to this rule.

Startup recovery examines only runs with unresolved work. Replaying every run is a
consistency check, not a startup step ([ADR-001](adr/ADR-001-event-sourcing.md)).

#### Replay

**Implemented** as `load_run` in [`replay.rs`](../crates/db/src/replay.rs), which runs as
the control role. [Aborting a run](#stopping-work) applies the same derivation inside its
own transaction. The rules it applies are in the
[domain model](domain-model.md#run-lifecycle-derivation).

- **Scope.** The caller passes the tenant and engagement of the authenticated context. A
  run that belongs to another is reported as not found, like one that does not exist.
- **Read-only.** It reads one snapshot in a `REPEATABLE READ, READ ONLY` transaction, so
  the database refuses a side effect and an event appended meanwhile is not mixed in.
- **Bounded memory.** It reads 500 events at a time. Time grows with the history.
- **Fails closed.** It refuses an unknown event kind or schema version, a payload it
  cannot read, a gap, a contradiction, and an attempt or observation that differs from
  its own table. It never skips or repairs an event.

The database also refuses contradictions when they are written: a run has one
`attempt_prepared` and one `run_aborted`, and an attempt has one
`attempt_outcome_recorded`.

### Identifiers

Internal record and event IDs are UUIDv7, generated by the application before
the insert so that a retry reuses the same ID. Event order comes only from
`event_sequence`, never from an ID. A record ID is never a credential. A
public identifier, such as a share link, is UUIDv4; a secret, such as a token,
is at least 256 random bits.

### Per-service database roles and table privileges

**Implemented** in the [migration](../crates/db/migrations/0001_initial_schema.sql).
Three roles connect to the database: `neoraptor_control` (control service),
`neoraptor_broker` (execution broker), and `neoraptor_ingestion` (validates
untrusted worker output). Each gets only the grants in the table below.

**Schema and connections**

- All tables live in the `neoraptor` schema, never `public`. `CREATE` on it is
  revoked from `PUBLIC`, and only a separate migration role runs DDL.
- The migration never uses `ALTER DEFAULT PRIVILEGES`, so a new table is
  inaccessible until it is granted explicitly.
- Each service authenticates as its own role for the whole session. None uses
  `SET ROLE` or a superuser. A pooler must preserve this, because
  transaction-level pooling could detach a statement from its role and defeat the
  actor binding.
- Row-level security and `SECURITY DEFINER` functions are out of M1 scope.

**Append-only tables.** No role has `UPDATE` or `DELETE` on `run_events`,
`scope_policies`, `probe_requests`, `approvals`, `policy_revocations`,
`fixture_config_revisions`, `execution_config_revisions`, `resource_limits`,
`start_idempotency`, `broker_instances`, `attempt_observations`, or `artifact_event_links`.

**Actor binding.** A `SECURITY INVOKER` trigger limits which `actor` each role may
assert on `run_events`: control may write `operator` and `control_service`, broker
only `broker`, ingestion only `worker_report`. Which kinds each actor may record
is in [event ownership](domain-model.md#event-ownership).

**Slot and claim.** The broker reports and the control service releases: only
control updates the slot row, and only the broker updates a claim after control
creates it. A grant cannot express which broker incarnation owns a claim, so
[claim fencing](#claim-fencing) enforces that with triggers. The slot and deployment identity rows are seeded
once and never inserted by a service.

**Operators.** Deployment tooling creates the operator row under a separate
administrative role. No service role can insert or update `operators`.

**No deletion.** No role can delete anything. Recovery finalizes interrupted evidence
instead, so ingestion, which handles untrusted bytes, never needs to. Deleting evidence
after its [retention period](adr/ADR-025-run-learning-and-data-retention.md#6-retention)
needs its own role and design.

**Finalization.** The database refuses to finalize an artifact whose chunks are
missing or do not add up to `retained_bytes`, and refuses the commit unless the event,
its link, and the observation exist and agree with the artifact. Chunk writes lock the
parent artifact, so they cannot race finalization.

| Table | `neoraptor_control` | `neoraptor_broker` | `neoraptor_ingestion` |
|---|---|---|---|
| `operators` | SELECT | SELECT³ | — |
| `fixture_config_revisions` | SELECT, INSERT | SELECT | — |
| `execution_config_revisions` | SELECT, INSERT | SELECT | — |
| `resource_limits` | SELECT, INSERT | SELECT | SELECT |
| `deployment_identity` | SELECT | — | — |
| `runs` | SELECT, INSERT | SELECT | SELECT |
| `scope_policies` | SELECT, INSERT | SELECT | — |
| `probe_requests` | SELECT, INSERT | SELECT | — |
| `approvals` | SELECT, INSERT | SELECT | SELECT² |
| `policy_revocations` | SELECT, INSERT | SELECT | — |
| `execution_attempts` | SELECT, INSERT | SELECT | SELECT |
| `start_idempotency` | SELECT, INSERT | — | — |
| `broker_instances` | — | SELECT, INSERT | — |
| `execution_claims` | SELECT, INSERT | SELECT, UPDATE | — |
| `deployment_execution_slot` | SELECT, UPDATE | SELECT | — |
| `run_events` | SELECT, INSERT¹ | SELECT, INSERT¹ | SELECT, INSERT¹ |
| `run_capture_accounting` | SELECT, INSERT | — | SELECT, UPDATE |
| `evidence_artifacts` | SELECT | — | SELECT, INSERT, UPDATE |
| `attempt_observations` | SELECT | — | SELECT, INSERT |
| `artifact_chunks` | SELECT | — | SELECT, INSERT |
| `artifact_event_links` | SELECT | — | SELECT, INSERT |

¹ Constrained per role to its own `actor_kind` values, above.
² Only `id`, `run_id`, and `resource_limits_id`, to find the approved capture limits.
³ Only `id` and `active`, for the [final permission check](#launch-authorization).

**Residual risk: grants are table-wide.** The database does not stop a correctly
authenticated broker from updating the claim of another run's attempt. Every statement that
writes a scoped table must therefore name the exact `run_id`, and `attempt_id`
where the table has one, in its `WHERE` clause. Revisit this, for example with
row-level security, before serving more than one tenant or engagement.

### Transaction and ordering requirements

Every transaction that can affect admission, launch authorization, revocation,
finalization, or slot release takes its locks in this order. It may skip a class
but never return to an earlier one.

| Class | Lock |
|---|---|
| 0 | Operator status (advisory; shared for admission and launch authorization, exclusive for deactivation), and the [broker epoch](#claim-fencing) (advisory; shared for broker writes, exclusive for registration) |
| 1 | The execution slot (advisory) |
| 2 | The scoped `start_idempotency` key, through its unique constraint |
| 3 | Run authorization: policy revisions and revocations (advisory, by run) |
| 4 | Attempt, claim, and broker-incarnation rows |
| 5 | Run capture: accounting, and closing the run's capture (advisory, by run) |
| 6 | Artifact and chunk rows |
| 7 | Run event append (advisory, by run) |
| 8 | Recording a configuration (advisory, deployment-wide) |

PostgreSQL requires `UPDATE` privilege for a row lock, so a class uses row locks
only where every transaction taking it holds that privilege. Otherwise all of them
use the transaction-scoped `pg_advisory_xact_lock(class, hashtext(key))`. Immutable
rows need no lock.

Triggers take class 3 on every insert into `scope_policies` and `policy_revocations`,
so a policy change is strictly ordered against an authorization check however it is
written. A command that writes either table must still take the lock in class order,
before any later class.

Every command that writes sets these for its own transaction, whatever the server's
defaults are:

| Setting | Value | Reason |
|---|---|---|
| Isolation level | `READ COMMITTED` | A command reads after it gets a lock. A stricter level would show it the data from before the wait. |
| `idle_in_transaction_session_timeout` | 5 seconds | PostgreSQL ends a stalled transaction, which releases its locks. |
| `lock_timeout` | 10 seconds | Each lock wait is bounded. It is longer than the idle limit, so a waiting command outlasts a stalled one. |

A lock wait that runs out returns SQLSTATE `55P03` as a database error. Nothing was
written, so the same command can be retried. Every command reports a database failure as
`StorageError`, whose `is_retryable` says whether the identical request may succeed
later: an unknown commit outcome, a lost connection, a deadlock, or a timeout, but not a
refused row. The trigger that refuses writes to a closed capture also refuses, with
`55000`, any isolation level other than `READ COMMITTED`, because a role can choose its
own.

`Proposed`: the control service gives revocation and abort their own small connection
pool, so waiting starts cannot use up the connections needed to stop work.

**Commit each durable transition before calling Docker, and never hold a
transaction open across a Docker operation.** A failed transaction or lost commit
acknowledgement is not success: query by the original key or inspect the claim
before any retry.

#### Per-run event append

An append request carries the run ID, a caller-supplied stable event UUID, the
expected stream revision, kind, payload, schema version, and the actor/reference
metadata the kind requires. The expected revision is append-control metadata,
and persistence-assigned recording metadata is not part of event-content
identity.

In one transaction, take the per-run advisory lock, require a valid run, then
read the current revision
(the highest accepted sequence). Resolve an existing event UUID first:
if every caller-supplied immutable field matches, return the original accepted
result even if the retry's expected revision is now stale; otherwise return
`Conflict::EventUuidContentMismatch` without changing history. Equality covers
run ID, event UUID, kind, schema version, required actor/reference metadata,
and the JSONB-normalized payload (whitespace, key order, and escaping are not
significant). This is an append-retry identity rule only; it establishes no
provenance, integrity, or completeness. If requests on different runs race on
one UUID, the global UUID uniqueness constraint arbitrates and the loser
resolves the stored UUID by these rules.

If the UUID is new, a revision mismatch returns `Conflict::StaleExpectedRevision`
without appending; on a match, assign the next sequence, insert in the same
transaction, and return `Accepted(event_id, run_id, event_sequence,
stream_revision)` only after durable commit. The UUID and `(run_id,
event_sequence)` uniqueness constraints are backstops, not substitutes for
per-run serialization; `READ COMMITTED` suffices only when every append takes
the per-run lock and checks the revision after acquiring it.

If the commit result is ambiguous, return `Indeterminate` only while the caller
cannot tell whether it committed, and retry only with the same UUID and
identical content: an accepted match returns the original result, otherwise it
is a normal append against the current revision. After a stale revision,
reread it (never retry blindly) and retry or surface the conflict. UUID reuse
with different content is a permanent conflict. Append retries never trigger a
target-facing action.

A command with its own retry key (the run ID for run creation, the idempotency key
for admission) generates its event UUIDs itself. That key, not an event UUID, makes
its retry safe.

A transaction that appends several events (admission, artifact finalization)
takes the per-run lock once, reads the revision once, checks the expected
revision once against it, and appends its events in order, each taking the next
sequence; failure of any append rolls back all of them.

#### Recording configuration

**Implemented** in [`configuration.rs`](../crates/db/src/configuration.rs) as two
commands, which run as the control role: one records a fixture's endpoint, the other the
execution configuration (worker and fixture images, firewall profile, and resource
limits).

- Each requires an active operator, under the same class 0 lock as
  [admission](#admission-and-start-idempotency), then takes the class 8 lock. The new row
  gets the next revision, so it becomes [current](#current-revisions); the caller cannot
  choose a number.
- The caller supplies the revision ID. An identical retry succeeds and writes nothing;
  the same ID with different content is `Conflict`.
- To return to an earlier configuration, record its content again as a new revision.
- An endpoint is one private IPv4 address (`10.0.0.0/8`, `172.16.0.0/12`, or
  `192.168.0.0/16`) and a nonzero port. Images are full `sha256` digests, never tags.
  Both the domain types and the database refuse anything else.

#### Run creation

**Implemented** in [`runs.rs`](../crates/db/src/runs.rs). The caller supplies the run ID,
which identifies the request on a retry, and the authenticated operator, tenant, and
engagement. One transaction does this in order:

1. Require an active operator, under the same class 0 lock as
   [admission](#admission-and-start-idempotency).
2. Require the tenant and engagement to equal the stored deployment identity. This
   comes before any run is read, so a mismatched caller learns nothing about runs.
3. Take the run append lock and look up the run ID. An identical request succeeds and
   writes nothing, even after later events; any difference is `Conflict`.
4. Read the execution configuration with the highest revision. Its
   `run_capture_bytes` becomes the run's `capture_limit`. The caller cannot choose a
   configuration, so it cannot select an older, larger limit.
5. Insert the run, its capture accounting with both counters at zero, and
   `run_created` at sequence 1. The payload records `execution_config_revision_id` and
   `capture_limit`.

The database refuses to commit a run without its accounting and first event, whatever
code writes it, and `run_created` can only be a run's first event. After a lost
acknowledgement, return `Indeterminate` and retry the same request.

#### Preparing a start

**Implemented** in [`policy.rs`](../crates/db/src/policy.rs) and
[`approval.rs`](../crates/db/src/approval.rs) as three commands, which run as the control
role. Each requires an active operator, under the same class 0 lock as
[admission](#admission-and-start-idempotency), and a run that is `Created` and has no
attempt. The caller supplies the ID of the new record, which identifies the request on a
retry: an identical one succeeds and writes nothing, even after the run ended, and any
difference is `Conflict`. After a lost acknowledgement, return `Indeterminate` and retry
the same request.

**`create_policy`** takes the run authorization and run append locks and stores the run's
next policy revision, numbered `max + 1`.

- The caller gives the fixture key, the validity window, and the limits. The policy names
  the [current](#current-revisions) configurations; the caller cannot choose others.
- The limits must fit the current execution configuration.
- The same commit revokes the previous revision, if it is not revoked yet, with reason
  `superseded_by_new_revision`. The run has no attempt, so this never cancels work.

**`propose_request`** takes the run append lock and stores the request with
`request_proposed`. It does not check the fixture key against a policy; approval does.

**`approve_request`** takes the run authorization and run append locks and stores the
approval with `approval_recorded`.

- It names one request and one policy revision. Both are immutable, so their IDs fix
  everything the operator was shown. The configurations and limits are copied from the
  policy; narrower limits need a new policy revision.
- It then runs the evaluation that admission runs, in the same transaction, and stores
  nothing if a start would be denied. The one exception is a policy that is not valid yet,
  which can be approved in advance. A refused approval is not recorded.

#### Admission and start idempotency

The decisions behind this section are in
[ADR-011](adr/ADR-011-admission-idempotency-and-retry.md) and
[ADR-024](adr/ADR-024-recorded-authorization-decisions.md).

**Key scope.** A key is 1 to 128 bytes and is scoped to
`(operator_id, operation, idempotency_key)`. A lookup compares the `run_id` and the
`request_id`. A stored request never changes, so the same identifiers mean the same
content; reuse for a different run or request is a mismatch even when the content is
identical. Keys and their
results are kept for the deployment lifetime and are never reused.

**Operator status.** The API authenticates the caller. Admission then requires
that operator to be active, inside its transaction and before the key lookup, so
a deactivated operator neither starts a run nor replays a result. Admission holds
a shared advisory lock on the operator (class 0) and a trigger on `operators`
takes it exclusively, so a deactivation and an admission are strictly ordered. An
attempt admitted first stays admitted; [launch authorization](#launch-authorization)
requires that operator to be active again.

**Resolving a key.** Lock the slot, then look up the key. An absent row is not a
reservation: the unique constraint arbitrates concurrent first use when the final
result commits, and the loser resolves the committed record. Fail closed if a
stored result is inconsistent.

**Evaluating a new key.** Take the run authorization and run append locks, then
read the trusted clock once. Reading it earlier would let a policy expire during a
lock wait and still be accepted. Evaluate in this order and stop at the first
failure:

1. The request exists and matches its run and immutable configuration.
2. The approval matches exactly, and its policy is unrevoked, within its validity
   window, and [current](#current-revisions), as are the fixture and execution
   configurations it names. Anything superseded is denied, whether or not it was
   revoked.
3. The run is `Created` and has no attempt; otherwise `Rejected(run_not_eligible)`.
4. The slot is free; if occupied or `recovery_disabled`, `Busy`.
5. Run capture budget remains; otherwise `Rejected(capture_budget_exhausted)`.
6. Create the attempt; `Accepted`.

A policy denial at step 2 stores no idempotency result and consumes no key, so a
later request is evaluated afresh. The denial itself is recorded as
`policy_evaluated`, once per run, approval, operator, and reason. A missing or
unreadable prerequisite is an error, not a denial, and never becomes `Accepted`.

**Rate limit (Proposed).** The API accepts at most 10 start requests per minute per
operator. A refused request never reaches admission, so it stores nothing and uses no
key. This bounds the rows that `Busy` results create.

`run_aborted` takes the same run append lock, so an abort and an admission for one
run serialize and the later one re-reads state.

**Outcomes.** Each result commits with its writes in one transaction.

| Submission | Result and side effects |
|---|---|
| Same key, same run and request | The original stored result, even if the slot or budget has since changed. |
| Same key, any difference | `Conflict`; the original record is unchanged. |
| New key, policy denied | The denial; appends `policy_evaluated` (`denied`) if it is the first identical one. |
| New key, run not eligible | Stores `Rejected(run_not_eligible)`; appends no event. |
| New key, slot unavailable | Stores `Busy` and appends `start_busy`. The run stays eligible under a new key. |
| New key, no capture budget | Stores `Rejected(capture_budget_exhausted)`; appends no event. Unreachable in M1, which allows one attempt per run with a full budget; kept for a multi-attempt design. |
| New key, all checks pass | Creates the attempt and reserved claim, occupies the slot, appends `policy_evaluated` (`allowed`), `attempt_prepared`, and `dispatch_intent`, and stores `Accepted`. Dispatch happens only after commit. |

Busy and rejected results create no attempt, reservation, dispatch, artifact, or
observation. `Accepted` is committed admission, not permission to execute. After
`Accepted` or `Rejected(run_not_eligible)`, a retry is a new run with a new
approved request and key.

**Lost acknowledgement.** Return `Indeterminate`, and resolve it by retrying the
original key with the same request. A stored result is returned as is; if none
exists, the transaction runs normally. If records disagree, fail closed. Never
retry with a new key, and never dispatch from a retry.

**Capture accounting.** [Run creation](#run-creation) stores the run's
`run_capture_accounting` row. Admission only reads it; a missing row or non-positive
limit fails closed.

**Resource limits.** Configurations, policies, and approvals each reference one
immutable `resource_limits` row with these required integer columns:
`execution_runtime_ms`, `connect_timeout_ms`,
`response_header_bytes`, `artifact_capture_bytes`, `run_capture_bytes`,
`worker_memory_bytes`, `worker_cpu_cores`, `worker_processes`, and
`writable_temp_bytes`. Check constraints refuse an invalid value when it is written.

## Idempotency, claims, launch, and revocation ordering

An approval binds one exact request identity to its immutable policy revision,
the fixture and execution configuration revisions selected by that policy, and
approved resource limits that satisfy the policy and execution-configuration
ceilings. An attempt must reference the same request as its approval. An
accepted idempotency result references that consistent request, approval, and
attempt, and it has no rejection code; busy and rejected results have null approval/attempt,
busy has no rejection code, and rejected has `run_not_eligible` or the
defensive `capture_budget_exhausted`. Enforce these with composite unique and
foreign keys and CHECK/transaction rules; equal content or run ID alone does not
establish exact approval.

Run lifecycle changes only as defined in
[Run lifecycle derivation](domain-model.md#run-lifecycle-derivation). A denied, busy,
or rejected start and a `not_started` outcome change nothing, so the operator
[aborts](#stopping-work) such a run.

There is one broker instance per dedicated host, protected by an exclusive
OS-level service lock and protected deployment/instance identifiers; no
lease-timeout failover is allowed. A replacement broker cannot dispatch until
the previous process is confirmed absent and startup worker reconciliation
completes.

The database execution slot is acquired before launch and held until worker
stop/absence and required cleanup are established. A claim transitions to
claimed at most once; duplicate live commands return the existing claim state
and cannot create a second launch. Persist a unique worker identity before
container creation and record the container ID after it. A name prefix alone
never authorizes inspecting or terminating a container; verify trusted
ownership records. An unknown outcome keeps the slot only while the worker may
still run; confirmed stop/absence plus cleanup may release it without changing
the outcome. Slot release appends no event in M1 (an auditable release event is
deferred until there is an audit requirement); that audit gap is accepted, and
release is evidenced only by the slot and claim rows and the prior
`worker_stopped` event.

The broker performs the authoritative [final permission check](#launch-authorization)
after reading the admitted attempt and acquiring the claim. It checks cancellation again
before creating and before starting the container. A physical race between that check and
container start cannot be eliminated or presented as a guarantee.

Create and start the container as separate operations. A crash after launch
authorization never relaunches automatically. Recovery inspects owned workers,
stops survivors, records unknown outcomes where necessary, and reenables
dispatch only after cleanup is established. Late worker reports are validated
and appended as new facts, never overwriting accepted history; reconciliation
requires explicit evidence and actor identity.

#### Launch authorization

**Implemented** as `authorize_launch` in [`broker.rs`](../crates/db/src/broker.rs). Nothing
calls it yet. In one transaction it:

1. Takes the shared locks on the broker epoch and on the operator who started the
   attempt, then the run authorization lock, the claim row, and the run append lock.
2. Requires a claim that this broker owns, with no worker end and no cancellation request.
3. Reads the clock, after the last lock.
4. Evaluates the approval as admission does: revocation, [current revisions](#current-revisions),
   validity, exact request, and limits. The operator must also still be active.
5. Appends `launch_authorized` and advances the claim, or appends `launch_denied` with
   the [reason](domain-model.md#launch-decision-payloads), and commits.

Run state and capture budget need no second check. The run cannot be aborted while its
attempt holds the slot, and it has no other attempt that could use the budget.

The commit orders the launch against a revocation: one committed before it prevents
authorization, and one committed after it requests cancellation.

An attempt gets one decision, which a unique index enforces. A repeated call returns it
and evaluates nothing, so a denial stands even if its cause is gone. A denied attempt ends
as `not_started(denied)`.

#### Current revisions

The current revision is the highest one: of a run's policies, of the fixture
configurations with the same `fixture_key`, and of all execution configurations.
Admission and [launch authorization](#launch-authorization) deny an approval that names an
earlier revision of any of them. After a configuration
change, an approved run that has not started needs a new policy revision and approval.

[Recording a configuration](#recording-configuration) takes no lock that blocks admission.
It applies to every check that reads it after it commits and does not cancel a launch
that is already authorized; revoke the policy to do that.

#### Authoritative execution outcomes

Execution outcomes are authoritative attempt facts in the ordered event
history. An `attempt_outcome_recorded` event references its attempt and records
one of `not_started`, `completed`, `interrupted`, or `unknown`; `not_started`
carries exactly one reason (`denied`, `cancelled`, or `launch_failed`) and the
others none. A denial before an attempt exists is not an attempt outcome.
`not_established` means no accepted outcome fact exists; it is not an event and
is distinct from `unknown`.

Record `NotStarted(reason)` only when accepted facts establish the worker did
not start; a cancellation request, ambiguous Docker operation, crash, missing
reconciliation evidence, or confirmed stop does not. When facts cannot
establish whether execution started or completed, record or retain `unknown`;
conflicting or unverifiable facts fail closed. Later reconciliation appends
supported facts, preserving prior events. Observation
availability and evidence completeness are independent of outcome.

#### Stopping work

**Implemented** in [`stop.rs`](../crates/db/src/stop.rs) as two commands, which run as the
control role. Both require an active operator, under the same class 0 lock as
[admission](#admission-and-start-idempotency). Repeating either one, by any operator,
succeeds, writes nothing, and names the operator who recorded it first. After a lost
acknowledgement, return `Indeterminate` and retry the same request.

**`revoke_policy`** withdraws one policy revision of a run. It takes the run authorization
and run append locks, then stores the revocation and `policy_revoked` in one commit. If a
launch under that policy is authorized, its worker is not confirmed stopped, and no
cancellation was requested, the same commit appends `cancellation_requested`, so a crash
cannot separate the two. Stopping the worker is the broker's task (`Proposed`). Any
revision can be revoked, including one that expired or whose run ended. The caller gives
the reason `operator_requested` or `security_concern`; `superseded_by_new_revision` is
reserved for [creating a policy revision](#preparing-a-start).

**`abort_run`** ends a run by appending `run_aborted`. It takes the run append lock,
[replays](#replay) the run, and appends only if replay accepts the abort: the run is
`Created` or `Active` and its attempt, if any, has an outcome. It also requires that no
attempt of the run holds the execution slot, and takes no lock for that check. A run whose
history cannot be replayed is not aborted. An abort does not cancel anything: an attempt
that was admitted but not launched holds the slot until the broker resolves it.

### Broker transition contract

The claim stores launch progress and the worker's end; cancellation and the outcome
are events. Cancellation does not roll back launch progress, and a confirmed stop can
coexist with an unknown outcome. Only the broker incarnation recorded as owner may advance an active
claim. A new broker may perform startup/historical reconciliation only after
the previous broker is confirmed absent and the exclusive host lock is
acquired, and reconciliation never resets an old attempt for launch.

Every row below uses the lock order above (skipping irrelevant classes) and
commits its durable transition before any Docker call. Repeated commands are
state-aware and never blindly repeat create or start; an ambiguous create/start
result requires inspection by the persisted worker identity and reconciliation,
not another runtime call.

| Operation | Required prior state; owner | Durable changes | Duplicate command | Failure/recovery |
|---|---|---|---|---|
| Admission and slot reservation | Authenticated, valid new start; control service | One idempotency result with its outcome-specific writes (canonical outcomes above) | Same-key request returns the stored result; mismatch conflicts | Resolve ambiguity by original key; never repeat dispatch blindly; fail closed if unresolved |
| Broker claim | Reserved attempt and claim; slot points to attempt; broker holds the host lock and assigns itself owner once | Set owner and claimed progress; append claim fact | Same owner returns current claim; other owner rejected; no second launch | Owner mismatch or unresolved prior broker keeps dispatch disabled; no lease takeover |
| Launch authorization | Claimed, not cancelled, no create/start request, final permission valid; owning broker | Commit final check and launch-authorized fact | Returns the recorded result; authorizes nothing new | Denial prevents create; ambiguous commit is queried first |
| Policy revocation | Policy revision exists, revocation not committed; operator (the `policy_revoked` event requires `actor = operator`) | [Append revocation](#stopping-work); if launch is authorized, request cancellation in the same commit | Succeeds and names the operator who recorded it; a different reason does not overwrite | Lock order serializes against final authorization; persistence failure blocks dispatch and triggers bounded cancellation |
| Container creation | Launch authorized, no cancellation; owning broker | Commit `create_requested`, call Docker outside the transaction, then record container ID and created state | Inspect persisted identity; never create again blindly | Timeout/error is ambiguous: inspect owned resources; if absence is unproven, record no worker end and keep the slot |
| Container start | Creation confirmed, no cancellation; owning broker | Before the Docker call establish monotonic deadlines; commit start-requested and a wall-clock report timestamp; call Docker; record a confirmed result | Inspect; no second start | Lost acknowledgement or timeout is ambiguous: timer continues; inspect and cancel/reconcile; no unconditional repeat |
| Cancellation | Progress not conclusively stopped; control service records, owning broker acts | Append the fact; broker checks before create/start and signals stop | Idempotent; returns current state | Does not wait for the runtime deadline; an unavailable broker keeps cleanup unresolved and the slot held |
| Stop confirmation | Cancellation or launch failure, worker may exist; owning broker | Record stopped/absent only from trusted inspection evidence; append stop fact | Returns recorded state; never restarts | May coexist with an unknown outcome; uncertain presence keeps the slot |
| Artifact/result finalization | Staging exists, or no response arrived; outcome recorded independently; control-plane ingestion (worker data untrusted) | Atomically finalize metadata/chunks, update accounting, record observation and event linkage; unavailable creates no artifact | The same artifact ID and completeness return the committed result; a different completeness conflicts; finalized content immutable | Interrupted transaction leaves staging for verification, never exposed as final; reconciliation appends facts without editing finalized evidence |
| Reconciliation | Prior broker absent, state inspected, slot occupied or `recovery_disabled`; new broker with host lock plus attributed operator/control-plane action (an operator is attributed when `actor_operator_id` is set; the `run_events_execution_reconciliation` constraint enforces it) | Append an `execution_reconciliation_recorded` event and independently established facts; preserve old events and artifacts | Same evidence reference returns the existing result; changed evidence conflicts | Ambiguous ownership or cleanup keeps dispatch disabled; no fresh launch from a historical attempt |
| Slot release | Stop/absence and cleanup established, reservation resolved, attempt state consistent; broker reports, coordinator commits | Clear the active attempt on the slot row (no event); outcome may remain unknown | An attempt that was already released is a no-op; an unknown attempt is rejected | Failure leaves the slot held; unknown outcome never frees a slot while the worker may run |

#### Slot release guard

**Implemented** as `release_slot` in `crates/db/src/slot.rs` and triggers in the migration.
The database, not only the command, refuses an
unsafe change to the slot:

| Change | Allowed |
|---|---|
| Occupy | The slot is free and enabled, and the attempt's claim is still `reserved` and not cleaned up |
| Release | The three conditions below hold; also while `recovery_disabled` |
| Replace one attempt with another | Never |
| Set `recovery_disabled` | Always |
| Leave `recovery_disabled` | Only when the slot is free |

Release requires:

1. **Worker gone.** The broker confirmed cleanup, and a launched attempt has a
   `worker_stopped` event.
2. **Outcome recorded.** An `attempt_outcome_recorded` event exists; `unknown` is enough.
3. **Capture settled.** The run's capture is closed, or nothing is reserved or staging,
   the counters match the finalized artifacts, and a launched attempt has an observation.

The broker confirms cleanup in the claim column `cleanup_confirmed_at`, which requires
a recorded worker end: the broker must look first. Once set, the claim is final, so a released attempt can never launch. A claim can only be created
in its initial state.

The rule applies to each slot, so it does not change when there are more. One SQL function
returns the blocking reason to both the trigger and the `release_slot` command. Under
normal commands no condition can become false again, so an outdated read can only refuse
too early. Proving that the host has no stray container before dispatch is enabled again
belongs to claim fencing.

#### Claim fencing

**Implemented** for the database: the triggers in the migration and the commands in
`crates/db/src/broker.rs`. The host lock and the startup below are `Implemented` as `start`
in [`crates/broker`](../crates/broker/src/lib.rs). The Docker calls that launch a worker are
`Proposed`, and no program calls `start` yet.

A broker that was replaced must not be able to change a claim, add to a history, or
launch a worker, even if it wakes up later and does not know that it was replaced.
PostgreSQL can refuse an old broker. Docker cannot, so the Docker rules below make a late
call harmless instead.

**One broker for each host.** The broker holds an exclusive lock on a local file
(`File::try_lock`) for its whole life and exits if it cannot get it. The kernel releases
the lock when the process ends, never after a timeout, so a paused broker is not
replaced. The lock file is not inherited by child processes. Never delete it while a broker
may run: a new file with the same name would be a second lock.

**Epochs.** After it gets the host lock, a broker registers once and receives an epoch:
the next integer, stored in `broker_instances.epoch`. Only the highest epoch may write.

- Every broker transaction states its epoch in the transaction-local setting
  `neoraptor.broker_epoch`. Triggers on `execution_claims` and on the broker's inserts into
  `run_events` refuse a missing or older one with SQLSTATE `NR001`. That error is not
  retryable: the broker makes no further Docker call and exits. Both sides refuse any
  isolation level other than `READ COMMITTED`, which would hide a replacement.
- A broker transaction takes a shared advisory lock on the epoch, and registration takes
  the exclusive side, both in lock class 0. Registration therefore waits for transactions
  already in progress, and every later one from the old broker is refused.
- Registration is refused from another host, with `NR002`, while a claim is unfinished,
  because only the host where a worker ran can show that it is gone.

The epoch protects against mistakes and leftovers, not against a stolen broker
credential, which could register its own epoch.

**The claim.** A claim records only what no event or other column already says:

| Column | Meaning |
|---|---|
| `launch_progress` | Moves only along the steps below |
| `container_id` | Set once, and only after creation was requested |
| `worker_end` | Empty, `stopped`, or `absent`. Set once, after the broker looked |
| `cleanup_confirmed_at` | Set once, after `worker_end` |

```text
reserved -> claimed -> launch_authorized -> create_requested -> container_created
         -> start_requested -> worker_started
launch_authorized, create_requested, container_created, start_requested -> launch_failed
```

After `worker_end` is set, only `launch_failed` can follow. A trigger refuses any other
step, and any change of owner, worker identity, or a recorded
container ID. A step that has an event (`execution_claimed`, `launch_authorized`,
`worker_created`, `worker_started`, `launch_failed`) is refused unless that event exists.
Only the epoch that owns the claim may change `launch_progress`. A later epoch may only
record the container ID it found, the worker's end, and the cleanup, so it can finish an
old attempt but never launch it.

**Docker calls.**

1. Commit the step, then call Docker, and only if this call recorded the step. If the step
   was already recorded, or its commit is `Indeterminate`, inspect instead.
2. Name the container `neoraptor-worker-<worker identity>`. Docker refuses a second
   container with the same name. Label it with `neoraptor.deployment`, `neoraptor.attempt`,
   and `neoraptor.epoch`, the epoch that owns the claim, and use restart policy `no` without
   automatic removal.
3. Start by the recorded container ID, never by name.
4. Cleanup means removed, not stopped: Docker starts a stopped container again, but not a
   removed one. Set `cleanup_confirmed_at` only after the container is removed or inspection
   finds none.
5. The worker also ends itself at its runtime limit, so it stops even while no broker runs.

**Startup.** In this order: host lock, connection to Docker, closing the fence,
[host checks](#broker-process), registration, unfinished claims, stray containers, then
dispatch. The fence is closed first because an entry that a crashed broker left would keep
a connection open. The containers with the deployment's label are listed before any claim is
finished, because a finished claim no longer protects a container that refers to it.

A claim has no container only if Docker finds neither its name, nor its recorded ID, nor a
container that had its name in that list.

For each unfinished claim the broker finds the container by its exact name and labels,
stops it, records the worker's end, removes it, records the outcome, and confirms the
cleanup. Each step is recorded only after Docker confirms it, so after a crash the next
start continues:

| Last recorded step | What it proves | Outcome |
|---|---|---|
| `reserved` | No broker acted | None yet: it can be claimed, and every check runs again |
| `claimed` to `container_created`, or `launch_failed` | The worker did not run | `not_started(denied)` if the launch was denied, otherwise `not_started(launch_failed)` |
| `start_requested`, `worker_started` | The worker may have run | `unknown` |

A create call that Docker finishes after its broker died leaves a container that nobody
can start. Before dispatch is enabled and again before each create, the broker removes
containers that carry this deployment's label and belong to no unfinished claim. A
container without the exact name and labels is never touched; it is reported.

Dispatch stays disabled while the startup reports any of these:

| Found | What the broker does |
|---|---|
| A failed host check | Still cleans up, because removing a leftover worker makes the host safer |
| A container that is not exactly the claim's | Does not touch it; the claim stays unfinished |
| A second container that names the claim's attempt | Does not touch it; stops the claim's own worker and keeps it; the claim stays unfinished |
| A container that ran although its claim says that it did not | Stops it and keeps it as evidence; the claim stays unfinished |
| A Docker call that fails or takes more than 5 seconds | Does not record that step |
| More than 32 containers with the deployment's label, or Docker cannot list them | Touches no container; every claim stays unfinished |
| A cleanup that takes more than 60 seconds | Leaves the rest to the next start |

The startup fails instead if the lock is taken, Docker does not answer before the
registration, or the database refuses or takes more than 15 seconds to register.

**Accepted limits.** A virtual machine copied while it runs has the same host identity,
so the database refuses the older broker, but its worker continues until its own runtime
limit. Moving the broker to another host requires finishing its claims first.

**Commands** run as the broker role. Those that append an event take the claim row and then
the run append lock. A create or start request is refused once cancellation was
requested.

| Command | Result |
|---|---|
| `register_broker` | A `BrokerEpoch`, which every other command requires |
| `unfinished_claims` | Claims with an owner and no confirmed cleanup; at most one for each slot |
| `authorize_launch` | `Now`, `Already`, or `Denied`; see [launch authorization](#launch-authorization) |
| `claim_attempt`, `request_create`, `record_created`, `request_start`, `record_started`, `record_launch_failed` | `Now` or `Already`; only `Now` permits a Docker call |
| `record_worker_end`, `record_outcome`, `confirm_cleanup` | `Now` or `Already`; also for a claim of an earlier epoch |

`record_outcome` requires a recorded worker end and refuses an outcome that the claim
contradicts:

| Outcome | Requires |
|---|---|
| `completed`, `interrupted`, `unknown` | Start was requested, and the launch is not recorded as failed |
| `not_started(launch_failed)` | Start was never requested, or the launch is recorded as failed; and the launch was not denied |
| `not_started(denied)`, `not_started(cancelled)` | Start was never requested, or the launch is recorded as failed; and a `launch_denied` or `cancellation_requested` event |

#### Broker process

The program that calls the commands above, and the host it runs on. **`Proposed`**, except:

- The host setup in `deploy/host`: the fence, the input firewall, and `neoraptor-host`, which
  installs them. Those are `Tested`; [status](plan/STATUS.md) says what was tested on the
  supported host.
- The [startup](#claim-fencing), with the checks of the supported host, and one attempt
  without the [worker output channel](#worker-output-channel). Both are `Implemented` as a
  library; [status](plan/STATUS.md) says what was tested.

**Supported host.** One dedicated virtual machine. The broker checks each value in this
table at startup, and does not enable dispatch if one differs or cannot be read:

| Part | Supported |
|---|---|
| System | Debian 13, amd64, its own kernel, cgroup v2, systemd |
| Docker | Engine 29 from Docker's repository, rootful, `iptables` firewall backend, built-in seccomp profile, `live-restore` off |
| Firewall tool | `nftables` from Debian, with its own `nftables` service off |
| Fence | Loaded, exactly as in `deploy/host/fence.expected`, with no open entry |
| Input firewall | Loaded, exactly as in `deploy/host/input.expected` with the confirmed operator address and interface. The confirmed file equals `input.nft` with those settings, so rules on trial are refused. Its service is enabled |

The machine has its own network segment, never bridged into an office or home network.
PostgreSQL and the API listen on loopback only. The input firewall drops everything except:

| Traffic | Condition |
|---|---|
| To the host | Loopback, replies to connections that the host opened, new SSH from the operator's IPv4 address on the configured interface, and DHCP replies on that interface |
| Through the host | Connections that ordinary Docker bridges open, and the replies |
| Within the execution bridge | Left to the fence. The kernel shows these frames to the firewall only with `br_netfilter` loaded |

Docker forwards the published ports of containers, so they skip the rules for traffic to the
host. That is why the firewall also filters traffic through it. Nothing is routed from the
execution bridge or to it. The operator's address and the interface come from
`/etc/neoraptor/settings.nft`, so the rules contain no setting of one machine.

**Installing.** `neoraptor-host` runs as root on the supported host:

| Command | Effect |
|---|---|
| `install <operator IPv4> <interface>` | Installs the rules and services, loads the fence, and creates the Docker network. The first install also restarts Docker, so it is refused while a container runs. Does not start the input firewall |
| `try-input` | Loads the input firewall for a limited time, then removes it unless it was confirmed, so a mistake cannot lock the operator out. Refused without an SSH session from the operator's address |
| `confirm-input` | Keeps exactly the rules that were tried, also after a restart. Needs a new SSH session, which proves that the firewall lets one in |
| `uninstall` | Removes all of it |

The exact versions are recorded in [status](plan/STATUS.md) when the tests below first pass
there. A new Docker major version is supported only after they pass again. Docker Desktop is
not supported, because the broker cannot install its fence there.

**How work arrives.** The broker reads it from PostgreSQL. It has no socket and accepts no
command:

- Once a second it reads the execution slot. An attempt there with a `reserved` claim is
  the next one to launch.
- While an attempt runs, it looks for a cancellation request every 500 ms. If it cannot
  read the database for 2 seconds, it cancels the attempt itself.
- [Launch authorization](#launch-authorization) also denies an attempt admitted more than 30
  seconds earlier, with the reason `dispatch_expired`. A broker that was down never
  surprises the operator with an old start.

A request sent over a socket is lost if the control service stops between its commit and
the send, and the attempt then holds the slot forever. Reading the committed attempt cannot
lose it, and leaves no broker interface to attack.

**Network.** Two independent layers, and a launch needs both.

1. *Docker network.* The deployment creates one bridge network with a fixed name and
   subnet, `--internal`, IPv6 off, and `gateway_mode_ipv4=isolated`. The worker then has no
   default route, the host has no address or route on the bridge, and Docker does not
   resolve outside names. The subnet therefore cannot clash with a customer's addresses
   on the host. Only the fixture is attached to it permanently.
2. *Fence.* An `nftables` table of our own, in the `bridge` family, filters every frame on
   that bridge. It covers what the first layer leaves open: other containers on the same
   bridge, and other ports of the fixture.

The fence drops every frame on the bridge, and between the bridge and the host, except:

| Frame | Condition |
|---|---|
| Worker to fixture, TCP | Source MAC and address, destination address, and port are in the set `open` |
| Fixture to worker, TCP | The reverse of an entry in `open`, and never the first packet of a connection, so the target cannot connect back |
| ARP | Only between the two addresses, each with its own fixed MAC address, sent to the other side or to everyone, and without extra data |

VLAN tags and fragments are refused first, because one could otherwise match a row above.
IPv6 and ICMP match nothing and are dropped. A system service loads
the table before Docker starts, with the set empty. For each attempt the broker adds one entry, the worker's
MAC and address with the fixture's address and port, and gives it a timeout that ends 500 ms
before the attempt's deadline, also if adding it is slow. **The kernel removes the entry at that time, even if the broker has died.** Every
packet is checked against the set, so an open connection ends too.

The table counts what it drops:

| Counter | Meaning |
|---|---|
| `from_host`, `announcement` | Expected on every normal start: the host's own frames, and a container announcing its own correct address |
| `to_host`, `fragment`, `worker`, `fixture`, `unknown` | Suspicious: a rise during the attempt is reported with it |

The broker reads the counters before it opens the entry, and again while the entry still
exists. After the entry ends, repeated packets of the approved connection also raise
`worker` and `fixture`, so a later reading proves nothing. With `br_netfilter` loaded, the
kernel keeps an incomplete set of fragments before the fence, so `fragment` does not count it.

The table fails open if someone removes it, and Debian's own `nftables` service starts by
clearing every table. The setup therefore refuses to install while that service is enabled
or active, and while an attempt runs
the broker compares the table every 500 ms and cancels if it differs. It compares the rules
and the entries of `open`, not the counter values or the remaining time.

Docker's documentation supports only `iptables` rules beside its own. This table is separate
from Docker's and can only drop, but Docker does not promise that they work together, so
the tests below decide. If they fail, the fallback is the same rules through `iptables` with
`br_netfilter`, without the kernel timeout.

**Before each launch** the broker checks that the network has the settings above, that only
the fixture is attached to it, at the configured address and MAC address and with the approved image digest,
and that the loaded table equals the expected one. If a check fails, it creates nothing and
stops dispatching.

**One attempt**, with the [Docker rules](#claim-fencing) around each recorded step:

1. Claim, authorize, and compute the deadline: the earlier of the approved runtime and the
   end of the policy.
2. Create the container with the [worker restrictions](security.md#destination-and-worker-restrictions),
   the fixed worker address and MAC address, and no way for a request to change them.
3. Open the [worker output channel](#worker-output-channel).
4. Open the fence, then start. If the start is not confirmed, inspect.
5. Wait for the exit, the deadline, or a cancellation. Also compare the wall clock with the
   end of the policy every 500 ms, because timers stand still while a virtual machine is
   paused. Then read the fence counters and close the fence, also if the reading fails.
   Only then stop and remove the container, within the cancellation budget.
6. Record the end, the outcome, and the cleanup.

The broker stops a worker 1 second before its deadline, so it can read the counters and close
the fence while the entry still exists. Any stop has the same order: fence first, then the
worker. If the database, Docker, or the fence cannot be read for 2 seconds, that is a reason to
stop too. No check waits for another.

| What the broker saw | Outcome |
|---|---|
| The worker ended by itself with exit code 0 | `completed` |
| It ended by itself with another code, or ran out of memory | `interrupted` |
| The broker stopped it | `interrupted` |
| No broker watched it to its end | `unknown` |

"By itself" means that Docker showed the end before the broker closed the fence. A worker whose
connection was just cut may also exit with 0, so every later end is `interrupted`. For the same
reason the broker then lists the fence once more: if the entry vanished before the stop time,
this is a changed fence, and the outcome is `interrupted`. The exit code
says only that the program finished, and nothing about the target.

If a launch does not go as planned:

| Case | Docker shows | Result |
|---|---|---|
| No time left, or the fence did not open | Never ran | `not_started(launch_failed)` |
| Create refused | No container | `not_started(launch_failed)` |
| Create answered with a warning, because Docker may drop a limit and only warn about it | Never ran | `not_started(launch_failed)` |
| Created with a volume, because an image can declare one, and it has no size limit | Never ran | `not_started(launch_failed)` |
| Create not answered, or refused while the name is taken | Anything | A container that is exactly ours is removed. The claim stays unfinished, because Docker may still create one |
| Start refused | Never ran | `not_started(launch_failed)` |
| Start not answered | Never ran | `unknown`, because it may have run in between |
| Start refused or not answered | Ran | As in the table above |

Any error of the broker during an attempt, unlike a worker that failed, stops dispatching until
the broker starts again and cleans up.

**Privileges.** Its own account, in the `docker` group, with `CAP_NET_ADMIN` as its only
capability and its own database role. Access to Docker is close to root on that machine,
which is why the machine is dedicated and the broker takes no input except the database.

**Stopping and failing.** On `SIGTERM` it stops claiming, cancels the attempt, and exits
within the [shutdown budget](#initial-engineering-defaults). systemd restarts it 5 seconds
after a failure, and the startup order in [claim fencing](#claim-fencing) cleans up before
anything launches.

**Tests on the supported host.** Each blocked path is paired with the approved one, which
must work at the same moment:

| From the worker | Expected |
|---|---|
| Approved address and port | Reached |
| Another port of the fixture; another container on the bridge | Blocked by the fence |
| The host, a container on another bridge, a private, public, and metadata address | Blocked |
| An outside name through Docker's resolver; any IPv6 address | Blocked |
| A false source address or MAC, a VLAN tag, a fragment, sent by a test container that has `CAP_NET_RAW` | Blocked by the fence |
| From the fixture: a new connection to the worker | Blocked by the fence |
| Any other port, after the table is removed during an attempt | The broker cancels the attempt |
| The approved endpoint before the entry exists, and after it expires with the broker killed | Blocked, including an open connection |
| The approved endpoint after Docker restarts | As the fence says, not open |

Each of the two layers is also tested with the other removed. CI does not run these tests.
It runs only the tests of the rules, in private network namespaces, and of `neoraptor-host`,
with stand-ins for Docker and systemd, to catch regressions; that is not evidence for the
supported host. `crates/host-tests/tests/host.rs` holds the tests that need the real host,
and says how to run them. Those that need a broker come with it.

**Build order.** Each step is a task of its own:

1. The host setup and the fence, with the tests above. Nothing else is built if they fail.
2. The broker's start: host lock, checks, registration, and finishing old claims.
3. One attempt with a test worker, and a crash after every step.
4. The worker output channel.

The broker depends on `tokio` and on `bollard`, an existing Docker client. The output
channel also needs `serde_json`.

## Artifact staging and bounded storage

Store M1 artifact chunks in PostgreSQL; do not introduce object storage or
filesystem/database atomicity. Keep these dimensions independent:

- **Artifact storage lifecycle:** `staging` or `finalized`. Finalized closes
  retained bytes and metadata to ordinary mutation; it does not imply a
  complete response.
- **Observation availability/completeness:** `Unavailable(reason)`, `Complete`,
  or `Incomplete(reason)`, recorded once for every attempt that was launched.
- **Capture reason:** a bounded enumerated code when unavailable or incomplete,
  never an unbounded error string.
- **Execution outcome:** an independent attempt fact; never inferred from
  capture completeness.

An artifact exists exactly when response headers arrived, even if no body byte was
retained:

| Observation | Artifact | Required metadata |
|---|---|---|
| Unavailable(reason) | None | Reason; no retained-byte claim |
| Complete | Finalized, complete | No reason; exact retained-byte count and digest |
| Incomplete(reason) | Finalized, incomplete, with the same reason | Reason; exact retained-byte count and digest |

A zero-byte artifact carries the digest of the empty sequence.

#### Capture steps

**Implemented** in [`evidence.rs`](../crates/db/src/evidence.rs), which runs as the
ingestion role. Every step takes the run capture lock first. The event payloads are in the
[domain model](domain-model.md#evidence-payloads).

1. **Begin.** Requires a recorded `launch_authorized` event. Reserve the smallest of:
   - the approved `artifact_capture_bytes`;
   - the approved `run_capture_bytes`, less what the run already retains and reserves;
   - the remaining budget, `capture_limit - retained_bytes - reserved_bytes`.

   An approval may allow less than the run's `capture_limit`, so the budget alone is not
   enough. The reservation is stored as the artifact's `max_retained_bytes` and nothing
   is ever retained above it. With no budget left it is zero: the artifact opens empty
   and ends as `Incomplete(cap_exceeded)` when a body byte arrives. That is not an
   execution outcome, and is unreachable in M1, which allows one attempt per run.
2. **Append.** Store the next 1 byte to 1 MiB in one transaction, split into chunks of at
   most 16 KiB, numbered from zero without gaps. A trigger adds each chunk to the
   artifact's `retained_bytes`, so the limit holds during staging too.
   An append that does not fit is refused whole; the caller may store the part that fits
   and then finalizes as `Incomplete(cap_exceeded)`. A stream that ends exactly at its
   limit may be complete; only additional data establishes excess.
3. **Finalize.** In one transaction, make the artifact immutable, replace its
   reservation with the exact retained bytes, append `artifact_finalized` and
   `observation_recorded`, and write the link and the observation. The database
   computes the digest from the stored chunks. A `Complete` capture must have the length
   the response declared, if it declared one.
4. **No response.** Record `Unavailable(reason)` with its event. No accounting changes.

Retries are safe: the caller chooses the artifact ID, and that ID with the first
chunk number identifies an append. An identical retry changes nothing and returns the stored
result; different content under the same identity is a conflict.

Bound all cleanup after failure or termination; detecting excess must not require
unbounded lookahead, buffering, or draining.

#### Worker output channel

**`Proposed`**: the design is approved, and no code exists. How the output of an untrusted worker reaches ingestion:

```text
worker stdout -> broker (copies bytes) -> Unix socket -> ingestion -> PostgreSQL
```

The worker writes the [worker output format](adr/ADR-028-data-formats.md#worker-output) to
standard output. It gets no socket, credential, or extra network path, so its only
destination stays the approved endpoint.

**Who trusts whom.** Ingestion runs as its own process and account and owns the socket.
Only the broker's group can open it, and ingestion also checks the caller's user ID with
the kernel (`SO_PEERCRED`). The broker names the run and attempt before any worker byte, so
the worker cannot choose them. The broker does not parse worker output: the format is read
only by ingestion, which has no Docker access.

**One capture:**

1. After the container is created and before start is requested, the broker connects and
   sends the run and attempt IDs. Ingestion answers that it is ready only if that attempt's
   launch is authorized and it has no artifact or observation.
2. The broker attaches to the container's standard output, commits `start_requested`, and
   starts the container. Without a ready answer or an attached output it does not start,
   and records `launch_failed`.
3. The broker copies through one 16 KiB buffer. Ingestion runs the
   [capture steps](#capture-steps) as the bytes arrive.
4. The broker closes the connection when the output ends. Ingestion finalizes.

**How a capture ends:**

| Ingestion sees | Records |
|---|---|
| A trailer that says complete | `Complete` |
| A trailer with `source_error` or `source_unavailable` | `Incomplete`, or `Unavailable` if no response arrived, with that reason |
| More bytes than the limit | What fits, then `Incomplete(cap_exceeded)` |
| No trailer | `worker_terminated`, as `Incomplete` or `Unavailable` |
| A frame that breaks the format | `source_error`, as `Incomplete` or `Unavailable` |

The worker may state only the two reasons in the second row.

**Limits and failure:**

- A slow ingestion slows the worker, because nothing in between stores output. The
  container uses the `none` log driver, so Docker keeps no unlimited copy on disk.
  Standard error is not attached.
- When ingestion stops reading or dies, the broker cancels the attempt. It must stop the
  container itself: Docker discards the output of a container whose reader is gone and
  lets it run.
- When the broker dies, ingestion sees the end of the stream without a trailer. The next
  broker removes the container.
- Ingestion drops a connection that outlives the attempt's approved runtime plus the
  create/start and cancellation budgets.
- An attempt left without an observation is settled by [recovery](#recovery-and-capture-accounting).
  Ingestion runs it at startup and every 5 seconds while such a run exists. The execution
  slot allows at most one.

**Accepted limit.** A compromised broker could forge output. It already controls the
worker, so this gives it nothing new.

A remote runner ([ADR-013](adr/ADR-013-control-and-execution-plane-separation.md)) can send
the same bytes over its own connection, because the format does not depend on the socket.

### Recovery and capture accounting

**Implemented** as `recover_capture` in [`recovery.rs`](../crates/db/src/recovery.rs),
which runs as the ingestion role. Nothing calls it yet. Ingestion must run it for each
unsettled run when it starts, before it accepts output: it ends a capture still in
progress as incomplete.

It takes the run capture lock and, in one transaction:

1. Refuses unless every launched attempt has a `worker_stopped` event.
2. Verifies the evidence: chunks numbered without gaps that add up to each artifact's
   `retained_bytes`, the digest of each finalized artifact, and a total within
   `capture_limit`. If anything fails, it writes nothing and reports the reason. The
   evidence stays hidden, and the slot and dispatch stay blocked, until an operator
   closes the run's capture.
3. Compares the run's counters with the verified artifacts. `reserved_bytes` must equal
   the reservations of staging artifacts and `retained_bytes` the bytes of finalized
   ones. If not, it replaces them and appends `accounting_reconciliation_recorded`.
4. Gives each launched attempt without an observation one: its staging artifact is
   finalized as `Incomplete(recovery_interrupted)`, or it becomes
   `Unavailable(recovery_interrupted)` if no response arrived.

Finalizing also stops a late writer, whose next chunk is refused. Recovery never deletes
or rewrites accepted events or finalized artifacts, and repeating it writes nothing.
Its cost grows with the bytes the run retains, which `capture_limit` bounds. Replay is
not recovery (see the replay rule).

#### Closing a run's capture

**Implemented** as `close_capture` in [`recovery.rs`](../crates/db/src/recovery.rs),
which runs as the control role. No API calls it yet. Decided in
[ADR-023](adr/ADR-023-event-ownership-and-scoped-reconciliation.md#closing-a-runs-capture).
Nobody can correct counters whose true values are unknown, so an operator may only
stop that run from capturing anything more.

The control service appends one `capture_closed_unverified` event, with
`actor = operator` and `actor_operator_id` set. Its transaction takes the operator
status, run capture, and run append locks, and is refused unless:

- the operator is active;
- every launched attempt has a `worker_stopped` event;
- the evidence fails the same verification that recovery uses, repeated here instead of
  trusting an earlier report;
- the run has no earlier `capture_closed_unverified` event (a unique index enforces
  this).

The payload is in the [domain model](domain-model.md#evidence-payloads). A repeat by the
same operator succeeds and writes nothing; another operator is told it is closed.

After it commits:

- **No more capture.** Every reservation, chunk write, and finalization takes the run
  capture lock (class 5) before any artifact row, and fails if the event exists.
  Database triggers take the same lock and enforce the same rule.
- **Counters stay as they were.** The run's whole `capture_limit` counts as used, and
  recovery no longer compares or changes its accounting.
- **Evidence stays honest.** Unverifiable staging is never shown as evidence.
  Finalized artifacts keep their digests and stay readable. If the attempt has no
  observation, recovery records `Unavailable(integrity_failure)` without changing a
  counter.
- **The slot can be released.** The accounting and the reservation count as resolved.
  Every other [slot release](#broker-transition-contract) condition still applies.
- **Nothing else changes.** The event sets no execution outcome or run state, and does
  not permit another attempt.

Artifact bytes never go in event JSON. The digest covers retained
application-level bytes and is not proof of provenance if a privileged actor can
rewrite both content and digest. Reconciliation never modifies finalized bytes,
digest, completeness, or event linkage.

Use a dedicated bounded data volume as the outer capacity boundary, accounting
for PostgreSQL data, projections, evidence copies, WAL, indexes/TOAST, staging
and finalized chunks, event/idempotency/coordination rows, diagnostics,
temporary storage, orphans, and finalization headroom; neither capture caps nor
`max_wal_size` bounds total disk use. The initial low-space stop is `max(2 GiB, 10% of
configured usable volume capacity)`, a provisional admission threshold, not a
storage guarantee; it must be positive and below usable capacity or execution
readiness stays disabled. At or below it, stop new admission, and initiate bounded
cancellation of active work. Never automatically delete evidence; require operator inspection and
explicit reconciliation before re-enabling execution.

## Initial engineering defaults

Proposed starting values, not verified limits or measurements. Configuration is
validated against deployment ceilings.

| Setting | Initial value | Meaning |
|---|---:|---|
| Active target-facing attempts | 1 | Deployment-wide slot; no backlog. |
| Start requests | 10 per minute per operator | Enforced by the API before admission. |
| Docker create/start budget | 5 seconds | Monotonic, combined; validate on the host. |
| Worker execution runtime | 15 seconds | Monotonic, from immediately before Docker start; never extended by a late acknowledgement or observed start. |
| Connect timeout | 2 seconds | Monotonic, from connection attempt start. |
| Response-header budget | 32 KiB | Aggregate, enforced while parsing. |
| Ingestion read buffer | 16 KiB | Bounded read granularity; also the largest stored chunk. |
| Artifact capture | 10 MiB | 10,485,760 retained bytes per artifact; at most 64 MiB can be approved. |
| Per-run capture | 100 MiB | 104,857,600 retained bytes per run. |
| Worker memory / CPU / processes | 256 MiB / 1 CPU / 32 | Container ceilings. |
| Writable temporary storage | 16 MiB | Worker ceiling. |
| Cancellation grace | 2 seconds | Graceful stop allowance. |
| Force-stop/inspection | Up to 3 additional seconds | Bounded attempt to establish stop. |
| Service shutdown | 15 seconds total | Includes admission stop, cancellation, worker cleanup, and task shutdown. |

Policy validity uses a trusted wall clock at final authorization, and expiry is
translated to a monotonic deadline. Before Docker start, the broker establishes
a start-operation deadline within the create/start budget and starts the
15-second execution timer; the enforcement deadline is the earlier of that timer
and the monotonic policy-expiry deadline. Observed worker-start time is
reporting data, not a timer start. A Docker timeout or lost acknowledgement
does not prove create/start did not occur: inspect the owned resource and
preserve ambiguity until reconciled. In-process timers do not survive process
death; startup recovery inspects and stops surviving workers.

Cancellation starts immediately on request, detected expiry/revocation, or an
exceeded operation deadline, and never waits for the 15-second runtime. Allow up
to 2 seconds for graceful cancellation and up to 3 more for force-stop and
inspection, within the 15-second shutdown budget. If stop/absence is not
established by the deadline, retain the slot, record incomplete cleanup where
possible, and require startup reconciliation.

## Static frontend and browser synchronization

The client's credentials and streams follow
[Authentication and approval](#authentication-and-approval). Its delivery, state,
and synchronization are in the [frontend contract](frontend.md).

## Failure and recovery matrix

Expected M1 behavior. New execution stays disabled whenever ownership,
persistence, authorization, network readiness, or cleanup cannot be
established.

| Failure point | Known durable facts | Possible target effects | Recovery action | New execution permitted? |
|---|---|---|---|---|
| Failure before intent commit | No accepted intent | None | Query by original key; no new-key resubmission | After reconciliation confirms none accepted |
| Commit acknowledgement lost | Commit may or may not have succeeded | None inferable; dispatch is separate and post-commit | Look up by original key and exact request; return the stored result; never dispatch from the retry; unresolved state stays disabled | After durable state and readiness are resolved |
| Restart with accepted, busy, or rejected result | Result durable; accepted attempt/slot may need reconciliation | Existing accepted attempt only | Return the stored result for an exact retry; reconcile accepted live state first | No until reconciled and ready |
| Duplicate broker command | Existing durable claim/attempt | Existing launch only | Return/inspect the existing claim; no repeat create/start | No additional attempt while occupied |
| Final-check denial | Denial and claim/attempt facts if persisted | No launch if denial precedes container start | Release slot only after broker confirms no worker exists and cleanup is complete | A new run, after durable cleanup and policy/config correction |
| Crash before container creation | Intent/claim/authorization may exist | No worker if absence is established | Inspect ownership and Docker inventory; record launch failure, or unknown if uncertain | After ownership and cleanup reconciliation |
| Crash after creation, or after start before acknowledgement | Durable worker identity; container ID may be missing | Worker may contact fixture | Reconcile by trusted identifiers; stop survivor; preserve unknown outcome | No until stop/cleanup is established |
| Persistence failure during capture | Prior accepted facts only; failure may be unpersistable | Worker may already have contacted fixture | Stop dispatch; cancel active work; bounded stream cleanup; preserve known facts and uncertainty | No until persistence and recovery are healthy |
| Run capture accounting disagrees with artifacts | Counters, staging, or finalized records disagree | None authorized | Stop new reservations; do not expose unverifiable staging; reconcile verified totals with an attributed event; otherwise an operator may [close the run's capture](#closing-a-runs-capture) | No until consistent or closed; slot not released while unresolved |
| Capture cap exceeded | Retained bytes up to cap | Request may have completed or been interrupted | Retain no excess; mark incomplete; terminate and clean stream boundedly | After worker stop and cleanup |
| Policy expiry/revocation | Approval/revocation and authorization-ordering facts as committed | Effects before cancellation may exist | Before launch deny; after authorization cancel and stop boundedly | Only after current policy and slot are valid |
| Artifact finalization interrupted | Staging chunks; no finalization link unless the final transaction committed | Outcome independent | Verify chunks, count, reservation, digest; atomically finalize verified bytes as incomplete(reason) | After artifact and attempt reconciliation |
| Worker stop/inspection failure | Stop request; no confirmed stop | Worker may still be active | Retain slot; bounded stop/inspection; surface unresolved cleanup | No |
| Worker stopped but outcome unknown | Trusted stop/absence evidence; outcome unknown | Prior effects uncertain; no worker remains | Preserve unknown outcome; release only after cleanup and a durable slot transaction | A new run, if other checks pass |
| Startup orphan or prior broker remains | Persisted slot/ownership plus host state | A worker may be active | Keep dispatch disabled; confirm old broker absent; inspect ownership; stop/reconcile; manual review of unowned ambiguous containers | No until resolved |
| Shutdown deadline exceeded | Facts persisted before the deadline | Worker may outlive the service | Report incomplete cleanup where possible; preserve recovery-disabled state | No until startup reconciliation |

## Design and verification boundary

The gates and what each permits are in [milestones](plan/INDEX.md). A choice
below is closed when its criterion is recorded here and reviewed. Implementation
evidence is separate and is recorded in [status](plan/STATUS.md).

| Choice | Closed when | Needed before |
|---|---|---|
| Supported Linux kernel, Docker, and iptables envelope, and test topology ([design](#broker-process)) | A named version set for the selected host is recorded, with the representative negative-reachability test list | Gate B |
| Authenticated worker-to-ingestion channel | Closed: [worker output channel](#worker-output-channel) | Gate B |
| Credential provisioning and rotation | Creation, file permissions, expiry value, and replacement procedure are written down, with tests for missing, invalid, and expired credentials | Gate C |
| Backup approach and volume capacity | Both are recorded, and the low-space threshold is validated against the volume size | Gate C |
| Numerical deployment ceilings | Each value under [Initial engineering defaults](#initial-engineering-defaults) is confirmed or replaced by a value measured on the selected host | Gate C |
| PostgreSQL version and durability settings | Closed: [recorded above](#postgresql-authorities-and-durability) | Gate A |
| Roles, constraints, and transaction design | Closed: this protocol and the schema | Gate A |
