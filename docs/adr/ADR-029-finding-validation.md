# ADR-029: Finding Validation

**Status:** Accepted

## Context

A scanner or an AI agent that finds a possible flaw is a poor judge of it. It can
mistake an error page for an injection, or be misled by text the target controls.
Each false positive costs reviewer time and, on a bug-bounty program, reputation.

## Decision

**Whoever finds an issue never validates it.** Discovery produces a *candidate*. A
validator, which is ordinary code with no AI in it, tries to prove the candidate and
returns `confirmed`, `rejected`, or `inconclusive`. A human then gives the verdict
([ADR-021](ADR-021-approval-modes.md)).

### Proof required per class

| Class | Proof |
|---|---|
| Cross-site scripting | A headless browser runs the payload and calls back with a random value |
| Server-side request forgery, blind injection | Our callback listener receives a random name used only in this test |
| SQL injection | True and false conditions give different, repeatable answers; for timing, the delay follows the value we choose |
| Command execution | The output contains the result of a random calculation |
| File read | The content of a canary file on a lab; on a real target, a known harmless system file |
| Broken access control | Test account B reads a random marker that account A stored in an object marked private, and the same request without a login does not return it. If nothing shows that the object is private, the result is inconclusive |

A class without a validator is always `inconclusive`. A reviewer can still confirm
such a finding from its evidence, and the report marks it "manually verified".

### Rules for every validator

1. **Start clean.** Use a new session and only the recorded steps, so the finding can
   be reproduced from its report. The candidate gives steps only, never the expected result or
   a script to run: the agent that wrote it is [untrusted](ADR-020-untrusted-pluggable-agent-runtime.md).
   The validator chooses its random values after it receives the steps, and checks that
   a direct answer comes from the finding's host.
2. **Repeat.** The proof must succeed three times out of three.
3. **Negative control.** The same steps with a harmless value must not give the proof.
4. **Prove, then stop.** Use the least harmful proof. Read no more data than it needs.
5. **Same permissions.** A validation request passes the same policy, risk tier, and
   budget checks as any other action.
6. **Reject only after a healthy test.** If the gateway refused or cut a request, a budget ran
   out, or the target or the login did not work before and after, the result is inconclusive,
   with the reason.

### Callback listener

We host the listener ourselves, because a public one would show a customer's
vulnerabilities to someone else. Each test gets a random name that expires with the
run. The listener stores only the name, time, protocol, and source address.

### Cleaning up

Before a test creates something on the target, such as an account, post, or file, it
records it. Cleanup runs when the test ends and again when the run closes. Anything
that could not be removed is listed in the report with its location.

### Acceptance tests

- Every validator confirms its flaw on a vulnerable lab and rejects the fixed version
  of the same lab.
- A page that prints the payload, copies expected error text, or responds slowly at
  random is not confirmed.
- Public data that account B can also read is not confirmed as broken access control.
- A login that expires during the test, or a request that the gateway refuses, gives
  inconclusive, never rejected.
- Every way found to cheat a validator becomes a test.
- A test stopped halfway leaves nothing behind that is missing from the record.

## Consequences

- Each new vulnerability class needs a validator and a pair of labs, vulnerable and
  fixed. The same labs serve [ADR-025](ADR-025-run-learning-and-data-retention.md).
- Validation adds requests. It runs only on candidates, never on every response.
- The browser runs hostile pages, so it runs in a worker, and all its traffic goes
  through the [egress gateway](ADR-030-egress-gateway.md).

## References

- [Domain model](../domain-model.md#concepts): `FindingValidation`
- [ADR-026: Assessment Report](ADR-026-assessment-report.md)
