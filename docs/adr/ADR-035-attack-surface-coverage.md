# ADR-035: Attack Surface Coverage

**Status:** Accepted

## Context

The product is an offensive-security platform, and web/API is its first surface, not
its limit. The authorization, recovery, and evidence core does not depend on a
protocol. Three other parts do:

- the [egress gateway](ADR-030-egress-gateway.md#limits) passes only HTTP, HTTPS, and
  WebSocket;
- [policy](ADR-014-declarative-versioned-policy.md) names destinations only by domain
  or address;
- [validators](ADR-029-finding-validation.md#proof-required-per-class) prove mostly web
  flaws.

## Decision

**One core serves every surface.** A new surface adds destination kinds, gateway
checks, catalog actions, validators, and labs. It never adds a second way to authorize,
execute, or record work.

### Surfaces and order

| Track | Surface | Starts after | Why there |
|---|---|---|---|
| M2 | Web and API | M1 | Serves the first user, and builds the gateway, validators, and labs that the others reuse |
| S1 | Source code review, combined with web tests | M3 | Sends nothing new to a target, so it needs no new gateway check |
| S2 | Network services, passwords, privilege escalation on a host | M3 | First use of connections other than HTTP |
| S3 | Active Directory and pivoting | S2 | Needs the connections, credentials, and cleanup of S2 |
| S4 | Containers, Kubernetes, and cloud accounts | M3 | Their APIs use HTTPS, so the gateway mostly fits; the scope format does not |

S1, S2, and S4 do not depend on each other, so customer demand can change their order.
They follow M3 because the [engine](ADR-036-assessment-engine.md) is built and measured
once, on web, and every later surface plugs into it. Each track has its own threat model
and gate, and runs only on owned labs until it passes the M4 pilot gate.

### Destinations

Policy names a destination by its kind. An address is not enough for the last four:

| Kind | Example | Why an address is not enough |
|---|---|---|
| Domain name or address range | `*.example.com`, `10.20.0.0/16` | — |
| Directory domain | `corp.example.com` | A trust can lead to another company's domain |
| Cloud account | An account, subscription, or project identifier | All customers of a provider share the same API addresses |
| Cluster and namespace | `prod-eu`, namespace `shop` | One cluster can hold several owners |
| Repository | A repository and commit | Has no address |

A private address also names the network it belongs to, because two networks can both
use `10.0.0.5`.

### Two levels of gateway check

| Level | What the gateway checks | Used for |
|---|---|---|
| **Connection** | Destination, port, budget, and expiry, for any TCP or UDP connection. It records the connection, not its meaning | Discovery and reviewed checks that use no credential and change nothing |
| **Operation** | Also what is being done: the request, the account used, and the object touched | Anything that uses a credential or changes the target |

HTTP already has the operation level. For another protocol, such as Kerberos, LDAP,
SMB, or SSH, a client inside the runner makes the login and offers a fixed list of
operations. The worker asks for an operation and never receives the password, hash, or
ticket. A protocol without that client stays at the connection level.

This opens most discovery at once, without waiting for a parser per protocol, and
keeps the strict check where harm is possible. Encrypted protocols could not be
inspected in transit anyway.

### Pivoting

**A foothold adds a route, never scope.**

- The engagement must allow pivoting. The default is no.
- The tunnel ends in the gateway, not in the worker. Every connection through it passes
  the same checks, including exclusions, as a direct one.
- Names are resolved inside the network where the connection will be made.
- A route belongs to one run. It closes on stop, revocation, expiry, or loss of contact.
- The foothold runs only what the tunnel needs, for as long as it needs it. It does not
  survive a restart.
- The [asset map](ADR-027-live-run-visualization.md) shows each route, so a reviewer
  sees how a system was reached.

### Credentials found on a target

- A found password, hash, key, or ticket goes to [custody](ADR-016-credential-custody.md)
  with a record of where it was found. Evidence shows an alias.
- Using it on another system is a new action, with its own scope and risk check.
- Password tests have a limit per account, shared by all agents and people and kept
  below the domain's lockout threshold. If the threshold is unknown, password spraying
  does not run.

### Connections from a target

A reverse connection arrives at a listener in the gateway. The listener accepts one
attempt, from in-scope addresses, until the attempt ends. Workers accept none.

### Proof

Each class still needs a [validator](ADR-029-finding-validation.md):

| Class | Proof |
|---|---|
| Privilege escalation | The identity before and after, and a canary only the higher identity can read |
| Access to a second system | The result of a random calculation run there |
| Directory attack path | Every step proven on its own; an unproven step is shown as unproven |
| Container escape | A canary file on the lab host |
| Cloud permission flaw | The provider's own answer for a harmless read |

Changes on a target use the existing [cleanup record](ADR-029-finding-validation.md#cleaning-up),
which also covers accounts, tickets, services, files, and routes.

### Optional capabilities

**Nothing is left out because it needs equipment, a licence, or a specialist.** Each runner
declares what it has: a radio adapter, a phone, a GPU, a licensed tool. A check states
what it needs. If the runner lacks it, the report says "not tested: needs a radio
adapter", and the rest of the assessment continues. Equipment never grants permission;
the engagement must also allow the capability.

These come after S1 to S4, in the order customers ask for them:

| Capability | Needs | Rule that makes it safe |
|---|---|---|
| Wi-Fi, Bluetooth, and other radio | A runner on site with an adapter | Scope lists device identifiers, because a network name can be copied. Radio skips the egress gateway, so the runner has its own transmit check, and drops captured traffic of others before storing it |
| Mobile apps | A device or an emulator | App traffic uses the egress gateway |
| Industrial and embedded devices | A runner on site | A replica first; the real device only in an agreed maintenance window |
| New flaws in programs and firmware | A copy of the program, and the [workbench](ADR-036-assessment-engine.md#4-workbench-agents-may-write-code) | Research runs on our copy. A new exploit is reviewed before it reaches a target |
| Phishing and other tests of people | A list of participants and an approved text | A submitted password is never stored, only that it was submitted |
| Detection exercise | A named contact who knows about the test | Defenders are not told in advance. The report compares each step with what they noticed |
| Load and resilience | An agreed ceiling, and consent of the owner and host | Rises in steps, and stops at the ceiling or when the contact says so |
| Persistence | Permission in the engagement | Proven inside the test window; it expires by itself and is in the cleanup record |

### Safety limits

These do not depend on equipment or priority, so no engagement can turn them off:

- Nothing outside the scope, and never our own hosts, Docker, or database.
- Traffic is never [disguised](ADR-030-egress-gateway.md#identifiable-traffic), and the
  named contact can always identify it. We do not build tools to defeat security products.
- No load without a ceiling.
- Nothing stays on a target after the test without being reported.

### Measuring coverage

A surface counts as supported when its checks solve sealed labs that were not used to
build them ([ADR-025](ADR-025-run-learning-and-data-retention.md)). The published
number is labs solved, with the failures, not a list of tools.

### Acceptance tests

- Through a foothold, an excluded host, an unlisted host, and our own runner are all
  refused.
- The same private address in two networks is treated as two destinations.
- A directory trust and a cloud role that lead outside the scope are refused.
- An operation that needs a credential is refused at the connection level.
- Agents working together never reach an account's lockout threshold.
- Stopping a run closes its routes and listeners within one second.
- A check whose equipment is missing is reported as not tested, never as passed.
- After a test stopped halfway, everything it created is removed or listed.

## Alternatives

- **Full shell and network tools inside the worker.** Faster to build, and better when
  the only target is an isolated lab. On a real network, nothing would check what a tool
  connects to.

## Consequences

- M1 does not change. Its single fixture and fixed firewall rule stay as they are.
- Before M2, [ADR-014](ADR-014-declarative-versioned-policy.md) must include the
  destination kind, even though M2 uses only the first one. Adding it later would change
  the meaning of stored policies.
- At the connection level a compromised worker can send unexpected content, but only to
  an approved address and port.
- Every operation-level protocol client handles hostile input and secrets, so it is
  fuzzed like the gateway's other parsers.

## References

- [Product direction](../product.md)
- [ADR-013: Control Plane and Execution Plane Separation](ADR-013-control-and-execution-plane-separation.md)
- [ADR-033: Engagement Setup](ADR-033-engagement-setup.md)
