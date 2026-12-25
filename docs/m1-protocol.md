# M1 Deployment and Execution Protocol

## Status and authority

This is the canonical proposed M1 deployment and execution protocol. Everything
below is design intent: no service, database object, authorization check,
firewall rule, frontend behavior, or test described here is implemented or
verified unless [STATUS](plan/STATUS.md) says so. See [milestones](plan/INDEX.md)
for gates.

The protocol covers one named operator, one dedicated Linux VM, one local HTTP
fixture, one fixed HTTP observation, and one active target-facing attempt, with
no arbitrary URLs or commands, exploitation, redirects, automatic target-facing
retries, or autonomous AI planning. The platform records asserted
authorization; it does not prove legal ownership or authority over a target.

Every run carries a `tenant_id` and an `engagement_id`
([ADR-012](adr/ADR-012-tenant-hierarchy.md)). M1 uses one fixed value of each
from validated deployment configuration; target execution readiness remains
disabled if either is missing or invalid. M1 permissions are not inferred from
the future tracks in [product direction](product.md).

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

PostgreSQL 18 (the official `postgres:18-alpine` image) holds M1 metadata, accepted events,
coordination, and bounded artifact chunks. A deployment sets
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

### Identifiers

Internal record and event IDs are UUIDv7, generated by the application before
the insert so that a retry reuses the same ID. Event order comes only from
`event_sequence`, never from an ID. A record ID is never a credential. A
public identifier, such as a share link, is UUIDv4; a secret, such as a token,
is at least 256 random bits.

### Per-service database roles and table privileges

Three PostgreSQL roles connect to the M1 database: `neoraptor_control` (the
loopback control service), `neoraptor_broker` (the privileged execution broker
of [ADR-013](adr/ADR-013-control-and-execution-plane-separation.md)), and
`neoraptor_ingestion` (the bounded, authenticated control-plane ingestion
boundary that validates untrusted worker output, per
[security architecture](security.md)). Each role receives only the grants its
operations in this protocol require; no role is ever granted more than
`SELECT`, `INSERT`, `UPDATE`, or `DELETE` on a named table, and no role
receives `DELETE` except the one bounded exception below. This uses ordinary
table-level `GRANT`/`REVOKE` and triggers or `CHECK` constraints, never
row-level security (RLS), which remains out of M1 scope. A migration
realizing these roles and an integration test suite exercising the
[testing.md](testing.md) requirements both exist (`crates/db`); evidence for
them is recorded in [STATUS](plan/STATUS.md). This section is the design those
tests check against.

