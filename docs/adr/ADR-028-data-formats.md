# ADR-028: Data Formats

**Status:** Accepted

## Context

Each boundary needs one format, chosen once. The first schema stored some fixed data
as JSON, which moved checks out of the database:

- Resource limits were JSON in three tables, so the database accepted a missing,
  misspelled, or negative limit. Rust rejected it only when a run started.
- `policy_document` was read only for its limits. Any other rule written there was
  ignored without an error, which is unsafe for a policy.
- `normalized_request_data` repeated four typed columns. Nothing checked that the two
  copies agreed.

## Decision

**Fixed shape: typed columns. Shape that varies by kind or version: JSON. Raw bytes:
stay raw.**

| Data | Format |
|---|---|
| Resource limits, requests, response metadata | Typed columns |
| Event payloads and projections | `jsonb`, with a check per event kind where one is defined |
| Policy rules that vary, once [ADR-014](ADR-014-declarative-versioned-policy.md) adds them | `jsonb` with a schema version; an unknown rule is refused |
| API and live events | JSON, described by OpenAPI ([ADR-019](ADR-019-api-first-integration-surface.md)) |
| Captured bytes | `bytea`, never inside JSON |
| Worker output | JSON header plus raw bytes, as below |
| Signed evidence | in-toto Statement v1 in JSON, inside a DSSE envelope; artifacts as separate files |
| Findings for other tools | The JSON record of the assessment report; no SARIF |

Two rules apply to all JSON:

- **Never hash or sign `jsonb`.** PostgreSQL does not keep the original bytes. Sign
  the exact bytes that are exported.
- **Integers stay at or below 2^53 - 1**, so a browser reads them exactly. IDs are
  strings.

### Schema changes

1. Add one insert-only table, `resource_limits`, with nine `NOT NULL` integer columns
   and checks that match the domain rules. Execution configurations, policies, and
   approvals reference it by foreign key.
2. Remove `policy_document`. M1 has no other policy rules to store.
3. Remove `normalized_request_data` from requests and start keys. Service roles
   cannot update a request, so the same run and request ID already means the same
   content. This replaces the stored-value comparison in
   [ADR-008](ADR-008-m1-fixture-keys-request-equality-and-outcome-mapping.md) and
   [ADR-011](ADR-011-admission-idempotency-and-retry.md).
4. Replace `response_metadata` with `http_status` and `content_length`.
   `content_type` is already a column; it is optional, because a response may omit it.

There is no production data, so the initial migration is edited in place. Do this
before run creation is written, because that code would otherwise be built on the
JSON columns.

### Worker output

One stream per attempt:

```text
version      1 byte, value 1
header       4-byte big-endian length (at most 4 KiB), then JSON
body chunk   4-byte big-endian length (1 to 16 KiB), then raw bytes; repeated
end of body  4-byte zero
trailer      4-byte big-endian length (at most 1 KiB), then JSON
```

- The header holds only the HTTP status, content type, and content length. The
  trailer says whether the capture is complete and, if not, why.
- A header length of zero means that no response arrived. The trailer follows directly.
- Unknown fields, a wrong version, or a length over its limit end the stream as an
  incomplete capture.
- A stream without a trailer is incomplete, so a crashed worker cannot look
  successful.
- Ingestion takes the attempt from the connection, not from the message, and the
  database computes the digest. Nothing the worker says about itself is trusted.

This settles the format only; it works over any byte stream. The path and authentication
are in the [M1 protocol](../m1-protocol.md#worker-output-channel).

### Signed evidence

DSSE signs the exact bytes together with their type, so JSON needs no special
canonical form. The statement lists the SHA-256 digest of every artifact file. Key
management and the bundle itself stay with
[ADR-017](ADR-017-evidence-format.md).

## Consequences

- The database refuses bad limits when they are written, not when a run starts.
- Adding a limit needs a migration. That is intended: a new limit is a safety change.
- The worker format is our own, so its parser needs tests for every limit, for a cut
  at each position, and fuzzing.

## Alternatives considered

- **CBOR for worker output:** better if a later worker sends many small binary records,
  such as network packets, instead of one body. The version byte allows the change.
- **SARIF export:** better when a customer names a tool that imports only SARIF. It
  would be generated from the report's JSON record.

## What can change later

The worker format through its version byte, and the evidence format through the DSSE
payload type. Fixed data stays in typed columns.

## References

- [ADR-010: Artifact Lifecycle and Capture Accounting](ADR-010-artifact-lifecycle-and-capture-accounting.md)
- [DSSE protocol](https://github.com/secure-systems-lab/dsse/blob/master/protocol.md)
- [in-toto Statement v1](https://github.com/in-toto/attestation/blob/main/spec/v1/statement.md)
