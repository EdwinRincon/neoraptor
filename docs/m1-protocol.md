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
   | PostgreSQL; fixed local broker protocol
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
exposes a permission-restricted Unix-domain socket, verifies the OS caller
identity, and offers only start an already approved attempt, inspect, cancel,
and stop, taking identifiers and bounded structured data, never
caller-selected images, commands, mounts, networks, or Docker options.

Worker and fixture images are trusted configuration pinned by digest. A worker
cannot access PostgreSQL, the broker socket, the Docker socket, host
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
3. **Rebuildable projections:** views derived from accepted facts with an
   explicit last-applied sequence; never an authority.

**Replay rule.** Replay and projection rebuild rebuild projections only. They
cannot authorize execution, launch a worker, contact a target, issue a dispatch
command, acquire or release a slot, create or change idempotency results,
outcome facts, artifacts, or accounting counters, mutate accepted events, or
change coordination state. Other sections refer to this rule.

A projection resumes from its `last_event_sequence`, and startup recovery examines
only runs with unresolved work. A full replay is a consistency check, not a startup
step ([ADR-001](adr/ADR-001-event-sourcing.md)).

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
`start_idempotency`, `broker_instances`, `attempt_observations`, `artifact_event_links`, or
`artifact_cleanup_log`.

**Actor binding.** A `SECURITY INVOKER` trigger limits which `actor` each role may
assert on `run_events`: control may write `operator` and `control_service`, broker
only `broker`, ingestion only `worker_report`. Which kinds each actor may record
is in [event ownership](domain-model.md#event-ownership).

**Slot and claim.** The broker reports and the control service releases: only
control updates the slot row, and only the broker updates a claim after control
creates it. A grant cannot express which broker incarnation owns a claim, so the
broker must check that itself. The slot and deployment identity rows are seeded
once and never inserted by a service.

**Operators.** Deployment tooling creates the operator row under a separate
administrative role. No service role can insert or update `operators`.

**Audited cleanup.** Ingestion alone may delete, and only staging data in
`evidence_artifacts` and `artifact_chunks`. Triggers reject deleting anything
finalized. The commit is rejected unless the same transaction adds an
`artifact_cleanup_log` row for that run, artifact, and table. Write one row per
`DELETE` statement:

- `abandoned_staging` deletes the chunks and then the artifact, so it writes two
  log rows.
- `orphaned_chunk` deletes chunks that fail recovery verification while their
  staging artifact survives, so it writes one.

The log's `artifact_id` is deliberately not a foreign key; a constraint would
block the deletion or delete the audit row with it. The trigger does not check
`deleted_row_count`.

**Finalization.** Finalizing is rejected unless the chunk bytes equal
`retained_bytes`, and empty chunks are rejected. Chunk writes lock the parent
artifact, so they cannot race finalization.

| Table | `neoraptor_control` | `neoraptor_broker` | `neoraptor_ingestion` |
|---|---|---|---|
| `operators` | SELECT | — | — |
| `fixture_config_revisions` | SELECT, INSERT | SELECT | — |
| `execution_config_revisions` | SELECT, INSERT | SELECT | — |
| `resource_limits` | SELECT, INSERT | SELECT | — |
| `deployment_identity` | SELECT | — | — |
| `runs` | SELECT, INSERT | SELECT | SELECT |
| `scope_policies` | SELECT, INSERT | SELECT | — |
| `probe_requests` | SELECT, INSERT | SELECT | — |
| `approvals` | SELECT, INSERT | SELECT | — |
| `policy_revocations` | SELECT, INSERT | SELECT | — |
| `execution_attempts` | SELECT, INSERT | SELECT | SELECT |
| `start_idempotency` | SELECT, INSERT | — | — |
| `broker_instances` | — | SELECT, INSERT | — |
| `execution_claims` | SELECT, INSERT | SELECT, UPDATE | — |
| `deployment_execution_slot` | SELECT, UPDATE | SELECT | — |
| `run_events` | SELECT, INSERT¹ | SELECT, INSERT¹ | SELECT, INSERT¹ |
| `run_projections` | SELECT, INSERT, UPDATE | — | — |
| `run_capture_accounting` | SELECT, INSERT | — | SELECT, UPDATE |
| `evidence_artifacts` | SELECT | — | SELECT, INSERT, UPDATE, DELETE² |
| `attempt_observations` | SELECT | — | SELECT, INSERT |
| `artifact_chunks` | SELECT | — | SELECT, INSERT, DELETE² |
| `artifact_event_links` | SELECT | — | SELECT, INSERT |
| `artifact_cleanup_log` | SELECT | — | SELECT, INSERT |

¹ Constrained per role to its own `actor_kind` values, above.
² Bounded by the finalized-row trigger; each `DELETE` statement is paired
with its own `artifact_cleanup_log` insert in the same transaction, above.

**Residual risk: grants are table-wide.** The database does not stop a correctly
authenticated broker from updating another attempt's claim. Every statement that
writes a scoped table must therefore name the exact `run_id`, and `attempt_id`
where the table has one, in its `WHERE` clause. Revisit this, for example with
row-level security, before serving more than one tenant or engagement.

### Transaction and ordering requirements

Every transaction that can affect admission, launch authorization, revocation,
finalization, or slot release takes its locks in this order. It may skip a class
but never return to an earlier one.

| Class | Lock |
|---|---|
| 0 | Operator status (advisory; shared for admission, exclusive for deactivation) |
| 1 | The execution slot (advisory) |
| 2 | The scoped `start_idempotency` key, through its unique constraint |
| 3 | Run authorization: policy revisions and revocations (advisory, by run) |
| 4 | Attempt, claim, and broker-incarnation rows |
| 5 | Run capture: accounting, and closing the run's capture (advisory, by run) |
| 6 | Artifact and chunk rows |
| 7 | Run event append (advisory, by run) |

PostgreSQL requires `UPDATE` privilege for a row lock, so a class uses row locks
only where every transaction taking it holds that privilege. Otherwise all of them
use the transaction-scoped `pg_advisory_xact_lock(class, hashtext(key))`. Immutable
rows need no lock.

Triggers take class 3 on every insert into `scope_policies` and `policy_revocations`,
so a policy change is strictly ordered against an authorization check however it is
written. A command that writes either table must still take the lock in class order,
before any later class.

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
attempt admitted first stays admitted; the broker's final permission check must
also require an active operator.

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
or rejected start and a `not_started` outcome change nothing, so the operator ends such
a run with `run_aborted`. That event is accepted for a `Created` or `Active` run, only
when every attempt of the run has an accepted `attempt_outcome_recorded` event and no
attempt of the run holds the execution slot; the check reads authoritative
events and live claim state after the run append lock is held, taking no
additional lock.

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

The broker performs the authoritative final permission check after receiving
live dispatch and acquiring the claim. It takes the run authorization lock, reads
the trusted clock after its last lock, and rechecks the current
approved policy, revocation, exact request, fixture and execution configuration
revisions, validity, run state, and budgets, reading authoritative events and
the live claim (never `run_projections`) inside the locked transaction, and
commits a durable `LaunchAuthorized` fact. That commit is the
launch-authorization ordering point: a revocation committed before it prevents
authorization; one committed after it initiates cancellation. The broker checks
cancellation again before starting the container. A physical race between that
check and container start cannot be eliminated or presented as a guarantee.

Create and start the container as separate operations. A crash after launch
authorization never relaunches automatically. Recovery inspects owned workers,
stops survivors, records unknown outcomes where necessary, and reenables
dispatch only after cleanup is established. Late worker reports are validated
and appended as new facts, never overwriting accepted history; reconciliation
requires explicit evidence and actor identity.

#### Current revisions

The current revision is the highest one: of a run's policies, of the fixture
configurations with the same `fixture_key`, and of all execution configurations.
Admission denies an approval that names an earlier revision of any of them, and the
broker's final permission check must do the same (`Proposed`). After a configuration
change, an approved run that has not started needs a new policy revision and approval.

A new configuration takes no lock. It applies to every check that reads it after it
commits and does not cancel a launch that is already authorized; revoke the policy to
do that.

**Creating a policy revision (Proposed).** No command exists yet. When it is written:

- a new revision is numbered `max + 1` for its run;
- the same transaction revokes the previous revision with reason
  `superseded_by_new_revision`, and the whole transaction fails if that
  revocation cannot be written.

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
conflicting or unverifiable facts fail closed. `execution_claims.outcome_knowledge`
and its reason are non-authoritative mirrors of accepted events, and later
reconciliation appends supported facts, preserving prior events. Observation
availability and evidence completeness are independent of outcome.

### Broker transition contract

The claim stores launch progress, worker presence, cancellation status, and a
non-authoritative outcome mirror as separate dimensions. Cancellation does not
roll back launch progress, and a confirmed stop can coexist with an unknown
outcome. Only the broker incarnation recorded as owner may advance an active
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
| Policy revocation | Policy revision exists, revocation not committed; operator (the `policy_revoked` event requires `actor = operator`) | Append revocation; if launch is authorized, request cancellation independently | Existing revocation returns its recorded result; conflicting payload does not overwrite | Lock order serializes against final authorization; persistence failure blocks dispatch and triggers bounded cancellation |
| Container creation | Launch authorized, no cancellation; owning broker | Commit `create_requested`, call Docker outside the transaction, then record container ID and created state | Inspect persisted identity; never create again blindly | Timeout/error is ambiguous: inspect owned resources; if absence is unproven, mark presence unknown and keep the slot |
| Container start | Creation confirmed, no cancellation; owning broker | Before the Docker call establish monotonic deadlines; commit start-requested and a wall-clock report timestamp; call Docker; record a confirmed result | Inspect; no second start | Lost acknowledgement or timeout is ambiguous: timer continues; inspect and cancel/reconcile; no unconditional repeat |
| Cancellation | Progress not conclusively stopped; control service records, owning broker acts | Set cancellation requested and append the fact; broker checks before create/start and signals stop | Idempotent; returns current state | Does not wait for the runtime deadline; an unavailable broker keeps cleanup unresolved and the slot held |
| Stop confirmation | Cancellation or launch failure, worker may exist; owning broker | Record stopped/absent only from trusted inspection evidence; append stop fact | Returns recorded state; never restarts | May coexist with an unknown outcome; uncertain presence keeps the slot |
| Artifact/result finalization | Staging exists, or a no-artifact observation is ready; outcome recorded independently; control-plane ingestion (worker data untrusted) | Atomically finalize metadata/chunks, update accounting, record observation and event linkage; unavailable creates no artifact | Same finalization identity returns the committed result; finalized content immutable | Interrupted transaction leaves staging for verification, never exposed as final; reconciliation appends facts without editing finalized evidence |
| Reconciliation | Prior broker absent, state inspected, slot occupied or `recovery_disabled`; new broker with host lock plus attributed operator/control-plane action (an operator is attributed when `actor_operator_id` is set; the `run_events_execution_reconciliation` constraint enforces it) | Append an `execution_reconciliation_recorded` event and independently established facts; preserve old events and artifacts | Same evidence reference returns the existing result; changed evidence conflicts | Ambiguous ownership or cleanup keeps dispatch disabled; no fresh launch from a historical attempt |
| Slot release | Stop/absence and cleanup established, reservation resolved, attempt state consistent; broker reports, coordinator commits | Clear the active attempt on the slot row and update live claim state (no event); outcome may remain unknown | Free slot is a no-op; mismatched attempt rejected | Failure leaves the slot held; unknown outcome never frees a slot while the worker may run |

## Artifact staging and bounded storage

Store M1 artifact chunks in PostgreSQL; do not introduce object storage or
filesystem/database atomicity. Keep these dimensions independent:

- **Artifact storage lifecycle:** `staging` or `finalized`. Finalized closes
  retained bytes and metadata to ordinary mutation; it does not imply a
  complete response.
- **Observation availability/completeness:** `Unavailable(reason)`, `Complete`,
  or `Incomplete(reason)`, recorded for the attempt even when no artifact
  exists.
- **Capture reason:** a bounded enumerated code when unavailable or incomplete,
  never an unbounded error string.
- **Execution outcome:** an independent attempt fact; never inferred from
  capture completeness.

| Observation | Artifact | Required metadata |
|---|---|---|
| Unavailable(reason) | None required or manufactured | Bounded reason; no artifact reference or retained-byte claim |
| Complete | Finalized artifact required | No reason; exact retained-byte count and digest |
| Incomplete(reason) | Finalized incomplete artifact when bytes were retained; otherwise none | Bounded reason; an existing artifact's completeness and reason agree |

A normally completed zero-byte response is `Complete`: finalize an artifact
with zero retained bytes and the digest of the empty sequence; it is not
`Unavailable`. An incomplete artifact must carry its reason code.

For each artifact:

1. Under the serialized per-run accounting transaction, compute remaining
   budget as `capture_limit - retained_bytes - reserved_bytes`. If it is zero at
   capture time (an attempt already exists), retain no artifact, reserve
   nothing, record the observation as `Incomplete(cap_exceeded)`, and perform
   bounded stream termination and cleanup as for observed excess; this is not an
   execution outcome. The case is unreachable under a valid positive per-run
   limit and is defensive. Otherwise reserve the smallest of the approved
   `artifact_capture_bytes`, the approved `run_capture_bytes` less the bytes the run
   already retains and reserves, and the remaining budget, before capture. An approval
   may allow less than the run's `capture_limit`, so the budget alone is not enough. This
   reservation is the artifact's effective limit and is stored as its
   `max_retained_bytes`. Never reserve or retain above it. Staging bytes remain
   covered by the full reservation, and accounting stays correct under
   concurrent ingestion.
2. Create staging metadata (not completed evidence) and write bounded chunks
   incrementally with ordered chunk numbers.
3. Track exact retained bytes and a digest over exactly the retained bytes;
   never retain beyond the effective artifact or run limit. A stream ending
   normally exactly at its limit may be complete; only observed additional data
   establishes excess.
4. In one transaction, finalize metadata, append `artifact_finalized` with its
   artifact/event link and `observation_recorded`, and write the attempt
   observation referencing it; commit all together. An unavailable observation
   writes only its record and event. Enforce final-content immutability through
   database roles/constraints.
5. On interruption, verify chunk ordering, lengths, retained-byte count,
   reservation, and digest. If retained bytes are complete and verifiable,
   finalize as `Incomplete(reason)`; if no observation is available, record
   `Unavailable(reason)` without a zero-byte artifact. If integrity cannot be
   established, do not expose staging as evidence; record
   unavailability/reconciliation and clean orphans under bounded rules.
6. On finalization, atomically release the full reservation, transfer exactly
   the retained byte count into per-run retained accounting, and release unused
   reservation. An unavailable observation, an incomplete one with no retained
   artifact, and abandoned staging cleanup release the reservation without
   increasing retained bytes. Never count the same bytes as both reserved and
   retained.
7. Bound all cleanup after failure or termination; detecting cap exceedance
   must not require unbounded lookahead, buffering, or draining.

### Recovery and cleanup accounting

A staging artifact is abandoned only after its capture owner is confirmed
stopped or absent and no writer can resume it; age alone does not establish
abandonment. Until then, do not clean staging data, release its reservation, or
release the slot.

On recovery, verify chunk ordering, lengths, retained-byte count, reservation,
and digest, and compare the accounting row with the artifact records:
`reserved_bytes` equals the reservations held by staging artifacts,
`retained_bytes` equals the retained bytes of finalized artifacts, counters are
nonnegative, and `reserved_bytes + retained_bytes <= capture_limit`. If every
artifact and reservation is independently verifiable, reconcile the counters in
a serialized transaction and append an `accounting_reconciliation_recorded`
event with actor, evidence references, prior and reconciled counters, and affected
artifact/attempt references (never artifact bytes). Accepted events and
finalized artifacts are never silently rewritten or deleted. Replay is not
reconciliation (see the replay rule).

If accounting disagrees and the evidence cannot establish safe totals, do not
expose or finalize unverifiable staging data, create reservations, release the
slot, or re-enable dispatch. Surface the inconsistency, and keep capture and
dispatch disabled until the state is consistent or an operator closes the run's
capture. Orphaned chunks without a trustworthy artifact/accounting
association are not automatically deleted.

#### Closing a run's capture

**Partly implemented.** The database enforces who may close a run's capture, that it
happens once, and that nothing is captured afterwards. The operator command and the
conditions it checks are `Proposed`. Decided in
[ADR-023](adr/ADR-023-event-ownership-and-scoped-reconciliation.md#closing-a-runs-capture).
Nobody can correct counters whose true values are unknown, so an operator may only
stop that run from capturing anything more.

The control service appends one `capture_closed_unverified` event, with
`actor = operator` and `actor_operator_id` set. Its transaction takes the operator
status, run capture, and run append locks, and is refused unless:

- the operator is active;
- the broker has recorded the worker stopped or absent, and no capture owner can
  resume;
- recovery has found an accounting mismatch that it could not reconcile;
- the run has no earlier `capture_closed_unverified` event (a unique index enforces
  this).

The payload holds the counters as found, the totals recomputed from artifact records,
the affected artifact IDs, and a reason code. It holds no artifact bytes.

After it commits:

- **No more capture.** Every reservation, chunk write, and finalization takes the run
  capture lock (class 5) before any artifact row, and fails if the event exists.
  Database triggers take the same lock and enforce the same rule.
- **Counters stay as they were.** The run's whole `capture_limit` counts as used, and
  recovery no longer compares or changes its accounting.
- **Evidence stays honest.** Unverifiable staging is never shown as evidence.
  Finalized artifacts keep their digests and stay readable. If the attempt has no
  observation, ingestion records `Unavailable(reason)` without changing a counter.
- **The slot can be released.** The accounting and the reservation count as resolved.
  Every other [slot release](#broker-transition-contract) condition still applies.
- **Nothing else changes.** The event sets no execution outcome or run state, and does
  not permit another attempt.

Remove abandoned staging chunks only in bounded cleanup transactions. Each
successful one atomically records an `artifact_cleanup_reconciliation_recorded`
event with actor and evidence references, affected run/attempt/artifact identifiers, the reason,
verified chunk and byte counts removed, reservation released, and the cleanup
result (no artifact bytes). An interrupted cleanup leaves its accounting and
audit transaction wholly committed or wholly rolled back.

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
readiness stays disabled. At or below it, stop new admission, initiate bounded
cancellation of active work, and perform bounded staging cleanup. Never
automatically delete finalized evidence; require operator inspection and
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
| Ingestion read buffer | 16 KiB | Bounded read granularity. |
| Artifact capture | 10 MiB | 10,485,760 retained bytes per artifact. |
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
| Artifact finalization interrupted | Staging chunks; no finalization link unless the final transaction committed | Outcome independent | Verify chunks, count, reservation, digest; atomically finalize verified bytes as incomplete(reason) or record unavailable(reason) without an artifact; clean orphans boundedly | After artifact and attempt reconciliation |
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
| Supported Linux kernel, Docker, and iptables envelope, and test topology | A named version set for the selected host is recorded, with the representative negative-reachability test list | Gate B |
| Authenticated worker-to-ingestion channel | The path by which untrusted worker output reaches bounded ingestion, its authentication, and its trust boundary are specified and reviewed; the worker keeps no database, broker-socket, or host access | Gate B |
| Credential provisioning and rotation | Creation, file permissions, expiry value, and replacement procedure are written down, with tests for missing, invalid, and expired credentials | Gate C |
| Backup approach and volume capacity | Both are recorded, and the low-space threshold is validated against the volume size | Gate C |
| Numerical deployment ceilings | Each value under [Initial engineering defaults](#initial-engineering-defaults) is confirmed or replaced by a value measured on the selected host | Gate C |
| PostgreSQL version and durability settings | Closed: [recorded above](#postgresql-authorities-and-durability) | Gate A |
| Roles, constraints, and transaction design | Closed: this protocol and the schema | Gate A |
