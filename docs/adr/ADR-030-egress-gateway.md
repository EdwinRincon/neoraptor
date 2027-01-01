# ADR-030: Egress Gateway

**Status:** Accepted

## Context

M1 reaches one fixed address, so firewall rules are enough. From M2, scope is a list
of domains and addresses with exclusions. A firewall cannot check a domain name, a
redirect, or a name whose address changes between the check and the connection.
Reading a tool's command line is not enough either, because a tool can connect to
places its arguments never mention.

## Decision

**All target traffic leaves through one gateway, which is part of the runner
([ADR-013](ADR-013-control-and-execution-plane-separation.md)).** A worker's network
has no other route, no DNS, and no internet access.

### Opening and closing

- Closed by default. The broker opens it for one attempt after recording
  `launch_authorized`, with that attempt's scope and expiry.
- It closes on expiry, revocation, stop, or 60 seconds without contact with the
  broker. Closing also cuts open connections.

### Checks on every request

1. Normalize the host name, then match it against scope. An exclusion always wins.
2. Resolve the name in the gateway and check every address returned. Loopback, link-local,
   and cloud metadata addresses, and the platform's own (host, gateway, database, internal
   networks), are always refused, whatever the scope says. Other private addresses are
   refused unless the scope lists them. An IPv4 address inside an IPv6 address (mapped,
   NAT64, 6to4) is checked the same way.
3. Connect to the exact address that was checked, so a DNS change cannot redirect it.
4. Require the TLS server name and the `Host` header to match the approved host.
5. Apply the [request budgets](#request-budgets), and add any header the program requires.

The gateway never follows a redirect. It returns it to the worker, and following it is
a new request with all five checks.

A refusal is marked as the gateway's own, so that a worker or a validator never reads it as
the target's answer.

### Request budgets

A budget belongs to the target, not to an attempt. Otherwise ten agents at 5 requests
per second would send 50.

- Every request counts against its host, the address it connects to, and the engagement.
  All attempts and people share these budgets, and the lowest one decides.
- Requests in flight are limited the same way.
- When the target answers 429 or 503, the gateway slows down for everyone and honors
  `Retry-After`.
- With several runners, each gets a fixed share, so the total holds even if one loses
  contact.

### Program or customer VPN

Some programs and companies accept tests only through their VPN. The gateway then uses
it as the only exit for that engagement. If the VPN drops, traffic stops; it never falls
back to the normal connection. The five checks still apply.

### Identifiable traffic

The gateway never disguises its traffic or removes a mark that identifies the
assessment. With an [attestation](ADR-022-authorization-attestation.md), a defender can
check that the traffic was authorized.

### Credentials

The gateway makes the TLS connection to the target itself. That lets it replace a
credential alias with the real value on the way out, and mask known secret values in
the response ([ADR-016](ADR-016-credential-custody.md)). Workers trust a certificate
authority that exists only for this gateway.

### Record of what was sent

The gateway stores one row before it sends each request, in an insert-only table that
only its own database role can write. If the row cannot be stored, the request is not
sent.

| Record | What it shows |
|---|---|
| No row | No request from this attempt reached the target |
| A row without a response | The request may have reached the target |
| A row with a response | It reached the target |

This settles many cases that would otherwise need reconciliation after a crash. It
does not show whether the worker started, so it never sets an outcome alone
([ADR-008](ADR-008-m1-fixture-keys-request-equality-and-outcome-mapping.md)).

### Limits

The gateway supports HTTP, HTTPS, and WebSocket. Any other protocol is blocked until
it has its own checks, defined in
[ADR-035](ADR-035-attack-surface-coverage.md#two-levels-of-gateway-check).

### Acceptance tests

- Each of these is refused: an excluded subdomain, a redirect out of scope, a name
  that changes to a private address, an IPv6 address for an excluded host, a
  mismatched `Host` header, and a direct connection that skips the gateway.
- A scope that lists loopback, the metadata address, or the gateway itself does not open it,
  also when the address is written inside an IPv6 address.
- Several attempts on one host together stay within its rate.
- Revocation during a transfer cuts the connection within one second.
- Stopping the gateway, the broker, or the database stops target traffic.

## Consequences

- Scope holds even when the agent, tool, or worker is compromised, because none of
  them can open the gateway.
- The gateway handles hostile responses and holds secrets. It runs as its own process
  with no Docker access, and its parsers are fuzzed.
- A target that pins its certificate or requires a client certificate fails through
  the gateway. The run reports it as "not tested".
- M1 keeps its fixed firewall rules. The gateway is built for M2.

## References

- [Security architecture](../security.md)
- [ADR-003: Fail-Closed Authorization](ADR-003-fail-closed-governance.md)