Every table in this section lives in one dedicated schema, `neoraptor` —
never the default `public` schema. Each of the three roles additionally needs
`GRANT USAGE ON SCHEMA neoraptor TO neoraptor_control, neoraptor_broker,
neoraptor_ingestion`; `USAGE` lets a role look inside the schema at all and is
a prerequisite for every table grant below, but confers no table-level
privilege by itself. The migration must not issue `ALTER DEFAULT PRIVILEGES`
for any of the three roles: a table added by a future migration starts with
no grant to any role, and that absence, not an inherited default, is what
keeps an unreviewed table inaccessible until this document is updated to
grant it explicitly. Independent of which PostgreSQL major version is
eventually selected (tracked separately under
[Design and verification boundary](#design-and-verification-boundary)),
`REVOKE CREATE ON SCHEMA neoraptor FROM PUBLIC` is required as defense in
depth: it keeps an unrelated or compromised role from creating objects in
this schema at all, regardless of version. None of the three application
roles is ever granted `CREATE`, `ALTER`, or `DROP` on this schema or on any
object inside it; a separate migration role, used only by deployment/bootstrap
tooling when running migrations, owns that privilege. The three application
roles only ever read and write rows through the grants this section
specifies; they never run DDL.

Each service connects to PostgreSQL authenticated as its own role for every
session; no service uses `SET ROLE` to assume another's privileges, and none
connects as a superuser or a shared administrative role. If a connection
pooler is introduced, it must preserve this one-role-per-session identity
(for example, session-level pooling, or a dedicated pool per role); a
transaction-pooling mode that can detach a statement from its authenticating
role would silently defeat the actor-kind binding below and needs its own
review before use. This identity must be verified by test, not assumed:
[testing.md](testing.md) requires every service-connection test to assert
`current_user = session_user` on that connection, which is false exactly when
a transaction-pooling mode (or any other mechanism) has detached the session
from the role that authenticated it.

**Append-only enforcement.** No role is ever granted `UPDATE` or `DELETE` on
`run_events`, `scope_policies`, `probe_requests`, `approvals`,
`policy_revocations`, `fixture_config_revisions`, `execution_config_revisions`,
`start_idempotency`, `broker_instances`, `attempt_observations`,
`artifact_event_links`, or `artifact_cleanup_log` (defined below). This is
the role-level mechanism behind every schema
note that says "database roles/constraints must deny update/delete" or
"prevent update/delete." Grant `REVOKE ALL ... FROM PUBLIC` as the baseline and
add only the `SELECT`/`INSERT` grants listed below; add an explicit
`REVOKE UPDATE, DELETE` on these tables from every role as defense in depth
against a future grant added by mistake.

**Singleton slot and claim advancement.** Only `neoraptor_control` is ever
granted `UPDATE` on `deployment_execution_slot`; no role is granted `INSERT` or
`DELETE` on it (the one `slot_id = 1` row is seeded by migration, consistent
with its documented singleton constraint). This is the privilege-level
enforcement of "coordinator commits" in the broker transition contract below:
the broker reports; only the control service's role clears the slot at
release. Only `neoraptor_control` may `INSERT` an `execution_claims` row (the
initial reserved claim created during admission); only `neoraptor_broker` is
ever granted `UPDATE` on it, and only `neoraptor_broker` uses that grant
(advancing launch progress, worker presence, cancellation status, and the
outcome mirror). `neoraptor_control` has no `UPDATE` grant on
`execution_claims`: the control service's slot-release action is fully
described by clearing `deployment_execution_slot.active_attempt_id`, so it
needs no write to `execution_claims` at all; if a future design step
identifies a specific `execution_claims` column the control service must
clear at release, that grant is added then, naming the column. Neither role
is ever granted `DELETE` on `execution_claims`. This is the privilege-level
enforcement of "only the owning broker incarnation advances an active claim";
the broker instance check itself remains an application-level comparison, not
a thing a grant can express.

**Actor-kind binding on event append.** Each role's `INSERT` grant on
`run_events` is additionally constrained, by a `BEFORE INSERT` trigger (or
equivalent), to the `actor_kind` values that role may assert: `neoraptor_control`
may insert only `actor IN ('operator', 'control_service')`; `neoraptor_broker`
only `actor = 'broker'`; `neoraptor_ingestion` only `actor = 'worker_report'`.
A role can record a fact only as itself; it cannot forge another service's
attribution. This is in addition to, not instead of, the existing per-event
actor requirements in [schema.dbml](../crates/db/schema.dbml) (for example,
that `approval_recorded`, `policy_revoked`, and `run_aborted` require
`actor = operator`). The trigger that enforces this binding must be declared
`SECURITY INVOKER` (PostgreSQL's default), never `SECURITY DEFINER`: a
definer-rights trigger runs with its owner's privileges instead of the
inserting role's, which could let a role bypass its own actor-kind
restriction or silently gain privileges it was never granted. Row-level
security and definer functions are both out of M1 scope, above; this trigger
must not become a back door for either.

**The one bounded `DELETE`, and what makes it audited.** `neoraptor_ingestion`
is the only role ever granted `DELETE`, and only on `evidence_artifacts` and
`artifact_chunks`, for cleanup of abandoned staging artifacts and of orphaned
chunk rows, both described under
[Artifact staging and bounded storage](#artifact-staging-and-bounded-storage)
and [Recovery and cleanup accounting](#recovery-and-cleanup-accounting). A
trigger on each table must still reject deleting a row once its artifact (or
its parent artifact, for a chunk) is `finalized`, regardless of the deleting
role; the grant bounds *who* may delete, the trigger bounds *what* may be
deleted.

Neither the grant nor the trigger records *that* a deletion happened, so the
schema adds `artifact_cleanup_log` ([schema.dbml](../crates/db/schema.dbml)):
an append-only table that every such `DELETE` statement must be paired with,
in the same transaction, inserting one row naming the deleted table, the
affected run, the deleted artifact's identifier, how many rows that statement
removed, and a bounded cleanup reason. `artifact_cleanup_log.run_id` is a
foreign key to `runs.id`; `artifact_cleanup_log.artifact_id` is deliberately
**not** a foreign key to `evidence_artifacts` or `artifact_chunks` — a
constraint there would block the very `DELETE` the log exists to audit (or,
with `ON DELETE CASCADE`, delete the audit row along with the thing it was
meant to record). `artifact_id` is a plain historical identifier: it keeps
meaning after the row it once named is gone.

A deferred constraint trigger on each of the two tables rejects the commit
unless the same transaction inserted a log row for that run, artifact, and
table; it does not check `deleted_row_count`. The chunk trigger locks the parent
artifact row, so a chunk write cannot race finalization. Finalization is
rejected unless the chunk bytes equal `retained_bytes`, and empty chunks are
rejected.

The two cleanup reasons map to the two cases the sections above describe, and
each needs its own row because each is its own `DELETE` statement:

- **`abandoned_staging`**: removing an abandoned staging artifact deletes its
  `artifact_chunks` rows first, then its `evidence_artifacts` row, in the same
  bounded cleanup transaction. Both are `DELETE` statements against different
  tables, so both get their own `artifact_cleanup_log` row — one with
  `table_name = 'artifact_chunks'` and `deleted_row_count` equal to the number
  of chunk rows removed, one with `table_name = 'evidence_artifacts'` and
  `deleted_row_count = 1` — both naming the same `artifact_id` and `run_id`.
- **`orphaned_chunk`**: a chunk row that fails recovery verification (for
  example, a stray chunk number beyond what the verified retained-byte count
  and digest account for) is deleted on its own while its parent
  `evidence_artifacts` row survives. This is the case
  where the artifact still exists after the `DELETE`, so it must still be
  `staging`: one
  `artifact_cleanup_log` row, `table_name = 'artifact_chunks'`, naming the
  surviving artifact's id.

`neoraptor_ingestion` is the only role ever granted `INSERT` on
`artifact_cleanup_log`; `neoraptor_control` is granted `SELECT` only, so an
operator can review what was cleaned up. No role is ever granted `UPDATE` or
`DELETE` on `artifact_cleanup_log` itself. This table, not the deletion it
describes, is the audit trail.

**Rows no application role creates.** `operators`, `fixture_config_revisions`,
and `execution_config_revisions` carry a `created_by` operator reference
because an authenticated operator action can originate them during service
operation (for example, approving a new configuration revision), which is why
`neoraptor_control` holds their `INSERT` grant below. The one M1 operator row
itself is provisioned once by deployment/bootstrap tooling under a separate
administrative role before the service ever serves a request; none of the
three application roles is ever granted `INSERT` or `UPDATE` on `operators`.

**Lock order, singleton attempt, and append rules are unchanged by role.**
The per-service grants below do not relax or replace the lock-acquisition
order in [Transaction and ordering requirements](#transaction-and-ordering-requirements),
the one-attempt-per-run unique constraint already specified on
`execution_attempts` in [schema.dbml](../crates/db/schema.dbml), or the
per-run event append rules in [Per-run event append](#per-run-event-append).
Every role's transactions must still take locks in that order and append
events through that protocol; a table privilege grant is necessary, not
sufficient, enforcement.

| Table | `neoraptor_control` | `neoraptor_broker` | `neoraptor_ingestion` |
|---|---|---|---|
| `operators` | SELECT | — | — |
| `fixture_config_revisions` | SELECT, INSERT | SELECT | — |
| `execution_config_revisions` | SELECT, INSERT | SELECT | — |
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

**Residual risk: grants are table-wide, not row-scoped.** Every grant above
authorizes a role against an entire table, not the specific run, attempt, or
artifact a given statement is acting on; PostgreSQL's `GRANT`/`REVOKE` has no
built-in per-row scope (row-level security would add one, and is out of M1
scope, above). `neoraptor_broker`'s `UPDATE` on `execution_claims`, for
example, is a table-wide grant: the database does not stop a
correctly-authenticated broker statement from updating a different attempt's
row than the one it holds a claim for. This is a documented residual risk,
not a blocker for the roles item: every control-service, broker, and
ingestion statement that writes a scoped table must include that row's exact
`run_id` and, where the table has one, `attempt_id` in its `WHERE` clause —
never rely on the grant itself to narrow the statement. A Gate C integration
test must exercise this directly: a statement that targets the correct table
but a different run's or attempt's row must affect zero rows. This
requirement must be revisited, and is expected to need strengthening (for
example, with row-level security), before any milestone that serves more
than one tenant or engagement concurrently.

### Transaction and ordering requirements

Use one lock-acquisition order for every transaction that can affect
admission, launch authorization, revocation, artifact/result finalization, or
slot release. Lock only the relevant rows, in this order:

1. The singleton `deployment_execution_slot` row.
2. The scoped `start_idempotency` key row, or a conflict-safe insert for that
   unique key.
3. Request, approval, policy/revocation, and referenced immutable
   configuration rows, in stable table/key order.
4. The execution attempt, claim, and broker-incarnation rows.
5. Per-run capture-accounting rows.
6. Artifact and chunk rows.
7. The `runs` row used to append the next per-run event sequence.

Insert dependent rows only after acquiring locks in that order. A transaction
may skip classes but must not acquire a later class and then return to an
earlier one. PostgreSQL requires `UPDATE` privilege for a row lock, so a class
is row-locked only where every transaction taking it holds `UPDATE` on the
table. Otherwise all of them take the transaction-scoped advisory lock
`pg_advisory_xact_lock(class, hashtext(key))`, with the class number above: the
slot (class 1, the broker holds only `SELECT`), policy and revocation
serialization (class 3, keyed by run ID), and event append (class 7, keyed by
run ID). Immutable rows need no lock. **Commit each durable transition before calling Docker; never hold
a database transaction open across a Docker operation.** A failed transaction
or lost commit acknowledgement is not success: query by the original key or
inspect the durable claim before any retry. Event append has its own retry
contract below.

#### Per-run event append

An append request carries the run ID, a caller-supplied stable event UUID, the
expected stream revision, kind, payload, schema version, and the actor/reference
metadata the kind requires. The expected revision is append-control metadata,
and persistence-assigned recording metadata is not part of event-content
identity.

In one transaction, take the per-run advisory lock, require a valid run, then
read the current revision
(the highest accepted sequence, or zero). Resolve an existing event UUID first:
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

A transaction that appends several events (admission, artifact finalization)
takes the per-run lock once, reads the revision once, checks the expected
revision once against it, and appends its events in order, each taking the next
sequence; failure of any append rolls back all of them.

#### Admission and start idempotency

Authenticate before key lookup and structurally validate the request. The
idempotency scope is `(operator_id, operation, idempotency_key)`. Compare the
`run_id`, the `request_id`, and the complete normalized typed value exactly
(no hash or digest); a key reused for a different run or request is a mismatch
even when the normalized value is identical. Retain these identifiers, the
normalized value, and the final result for the deployment lifetime; never
silently expire or reuse a key.

Lock the slot row first, then resolve an existing scoped key. An absent-row
`SELECT` is not a reservation. The unique scoped-key constraint arbitrates
concurrent first use in the transaction that commits the final result. If
another transaction wins, resolve its committed record and compare run,
request, and normalized value: return the original result for an exact match,
`Conflict` for a mismatch, and fail closed if the result cannot be established
or is inconsistent.

For a new key, acquire the locks in order, then evaluate in this order and stop
at the first failing step:

1. Validate the request and its binding to the existing run, request, and
   referenced immutable configuration.
2. Check the exact approval and current policy/revocation. The current policy
   is the run's highest revision: an approval of an earlier revision is denied
   as superseded, whether or not that revision was revoked. A failure at step 1
   or 2 is a non-durable denial: persist no idempotency result and consume no
   key; a later request, with the same or a new key, is evaluated afresh.
3. Check run eligibility: the run is `Created` and has no attempt. Otherwise
   persist `Rejected(run_not_eligible)`.
4. Check slot availability. If the slot is occupied or `recovery_disabled`,
   persist `Busy`.
5. Check the run capture budget. If none remains, persist
   `Rejected(capture_budget_exhausted)`.
6. Only after every check passes, create the attempt and persist `Accepted`.

This is the evaluation order; lock acquisition still follows the lock order.
Read the run's attempts, claims, and lifecycle facts only after the `runs` lock
is held. `run_aborted` takes the same lock, so an abort and an admission for one
run serialize: whichever commits first decides and the other re-reads and fails
closed. M1 allows one attempt per run and creates each run's accounting with its
full budget, so `capture_budget_exhausted` is defensive and unreachable under a
valid configuration, retained for a future multi-attempt design. Missing,
ambiguous, inconsistent, expired, revoked, or unverifiable authorization,
budget, or slot state never becomes `Accepted`; fail closed without dispatch
and invent no durable result for an indeterminate prerequisite.

Create the run's `run_capture_accounting` row in the transaction that appends
the run's first event (`run_created`), with `capture_limit` set to the
configured positive per-run cap and `reserved_bytes = retained_bytes = 0`.
Admission only reads it; a missing row or non-positive limit is an
inconsistency and fails closed.

**Operator status.** The API authenticates the caller. Admission then requires
that operator to be active, inside its transaction and before the key lookup,
so a deactivated operator neither starts a run nor replays a result.
Admission holds a shared advisory lock on the operator (class 0, taken before
the slot) and a trigger on `operators` takes it exclusively, so a deactivation
and an admission are strictly ordered. An attempt admitted first stays
admitted; the broker's final permission check must also require an active
operator.

**Input formats.** An idempotency key is 1 to 128 bytes. A stored
resource-limit document (`resource_limits` in an approval or execution
configuration, and `policy_document.resource_limits`) is a JSON object with
exactly these integer keys: `execution_runtime_ms`, `connect_timeout_ms`,
`response_header_bytes`, `artifact_capture_bytes`, `run_capture_bytes`,
`worker_memory_bytes`, `worker_cpu_cores`, `worker_processes`, and
`writable_temp_bytes`. A missing or unknown key fails closed.

**Canonical admission outcomes.** Each result is committed with its
outcome-specific writes in one transaction; any failure before commit rolls
everything back.

| Submission | Result and side effects |
|---|---|
| Same key, same run, request, and normalized value | Return the original stored result/reference, even if the slot or budget has since changed. |
| Same key, different run, request, or normalized value | `Conflict`; the original record is unchanged. |
| New key, eligible run, slot occupied or `recovery_disabled` | Persist `Busy` (null approval, attempt, and rejection code) and append the `start_busy` event in the same transaction; create no attempt, slot reservation, dispatch, or queued work. The run stays `Created` and eligible, so a later start with a new key may be admitted if approval and policy are still valid and the slot is free. Takes precedence over budget exhaustion. |
| New key, run not `Created` or already has an attempt | Persist `Rejected(run_not_eligible)`. Checked before slot availability. |
| New key, slot available, no remaining run capture budget (defensive; unreachable in M1) | Persist `Rejected(capture_budget_exhausted)`. Not a capture reason or execution outcome. |
| New key, all checks pass | Atomically bind the exact request and approval; create the attempt and reserved claim; reserve the slot; append the durable dispatch intent; store the accepted key result; then dispatch only after commit. |

Both rejections store `outcome = rejected` and the structured rejection code
with null approval and attempt. They create no attempt, slot reservation,
dispatch, artifact, observation, or new run, append no run event, and leave the
run's lifecycle unchanged.

`Accepted` records committed admission only: it is not execution permission and
does not replace the broker's final check. Busy and rejected records are
durable results, not future-work instructions. After `Accepted` or
`Rejected(run_not_eligible)`, a manual retry requires a new run with a
separately authorized request and a new key.

Return a result only after commit acknowledgement. If acknowledgement is lost,
return `Indeterminate` while the outcome cannot be resolved; resolve it by
lookup or retry with the original key and exact run, request, and normalized
value. If found, return the stored result and create no attempt, event, or
dispatch; if absent with no related admission state, the same-key request may
run the normal transaction again. If records disagree or the outcome stays
ambiguous, fail closed, keep execution disabled, and never retry with a new key
or repeat dispatch. A key-based retry never dispatches.

At restart, accepted, busy, and rejected records remain authoritative
coordination state; reconcile any accepted attempt and slot through startup
recovery before enabling execution. Busy and rejected retries return their
stored results. No isolation level, PostgreSQL major version, or general
transaction-retry policy is selected. The schema is in
[schema.dbml](../crates/db/schema.dbml); its notes describe required behavior
but do not enforce it.

## Idempotency, claims, launch, and revocation ordering

An approval binds one exact request identity to its immutable policy revision,
the fixture and execution configuration revisions selected by that policy, and
approved resource limits that satisfy the policy and execution-configuration
ceilings. An attempt must reference the same request as its approval. An
accepted idempotency result references that consistent request, approval, and
attempt, its normalized data equals the referenced immutable request data, and
it has no rejection code; busy and rejected results have null approval/attempt,
busy has no rejection code, and rejected has `run_not_eligible` or the
defensive `capture_budget_exhausted`. Enforce these with composite unique and
foreign keys and CHECK/transaction rules; normalized-value or run-ID equality
alone does not establish exact approval.

**Policy revision creation and supersession (Proposed).** Neither path exists
yet. When they are written:

- the broker's final permission check denies an approval whose policy revision
  is not the run's highest, as admission does;
- a new revision is numbered `max + 1` for its run;
- creating a revision takes the run authorization lock, so it serializes
  against admission and final authorization;
- the same transaction revokes the previous revision with reason
  `superseded_by_new_revision`, and the whole transaction fails if that
  revocation cannot be written.

Run lifecycle changes only as defined in
[Run lifecycle derivation](domain-model.md#run-lifecycle-derivation): busy,
rejected, denied, and cancelled results leave an `Active` run `Active` until
the operator records `run_aborted`. That event is accepted only when every
attempt of the run has an accepted `attempt_outcome_recorded` event and no
attempt of the run holds the execution slot; the check reads authoritative
events and live claim state after the `runs` lock is held, taking no additional
lock.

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
live dispatch and acquiring the claim. It locks and rechecks the current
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
   limit and is defensive. Otherwise reserve
   `min(per_artifact_capture_cap, remaining_run_budget)` before capture; this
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
slot, or re-enable dispatch. Surface the inconsistency for operator
reconciliation and keep capture and dispatch disabled until the state is
consistent. Orphaned chunks without a trustworthy artifact/accounting
association are not automatically deleted.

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

M1 selects a statically built SvelteKit client served same-origin by the Rust
control service, with no Node SSR service. Rust owns authentication,
authorization, authoritative projections, and readiness. The client:

- is authenticated as specified above, holds the bearer credential in memory
  only, and is served with the restrictive CSP;
- receives no sensitive run data in prerendered output;
- retrieves bounded, paginated event pages and projections ordered and
  cursored by the canonical per-run sequence, never retaining a run's whole
  history;
- renders raw evidence inertly, shows backend-reported readiness and dispatch
  state separately from connection health, and shows a cancellation request
  separately from broker-confirmed stop.

Connection health shows only that the browser can reach the service; it does not
prove broker, persistence, network enforcement, worker, or policy health.
Synchronization semantics (snapshot cursor, duplicate suppression, gap
handling, reconnect, run switching) are in [frontend](frontend.md) and
[frontend design](frontend-design.md). API paths and transport details remain
to be defined.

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
| Run capture accounting disagrees with artifacts | Counters, staging, or finalized records disagree | None authorized | Stop new reservations; do not expose unverifiable staging; reconcile verified totals with an attributed event or surface the discrepancy | No until consistent; slot not released while unresolved |
| Capture cap exceeded | Retained bytes up to cap | Request may have completed or been interrupted | Retain no excess; mark incomplete; terminate and clean stream boundedly | After worker stop and cleanup |
| Policy expiry/revocation | Approval/revocation and authorization-ordering facts as committed | Effects before cancellation may exist | Before launch deny; after authorization cancel and stop boundedly | Only after current policy and slot are valid |
| Artifact finalization interrupted | Staging chunks; no finalization link unless the final transaction committed | Outcome independent | Verify chunks, count, reservation, digest; atomically finalize verified bytes as incomplete(reason) or record unavailable(reason) without an artifact; clean orphans boundedly | After artifact and attempt reconciliation |
| Worker stop/inspection failure | Stop request; no confirmed stop | Worker may still be active | Retain slot; bounded stop/inspection; surface unresolved cleanup | No |
| Worker stopped but outcome unknown | Trusted stop/absence evidence; outcome unknown | Prior effects uncertain; no worker remains | Preserve unknown outcome; release only after cleanup and a durable slot transaction | A new run, if other checks pass |
| Startup orphan or prior broker remains | Persisted slot/ownership plus host state | A worker may be active | Keep dispatch disabled; confirm old broker absent; inspect ownership; stop/reconcile; manual review of unowned ambiguous containers | No until resolved |
| Shutdown deadline exceeded | Facts persisted before the deadline | Worker may outlive the service | Report incomplete cleanup where possible; preserve recovery-disabled state | No until startup reconciliation |

## Design and verification boundary

This protocol claims no implementation or fixture-execution readiness. Gate A
(domain/storage) requires review of identity/approval relationships, event
ordering, artifact semantics and accounting, and admission/idempotency
transactions; unresolved host-specific details do not block it. Gate B
requires review of broker identity/privilege, claim transitions, deployment
compatibility, enforcement specification, ownership, cancellation, and
deadlines. Gate C additionally requires safeguards implemented and inspected on
the selected host, and Gate D requires backend, recovery, evidence, network, and
frontend evidence. M0 is closed (see [STATUS](plan/STATUS.md)); that grants no
gate.

Remaining M1 design choices and their closure criteria. A choice is closed when
its design criterion is recorded in this protocol and reviewed. Implementation
evidence is separate: it is recorded in [STATUS](plan/STATUS.md) when an
authorized task produces it and is not a precondition of the gate that permits
that task.

| Choice | Closed when | Needed before |
|---|---|---|
| Supported Linux kernel, Docker, and iptables envelope, and test topology | A named version set for the selected host is recorded, with the representative negative-reachability test list | Gate B |
| Credential provisioning and rotation | Creation, file permissions, expiry value, and replacement procedure are written down, with tests for missing, invalid, and expired credentials | Gate C |
| PostgreSQL deployment, backup, hardware assumptions, volume capacity | Major version and image (recorded: PostgreSQL 18, the official `postgres:18-alpine` image, pinned by digest, for both test containers and the eventual deployment image — chosen over the Debian-based `postgres:18` for a smaller image and because this schema has no locale-sensitive collation or text search to risk on musl's more limited locale support; revisit this choice if that changes), durability settings ([recorded](#postgresql-authorities-and-durability)), backup approach, and volume size are recorded, and the low-space threshold is validated against that size | Gate A (version, settings — recorded); Gate C (capacity) |
| Roles, constraints, and transaction design | This protocol and the schema specify the per-service database roles and their table privileges (control service, broker, ingestion; only the owning broker may advance a claim), the roles denying event update/delete, immutable revisions, the singleton slot, the one-attempt-per-run constraint, the lock order, and the append rules, and the design is reviewed and accepted | Gate A |
| Authenticated worker-to-ingestion channel | The path by which untrusted worker output reaches bounded ingestion, its authentication, and its trust boundary are specified and reviewed; the worker keeps no database, broker-socket, or host access | Gate B |
| Roles, constraints, and transaction implementation evidence | The migration realizes those roles and constraints, and the lock-order and append tests in [testing.md](testing.md) pass on an isolated database; evidence recorded in STATUS | Gate A exit (after an authorized implementation task) |
| Numerical deployment ceilings | Each default under "Initial engineering defaults" is confirmed or replaced by a value measured on the selected host | Gate C |

Implementation must add the deterministic unit/property, PostgreSQL
integration/crash-point, broker/network, and end-to-end fixture tests described
in [testing.md](testing.md).

See [ADR-001](adr/ADR-001-event-sourcing.md), [architecture](architecture.md),
[domain model](domain-model.md), [security](security.md), [runtime](runtime.md),
[frontend contract](frontend.md), [frontend design](frontend-design.md),
[testing strategy](testing.md), and [observability](observability.md).
