# Observability

**Audience:** engineers adding logs, metrics, or status output. **Scope:** what
operators must be able to see and what diagnostics may contain.

**Status:** `Proposed`. No diagnostics are implemented.

## Four kinds of information

| Kind | Purpose | Guarantee |
|---|---|---|
| Domain events | Authoritative record of accepted facts | Durable and ordered |
| Diagnostic logs | Explain operation and failure | Best effort; may be lost |
| Readiness state | Whether admission and dispatch are enabled, and why not | Current state, not history |
| Metrics (optional) | Aggregate behavior | Best effort; never an audit trail |

Logs and metrics never substitute for events and never affect an authorization
decision.

## What operators must be able to see

- readiness, and the reason when dispatch is disabled;
- policy denials with their reason codes, separate from internal failures;
- claim, final permission check, launch, and stop results;
- cancellation requested, separate from stop confirmed;
- retained bytes and observation completeness;
- persistence failures and their effect on dispatch;
- unknown outcomes and later reconciliation, with its actor;
- unfinished cleanup, including after shutdown.

A policy denial is a normal result. A failure of the validation, authorization,
or claim mechanism is a fault, and it fails closed.

ADR-024 records only the first of identical denials, so **repeat counts belong in
diagnostics**, as do refusals that are not policy decisions, such as an unknown
approval or an inactive operator.

## Rules for diagnostic content

Never log:

- credentials or authorization headers;
- URLs containing secrets or user information;
- response bodies, unrestricted tool output, or raw artifacts.

Treat operator input, worker output, and target content as untrusted: bound the
length, and remove or escape control sequences. Include run, attempt, and request
identifiers for correlation, subject to access control.

Log storage needs bounded retention. The policy, destination, and limits are
undecided.

## Metrics

Use labels from fixed sets only. Never use run or attempt IDs, operator
identities, URLs, or error text as labels, because unbounded values make metric
storage grow without limit.

M1 requires no metrics endpoint, tracing backend, log aggregation, dashboards, or
alerting.
