# Project Status

**Audience:** everyone. **Scope:** what is implemented, the evidence for it, and
what is open. This is the only document that records verification results.

## Current state

| Gate | State |
|---|---|
| M0 design baseline | Closed at `7ce5b0b` |
| M1 Gate A: domain and storage | Closed at `b5f37c4`; the [required coverage](../testing.md#gate-a-domain-and-storage) passes |
| M1 Gate B: broker and network | Blocked by the [deferred items](#deferred-items) |
| M1 Gate C: fixture execution | Blocked; not authorized |
| M1 Gate D: full acceptance | Blocked |

Closing a gate grants no permission by itself; each task needs explicit
authorization.

## Implemented and verified

**Domain (`crates/domain/src/domain.rs`)**

- Request validation, including the fixture-key syntax, and resource limits.
- Binding of request, policy, configuration, and approval, with the approving
  principal recorded.
- Authorization decisions that distinguish a policy not yet valid from an expired
  one.
- Run lifecycle values, with required tenant and engagement identifiers, and
  separate outcome and observation values.
- [Run state derived from events](../domain-model.md#run-lifecycle-derivation), refusing
  an incomplete or contradictory history (`crates/domain/src/replay.rs`).
- `decide_admission`: the precedence of eligibility, slot, and budget.

**Capture accounting (`crates/domain/src/capture.rs`)**

- Reserving and settling evidence bytes without passing a run's limit
  ([ADR-010](../adr/ADR-010-artifact-lifecycle-and-capture-accounting.md)).

**Persistence (`crates/db`)**

- The initial migration: schema, three service roles, grants, and the triggers and
  constraints for actor binding, event ownership, finalized-row immutability, byte
  accounting.
- Resource limits, requests, and response metadata in typed columns, checked by the
  database ([ADR-028](../adr/ADR-028-data-formats.md#schema-changes)).
- Refusal of any reservation, artifact write, or chunk write after a run's capture is
  closed, including one that races the closure
  ([ADR-023](../adr/ADR-023-event-ownership-and-scoped-reconciliation.md#closing-a-runs-capture)).
- [Recording configuration](../m1-protocol.md#recording-configuration): fixture endpoints
  and execution configurations. Only private IPv4 endpoints and images pinned by digest
  are accepted.
- Run creation, refusing a tenant or engagement that is not the deployment's. The
  database refuses a run without its capture accounting and `run_created` event
  ([protocol](../m1-protocol.md#run-creation)).
- [Preparing a start](../m1-protocol.md#preparing-a-start): creating a policy revision,
  proposing a request, and approving it. An approval that could not start is refused.
- Per-run event append (ADR-009).
- [Fixed isolation and bounded waits](../m1-protocol.md#transaction-and-ordering-requirements)
  for every command that writes. The command tests run with a `REPEATABLE READ` server
  default.
- Admission with start idempotency (ADR-011), including checks for an active operator
  and for [current](../m1-protocol.md#current-revisions) policy and configurations.
- Strict ordering of admission against a revocation or a new policy revision, enforced
  by triggers.
- Recorded authorization decisions (ADR-024). The clock is read after the last
  lock, so a policy that expires during a lock wait is denied.
- Evidence capture: reservation, chunk storage, finalization, and observation
  ([protocol](../m1-protocol.md#capture-steps)). The database computes digests and
  refuses evidence without matching events.
- Capture [recovery](../m1-protocol.md#recovery-and-capture-accounting) and
  [closing](../m1-protocol.md#closing-a-runs-capture) of a run whose evidence cannot be
  verified. Nothing calls capture or recovery yet: no worker exists.
- Loading a run by [replay](../m1-protocol.md#replay), in a read-only transaction, only
  for its own tenant and engagement.
- [Stopping work](../m1-protocol.md#stopping-work): revoking a policy, which also requests
  cancellation of a launch under it, and aborting a run. The broker stops a worker on such a request.
- The [slot release guard](../m1-protocol.md#slot-release-guard): the database refuses to
  hand the slot over before the worker is confirmed gone, its outcome recorded, and its
  capture settled.
- [Claim fencing](../m1-protocol.md#claim-fencing) in the database, and the broker's
  commands: a replaced broker can write nothing, a launch is recorded one step at a time,
  and a later broker can finish a launch but not continue it. The broker calls
  them.
- [Launch authorization](../m1-protocol.md#launch-authorization), the broker's final
  permission check: decided once for each attempt, strictly ordered against a revocation
  and an operator's deactivation, and recorded either way.

**Broker startup (`crates/broker`)**

- [Startup](../m1-protocol.md#claim-fencing): the host lock, closing the fence, the host
  checks, registration, finishing old claims, and removing stray containers. Tested with
  real PostgreSQL and Docker. It is a library: no program calls it yet.
- The judgement of the host checks is tested with made-up values. On the supported host,
  every check passes and a leftover fence entry is closed: `crates/broker/tests/host.rs`
  holds those two tests, which CI does not run.

**One attempt (`crates/broker`)**

- [Launching, watching, and stopping](../m1-protocol.md#broker-process) one worker. Its
  rules are tested with made-up values: the deadline, the comparison of the fence, the
  counters, the network and fixture checks, the worker's configuration, and the outcome. So
  is the refusal to claim while dispatch is disabled.
- Whole attempts ran on the supported host with a test worker, the installed fence, real
  Docker, and a real database: normal ends, every reason to stop, launches that fail, and a
  broker killed at each of 11 launch steps and then restarted.
  `crates/host-tests/tests/attempt.rs` holds these tests, which CI does not run.

**Network fence (`deploy/host/fence.nft`)**

- The [fence rules](../m1-protocol.md#broker-process): only the approved TCP connection and
  the ARP that it needs pass between the worker and the fixture, only while the attempt's
  entry exists, and suspicious frames are counted. Tested between simulated containers in
  private network namespaces, and with real Docker on the supported host.

**Input firewall (`deploy/host/input.nft`)**

- The [firewall rules](../m1-protocol.md#broker-process): from outside, only SSH from the
  operator reaches the host, published container ports are not reachable, and nothing is
  routed from or to the execution bridge. Tested in private network namespaces. On the
  supported host, only this was tested: the operator's machine reached SSH, but no other
  port of the host and no published container port, and the tests with real Docker passed
  with the firewall on, also with `br_netfilter` loaded. SSH from another address was not
  tried there.

**Host setup (`deploy/host/neoraptor-host` and its services)**

- [Installing and removing](../m1-protocol.md#broker-process) the rules, their services,
  and the Docker network, and trying the input firewall with a timed rollback. Tested in
  private namespaces with stand-ins for `docker`, `systemctl`, and `systemd-run`, and used
  on the supported host. Both protections return after a reboot.

**Evidence**, 2026-12-31 unless a row says otherwise, on Debian 13, kernel 6.12.123, cargo
1.95.0, Docker 29.10.2, nftables 1.1.3, incremental build with sqlx 0.9.1:

| Command | Result |
|---|---|
| `cargo test -p neoraptor-db --no-fail-fast` and `cargo test --workspace --exclude neoraptor-db --no-fail-fast`, at the same time, 2027-01-02 | 475 passed, 0 failed, 37 ignored: 58 domain, 307 database, 65 broker, 17 fence, 10 input firewall, 18 host setup. The ignored ones need the installed host setup: 27 for whole attempts, 8 for the host, 2 for the broker's start |
| The 27 tests of `crates/host-tests/tests/attempt.rs`, started as described at its top, on the supported host, 2027-01-02 | 27 passed, 0 failed, in 164 s. One run |
| The 2 ignored tests of `crates/broker/tests/host.rs`, started with `systemd-run` and `CAP_NET_ADMIN` on the supported host, 2027-01-02 | 2 passed, 0 failed |
| `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, and `cargo check --workspace`, 2027-01-02 | No problems |
| `cargo test --locked -p neoraptor-host-tests --test fence_rules`, 14 copies at once on 4 CPUs, 5 times | 70 of 70 runs passed |
| Each rule of `input.nft` broken in turn, 17 changes, with `cargo test --locked -p neoraptor-host-tests --test input_rules` | 16 noticed by a test. The other is the rule for `br_netfilter`, which was not loaded |
| `neoraptor-host` broken in turn, 38 changes, with `cargo test --locked -p neoraptor-host-tests --test setup` | 34 noticed. Of the other 4, two were redundant lines, now deleted, and two were gaps in the tests, now closed; 5 further changes were all noticed |
| `crates/host-tests/tests/host.rs`, started as described at its top, on the supported host (a VMware virtual machine) | 8 passed, 0 failed, in each of 6 runs: after the install, after `systemctl restart docker`, with `br_netfilter` loaded, with the input firewall on, with both, and after a reinstall. With `br_netfilter` loaded, the lone fragment is not checked. An earlier run had 1 failure: the host's DNS server does not answer for `example.com`, so the test now uses `example.org` |
| `neoraptor-host try-input` without a confirmation, with `Test-NetConnection` from the operator's machine | During the trial, port 22 answered and port 18080 did not. After the trial, the table was gone and port 18080 answered |
| `neoraptor-host confirm-input` | Refused from the SSH session that started the trial, accepted from a new one. The rules were still loaded after the trial's time |
| `neoraptor-host uninstall`, then `install`, `try-input`, and `confirm-input` | The uninstall left no table, network, service, or file. Both services were active after the reinstall |
| `sudo reboot` of the supported host, then `docker run -p 18081:5432 postgres:18-alpine`, with `Test-NetConnection` from the operator's machine | Both services, both tables, and the Docker network were there. Port 18081 answered inside the host but not from outside; port 22 did |
| `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` | Passed |
| `cargo check --workspace --locked` | Passed; compiles without test dependencies |
| `cargo fmt --all -- --check` | Passed |
| `cargo deny check advisories bans sources` | 2026-12-30: `advisories ok, bans ok, sources ok`, with `deny.toml` |
| Storing 10 MiB of evidence through `append_bytes`, 1 MiB at a time, debug build, local container | 2026-12-30: 0.25 s and 0.26 s; 2.47 s and 2.52 s before, at one transaction for each 16 KiB |
| Script on a throwaway container (`--log-driver none`, `docker start -a`), Docker Desktop, for the [worker output channel](../m1-protocol.md#worker-output-channel) | 2026-12-30: 1,000,000 bytes arrived in 8 of 8 fast exits. With the reader paused, the writer stopped at 30 of 1,600 blocks of 64 KiB. With the reader gone, it wrote all 1,600 and kept running. To be repeated on the selected host. |
| Script on throwaway networks, Docker Desktop, Engine 29.10.2, for the [broker process](../m1-protocol.md#broker-process) | 2026-12-30: On an `--internal` network a worker reached the fixture, the host's bridge address, and another container on the bridge. With `gateway_mode_ipv4=isolated` it no longer reached the host, but still reached the other container. In both, a public address, the metadata address, another bridge, and outside names were not reachable. With `isolated`, the host had no address or route for the subnet. The fixture could open a connection to the worker. A worker without capabilities could not change its address or MAC, or open a raw socket. The `nftables` fence was not part of this check. |

Before the typed columns, the two lock-wait expiry tests were also run against
deliberately broken copies: both fail if the clock is read before the locks, and the append-lock test fails if
it is read between them.

Lost-commit handling was repeated on 2026-12-20, before ADR-024, with
`cargo test -p neoraptor-db --test <admission|append> a_lost_commit -- --nocapture`:
of 240 runs, 239 reached the test body and all of those passed. The other failed
while connecting to its container (see [open items](#open-items)).

No API or operational verification has been done.

## Not implemented

API and authentication, the broker program, worker, and client.

## Open items

- **Docker Desktop sometimes publishes a dead port.** Every database test starts its
  own container. With 32 starting at once, 4 of 800 refused every connection while
  PostgreSQL inside was healthy; the 3 watched for 20 more seconds never recovered. The
  test harness now replaces such a container, at most twice: in a second 800, it
  replaced 10 and all 800 were usable. It also replaces a container that publishes no
  port (`PortNotExposed`, seen once), and one that does not start
  (`WaitContainer(StartupTimeout)`, 3 of 80 earlier runs), whose cause is unknown and
  which costs 60 seconds each time.
- **Approvals are not signed.** A compromised control service could insert one in an
  operator's name ([ADR-018](../adr/ADR-018-principal-model.md#signed-approvals)).
- **Retention.** Decided in
  [ADR-025](../adr/ADR-025-run-learning-and-data-retention.md#6-retention), but
  nothing deletes data yet.

Accepted for M1: `NeedsReconciliation` is permanent, and slot release appends no
event.

## Deferred items

| Item | Closed when | Needed before |
|---|---|---|
| [Worker output channel](../m1-protocol.md#worker-output-channel), approved but not built | A capture through it is tested for each way that it can end | Gate B |
| Scope-model generalization ([ADR-014](../adr/ADR-014-declarative-versioned-policy.md)) | Reviewed destination sets with deny rules and scope distance are specified in versioned policy | M2 |
| Authorization attestation ([ADR-022](../adr/ADR-022-authorization-attestation.md)) | The signed format, its derivation from policy and principal facts, and its place in the evidence bundle are specified and reviewed | Evidence export |

## Next eligible task

The fourth step of the [broker process](../m1-protocol.md#broker-process) in its build
order: the [worker output channel](../m1-protocol.md#worker-output-channel).
