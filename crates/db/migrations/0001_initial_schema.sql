-- NEORAPTOR M1 initial schema migration.
--
-- Mirrors crates/db/schema.dbml and the design in
-- docs/m1-protocol.md#per-service-database-roles-and-table-privileges.
-- This migration is schema/DDL only. It never sets a role's password:
-- production credential provisioning is a separate, still-open criterion
-- (docs/m1-protocol.md, "Credential provisioning and rotation", Gate C).
-- Test harnesses set a test-only password after this migration runs (see
-- crates/db/tests/common/mod.rs).

-- ============================================================
-- Schema and application roles
-- ============================================================

CREATE SCHEMA IF NOT EXISTS neoraptor;

DO $$
BEGIN
  IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'neoraptor_control') THEN
    CREATE ROLE neoraptor_control LOGIN;
  END IF;
  IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'neoraptor_broker') THEN
    CREATE ROLE neoraptor_broker LOGIN;
  END IF;
  IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'neoraptor_ingestion') THEN
    CREATE ROLE neoraptor_ingestion LOGIN;
  END IF;
END
$$;

-- None of the three roles is ever granted CREATE/ALTER/DROP on this schema
-- or on any object inside it (enforced below by never granting it); only
-- the role running this migration owns that privilege.

-- ============================================================
-- Enums
-- ============================================================

CREATE TYPE neoraptor.actor_kind AS ENUM ('operator', 'control_service', 'broker', 'worker_report');
CREATE TYPE neoraptor.idempotency_outcome AS ENUM ('accepted', 'busy', 'rejected');
CREATE TYPE neoraptor.idempotency_rejection_code AS ENUM ('run_not_eligible', 'capture_budget_exhausted');
CREATE TYPE neoraptor.execution_slot_state AS ENUM ('enabled', 'recovery_disabled');
CREATE TYPE neoraptor.launch_progress AS ENUM (
  'reserved', 'claimed', 'launch_authorized', 'create_requested',
  'container_created', 'start_requested', 'worker_started', 'launch_failed'
);
CREATE TYPE neoraptor.worker_end AS ENUM ('stopped', 'absent');
CREATE TYPE neoraptor.artifact_lifecycle AS ENUM ('staging', 'finalized');
CREATE TYPE neoraptor.capture_completeness AS ENUM ('complete', 'incomplete');
CREATE TYPE neoraptor.observation_availability AS ENUM ('unavailable', 'complete', 'incomplete');
CREATE TYPE neoraptor.capture_reason_code AS ENUM (
  'source_unavailable', 'source_error', 'cap_exceeded', 'worker_terminated',
  'persistence_failure', 'recovery_interrupted', 'integrity_failure'
);
-- Provisional: not derived from an existing reason-code vocabulary in
-- docs/security.md or docs/domain-model.md.
CREATE TYPE neoraptor.policy_revocation_reason AS ENUM (
  'operator_requested', 'superseded_by_new_revision', 'security_concern'
);
CREATE TYPE neoraptor.event_kind AS ENUM (
  'run_created', 'request_proposed', 'policy_evaluated', 'start_busy',
  'approval_recorded', 'policy_revoked', 'attempt_prepared', 'dispatch_intent',
  'execution_claimed', 'launch_authorized', 'launch_denied', 'worker_created',
  'worker_started', 'observation_recorded',
  'cancellation_requested', 'worker_stopped', 'launch_failed',
  'attempt_outcome_recorded', 'run_aborted', 'capture_closed_unverified',
  'execution_reconciliation_recorded', 'accounting_reconciliation_recorded',
  'artifact_finalized'
);

-- ============================================================
-- Tables, in dependency order
-- ============================================================

CREATE TABLE neoraptor.operators (
  id            UUID PRIMARY KEY,
  identity_name TEXT NOT NULL UNIQUE,
  active        BOOLEAN NOT NULL DEFAULT TRUE,
  created_at    TIMESTAMPTZ NOT NULL
);

CREATE TABLE neoraptor.fixture_config_revisions (
  id            UUID PRIMARY KEY,
  revision      INTEGER NOT NULL UNIQUE,
  fixture_key   TEXT NOT NULL,
  -- One private host: M1 has no public targets. Matches FixtureEndpoint in
  -- crates/domain/src/config.rs.
  endpoint_ipv4 INET NOT NULL CHECK (
    family(endpoint_ipv4) = 4 AND masklen(endpoint_ipv4) = 32
    AND (endpoint_ipv4 <<= '10.0.0.0/8' OR endpoint_ipv4 <<= '172.16.0.0/12'
         OR endpoint_ipv4 <<= '192.168.0.0/16')
  ),
  endpoint_port INTEGER NOT NULL CHECK (endpoint_port BETWEEN 1 AND 65535),
  fixed_path    TEXT NOT NULL DEFAULT '/',
  created_by    UUID NOT NULL REFERENCES neoraptor.operators (id),
  created_at    TIMESTAMPTZ NOT NULL
);

-- The checks match ResourceLimits::try_new in crates/domain/src/domain.rs.
CREATE TABLE neoraptor.resource_limits (
  id                     UUID PRIMARY KEY,
  execution_runtime_ms   BIGINT NOT NULL CHECK (execution_runtime_ms > 0),
  connect_timeout_ms     BIGINT NOT NULL CHECK (connect_timeout_ms > 0),
  response_header_bytes  BIGINT NOT NULL CHECK (response_header_bytes >= 0),
  artifact_capture_bytes BIGINT NOT NULL CHECK (artifact_capture_bytes BETWEEN 1 AND 67108864),
  run_capture_bytes      BIGINT NOT NULL CHECK (run_capture_bytes > 0),
  worker_memory_bytes    BIGINT NOT NULL CHECK (worker_memory_bytes > 0),
  worker_cpu_cores       INTEGER NOT NULL CHECK (worker_cpu_cores > 0),
  worker_processes       INTEGER NOT NULL CHECK (worker_processes > 0),
  writable_temp_bytes    BIGINT NOT NULL CHECK (writable_temp_bytes >= 0),
  CHECK (connect_timeout_ms <= execution_runtime_ms)
);

CREATE TABLE neoraptor.execution_config_revisions (
  id                   UUID PRIMARY KEY,
  revision             INTEGER NOT NULL UNIQUE,
  -- These checks match ImageDigest and FirewallProfile in crates/domain/src/config.rs.
  worker_image_digest  TEXT NOT NULL CHECK (worker_image_digest ~ '^sha256:[0-9a-f]{64}$'),
  fixture_image_digest TEXT NOT NULL CHECK (fixture_image_digest ~ '^sha256:[0-9a-f]{64}$'),
  firewall_profile     TEXT NOT NULL
    CHECK (firewall_profile ~ '^[a-z0-9]([a-z0-9-]{0,62}[a-z0-9])?$'),
  resource_limits_id   UUID NOT NULL REFERENCES neoraptor.resource_limits (id),
  created_by           UUID NOT NULL REFERENCES neoraptor.operators (id),
  created_at           TIMESTAMPTZ NOT NULL
);

-- Singleton. Unlike deployment_execution_slot, its one row is NOT seeded by
-- this migration: it is deployment-specific (the real tenant/engagement
-- pair) and is provisioned once by deployment/bootstrap tooling, like the
-- one operators row.
CREATE TABLE neoraptor.deployment_identity (
  id            INTEGER PRIMARY KEY CHECK (id = 1),
  tenant_id     UUID NOT NULL UNIQUE,
  engagement_id UUID NOT NULL UNIQUE,
  created_at    TIMESTAMPTZ NOT NULL
);

CREATE TABLE neoraptor.runs (
  id            UUID PRIMARY KEY,
  tenant_id     UUID NOT NULL REFERENCES neoraptor.deployment_identity (tenant_id),
  engagement_id UUID NOT NULL REFERENCES neoraptor.deployment_identity (engagement_id),
  created_by    UUID NOT NULL REFERENCES neoraptor.operators (id),
  created_at    TIMESTAMPTZ NOT NULL,
  -- Always 1. Lets fk_run_first_event require the run's first event.
  first_event_sequence BIGINT NOT NULL GENERATED ALWAYS AS (1) STORED,
  CONSTRAINT uniq_run_identity_owner UNIQUE (id, created_by)
);

CREATE TABLE neoraptor.scope_policies (
  id                            UUID PRIMARY KEY,
  run_id                        UUID NOT NULL REFERENCES neoraptor.runs (id),
  revision                      INTEGER NOT NULL,
  fixture_config_revision_id    UUID NOT NULL REFERENCES neoraptor.fixture_config_revisions (id),
  execution_config_revision_id  UUID NOT NULL REFERENCES neoraptor.execution_config_revisions (id),
  resource_limits_id            UUID NOT NULL REFERENCES neoraptor.resource_limits (id),
  valid_from                    TIMESTAMPTZ NOT NULL,
  valid_until                   TIMESTAMPTZ NOT NULL,
  created_by                    UUID NOT NULL REFERENCES neoraptor.operators (id),
  created_at                    TIMESTAMPTZ NOT NULL,
  CHECK (valid_from < valid_until),
  CONSTRAINT uniq_policy_run_id UNIQUE (run_id, id),
  CONSTRAINT uniq_policy_run_revision UNIQUE (run_id, revision),
  CONSTRAINT uniq_policy_approved_configuration
    UNIQUE (run_id, id, fixture_config_revision_id, execution_config_revision_id)
);

CREATE TABLE neoraptor.probe_requests (
  id                      UUID PRIMARY KEY,
  run_id                  UUID NOT NULL REFERENCES neoraptor.runs (id),
  schema_version          INTEGER NOT NULL,
  fixture_key             TEXT NOT NULL,
  method                  TEXT NOT NULL DEFAULT 'GET',
  fixed_path              TEXT NOT NULL DEFAULT '/',
  created_by              UUID NOT NULL REFERENCES neoraptor.operators (id),
  created_at              TIMESTAMPTZ NOT NULL,
  CONSTRAINT uniq_request_run_id UNIQUE (run_id, id)
);

CREATE TABLE neoraptor.approvals (
  id                            UUID PRIMARY KEY,
  run_id                        UUID NOT NULL REFERENCES neoraptor.runs (id),
  request_id                    UUID NOT NULL,
  policy_revision_id            UUID NOT NULL,
  fixture_config_revision_id    UUID NOT NULL,
  execution_config_revision_id  UUID NOT NULL,
  operator_id                   UUID NOT NULL REFERENCES neoraptor.operators (id),
  approved_at                   TIMESTAMPTZ NOT NULL,
  resource_limits_id            UUID NOT NULL REFERENCES neoraptor.resource_limits (id),
  CONSTRAINT uniq_approval_run_id UNIQUE (run_id, id),
  CONSTRAINT uniq_approval_exact_request UNIQUE (run_id, request_id, id)
);

CREATE TABLE neoraptor.policy_revocations (
  id                  UUID PRIMARY KEY,
  run_id              UUID NOT NULL REFERENCES neoraptor.runs (id),
  policy_revision_id  UUID NOT NULL,
  operator_id         UUID NOT NULL REFERENCES neoraptor.operators (id),
  reason_code         neoraptor.policy_revocation_reason NOT NULL,
  revoked_at          TIMESTAMPTZ NOT NULL,
  CONSTRAINT uniq_policy_revocation UNIQUE (run_id, policy_revision_id)
);

CREATE TABLE neoraptor.execution_attempts (
  id             UUID PRIMARY KEY,
  run_id         UUID NOT NULL REFERENCES neoraptor.runs (id),
  request_id     UUID NOT NULL,
  approval_id    UUID NOT NULL,
  attempt_number INTEGER NOT NULL,
  created_by     UUID NOT NULL REFERENCES neoraptor.operators (id),
  created_at     TIMESTAMPTZ NOT NULL,
  CONSTRAINT uniq_attempt_run_id UNIQUE (run_id, id),
  CONSTRAINT uniq_attempt_approval_binding UNIQUE (run_id, request_id, approval_id, id),
  CONSTRAINT uniq_attempt_run_number UNIQUE (run_id, attempt_number),
  -- M1 allows one attempt per run; attempt_number is retained for a future
  -- multi-attempt design.
  CONSTRAINT uniq_attempt_one_per_run UNIQUE (run_id)
);

CREATE TABLE neoraptor.start_idempotency (
  id                      UUID PRIMARY KEY,
  operator_id             UUID NOT NULL REFERENCES neoraptor.operators (id),
  operation               TEXT NOT NULL DEFAULT 'start',
  idempotency_key         TEXT NOT NULL,
  outcome                 neoraptor.idempotency_outcome NOT NULL,
  rejection_code          neoraptor.idempotency_rejection_code,
  run_id                  UUID NOT NULL REFERENCES neoraptor.runs (id),
  request_id              UUID NOT NULL,
  approval_id             UUID,
  attempt_id              UUID,
  created_at              TIMESTAMPTZ NOT NULL,
  CONSTRAINT uniq_idempotency_scope_key UNIQUE (operator_id, operation, idempotency_key),
  CHECK (octet_length(idempotency_key) BETWEEN 1 AND 128),
  CHECK (
    (outcome = 'accepted' AND rejection_code IS NULL AND approval_id IS NOT NULL AND attempt_id IS NOT NULL)
    OR (outcome = 'busy' AND rejection_code IS NULL AND approval_id IS NULL AND attempt_id IS NULL)
    OR (outcome = 'rejected' AND rejection_code IS NOT NULL AND approval_id IS NULL AND attempt_id IS NULL)
  )
);

CREATE TABLE neoraptor.broker_instances (
  id            UUID PRIMARY KEY,
  deployment_id UUID NOT NULL,
  host_identity TEXT NOT NULL,
  -- Assigned by a trigger. Only the highest one may write.
  epoch         BIGINT NOT NULL UNIQUE,
  started_at    TIMESTAMPTZ NOT NULL,
  CONSTRAINT uniq_broker_deployment_instance UNIQUE (deployment_id, id)
);

CREATE TABLE neoraptor.execution_claims (
  attempt_id                  UUID PRIMARY KEY REFERENCES neoraptor.execution_attempts (id),
  launch_progress             neoraptor.launch_progress NOT NULL,
  -- Set once the broker saw that the worker is gone.
  worker_end                  neoraptor.worker_end,
  broker_instance_id          UUID REFERENCES neoraptor.broker_instances (id),
  worker_identity             UUID NOT NULL UNIQUE,
  container_id                TEXT UNIQUE,
  create_start_started_at     TIMESTAMPTZ,
  start_requested_at          TIMESTAMPTZ,
  observed_worker_started_at  TIMESTAMPTZ,
  reserved_at                 TIMESTAMPTZ NOT NULL,
  claimed_at                  TIMESTAMPTZ,
  -- The container is removed, or the broker looked and found none.
  cleanup_confirmed_at        TIMESTAMPTZ,
  updated_at                  TIMESTAMPTZ NOT NULL,
  CONSTRAINT execution_claims_owner CHECK (
    (launch_progress = 'reserved') = (broker_instance_id IS NULL)
  ),
  CONSTRAINT execution_claims_container CHECK (
    CASE
      WHEN launch_progress IN ('reserved', 'claimed', 'launch_authorized')
        THEN container_id IS NULL
      WHEN launch_progress IN ('container_created', 'start_requested', 'worker_started')
        THEN container_id IS NOT NULL
      ELSE TRUE
    END
  ),
  CONSTRAINT execution_claims_worker_end CHECK (
    worker_end IS NULL OR broker_instance_id IS NOT NULL
  ),
  CONSTRAINT execution_claims_cleanup_confirmed CHECK (
    cleanup_confirmed_at IS NULL OR worker_end IS NOT NULL
  )
);

-- What a starting broker must finish.
CREATE INDEX idx_execution_claims_unfinished ON neoraptor.execution_claims (attempt_id)
  WHERE broker_instance_id IS NOT NULL AND cleanup_confirmed_at IS NULL;

-- Singleton. Its one row IS seeded by this migration: unlike
-- deployment_identity, nothing about it is deployment-specific.
CREATE TABLE neoraptor.deployment_execution_slot (
  slot_id           INTEGER PRIMARY KEY CHECK (slot_id = 1),
  state             neoraptor.execution_slot_state NOT NULL,
  active_attempt_id UUID UNIQUE REFERENCES neoraptor.execution_attempts (id),
  updated_at        TIMESTAMPTZ NOT NULL
);

INSERT INTO neoraptor.deployment_execution_slot (slot_id, state, active_attempt_id, updated_at)
VALUES (1, 'enabled', NULL, now());

CREATE TABLE neoraptor.run_events (
  id                 UUID PRIMARY KEY,
  run_id             UUID NOT NULL REFERENCES neoraptor.runs (id),
  event_sequence     BIGINT NOT NULL,
  schema_version     INTEGER NOT NULL,
  kind               neoraptor.event_kind NOT NULL,
  actor              neoraptor.actor_kind NOT NULL,
  actor_operator_id  UUID REFERENCES neoraptor.operators (id),
  actor_reference    TEXT NOT NULL,
  request_id         UUID,
  policy_revision_id UUID,
  attempt_id         UUID,
  payload            JSONB NOT NULL,
  recorded_at        TIMESTAMPTZ NOT NULL,
  CONSTRAINT uniq_run_event_sequence UNIQUE (run_id, event_sequence),
  CONSTRAINT uniq_run_event_id UNIQUE (run_id, id),
  -- A history starts with run_created, which appears nowhere else.
  CONSTRAINT run_events_first_event CHECK (
    event_sequence >= 1 AND (kind = 'run_created') = (event_sequence = 1)
  ),
  CHECK (
    kind NOT IN ('run_created', 'approval_recorded', 'policy_revoked', 'run_aborted',
                 'capture_closed_unverified')
    OR (actor = 'operator' AND actor_operator_id IS NOT NULL)
  ),
  CHECK (kind <> 'cancellation_requested' OR actor <> 'worker_report'),
  -- Event-kind ownership (docs/domain-model.md#event-ownership).
  CONSTRAINT run_events_broker_kinds CHECK (
    kind NOT IN ('execution_claimed', 'launch_authorized', 'launch_denied',
                 'worker_created', 'worker_started', 'worker_stopped', 'launch_failed')
    OR actor = 'broker'
  ),
  CONSTRAINT run_events_control_service_kinds CHECK (
    kind NOT IN ('request_proposed', 'policy_evaluated', 'attempt_prepared', 'dispatch_intent',
                 'start_busy')
    OR actor = 'control_service'
  ),
  CONSTRAINT run_events_outcome_kinds CHECK (
    kind <> 'attempt_outcome_recorded' OR actor IN ('broker', 'control_service')
  ),
  -- Kinds about captured bytes and their accounting: only ingestion.
  CONSTRAINT run_events_worker_report_owned_kinds CHECK (
    kind NOT IN ('artifact_finalized', 'observation_recorded',
                 'accounting_reconciliation_recorded')
    OR actor = 'worker_report'
  ),
  -- Execution reconciliation is never written by the role that processes
  -- untrusted bytes; an operator must be attributed.
  CONSTRAINT run_events_execution_reconciliation CHECK (
    kind <> 'execution_reconciliation_recorded'
    OR actor IN ('broker', 'control_service')
    OR (actor = 'operator' AND actor_operator_id IS NOT NULL)
  ),
  CONSTRAINT run_events_worker_report_kinds CHECK (
    actor <> 'worker_report'
    OR kind IN ('artifact_finalized', 'observation_recorded',
                'accounting_reconciliation_recorded')
  ),
  CONSTRAINT run_events_attempt_prepared_attempt CHECK (
    kind <> 'attempt_prepared' OR attempt_id IS NOT NULL
  ),
  -- coalesce: as below.
  CONSTRAINT run_events_outcome_payload CHECK (
    kind <> 'attempt_outcome_recorded'
    OR coalesce(
      attempt_id IS NOT NULL
      AND payload - ARRAY['outcome', 'reason'] = '{}'::jsonb
      AND (
        (payload ->> 'outcome' IN ('completed', 'interrupted', 'unknown')
          AND NOT payload ? 'reason')
        OR (payload ->> 'outcome' = 'not_started'
            AND payload ->> 'reason' IN ('denied', 'cancelled', 'launch_failed'))
      ),
      false)
  ),
  -- Recorded authorization decisions (docs/adr/ADR-024). coalesce: a missing
  -- field makes the expression NULL, which a CHECK would otherwise accept.
  CONSTRAINT run_events_policy_evaluated_payload CHECK (
    kind <> 'policy_evaluated'
    OR coalesce(
      request_id IS NOT NULL
      AND policy_revision_id IS NOT NULL
      AND payload - ARRAY['decision', 'reason', 'approval_id', 'requested_by',
                          'fixture_config_revision_id', 'execution_config_revision_id',
                          'evaluated_at_unix_us'] = '{}'::jsonb
      AND payload ->> 'approval_id' IS NOT NULL
      AND payload ->> 'requested_by' IS NOT NULL
      AND payload ->> 'fixture_config_revision_id' IS NOT NULL
      AND payload ->> 'execution_config_revision_id' IS NOT NULL
      AND jsonb_typeof(payload -> 'evaluated_at_unix_us') = 'number'
      AND (
        (payload ->> 'decision' = 'allowed' AND NOT payload ? 'reason' AND attempt_id IS NOT NULL)
        OR (payload ->> 'decision' = 'denied' AND attempt_id IS NULL)
      ),
      false)
  ),
  -- Only the broker records that the operator is no longer active, or that the attempt
  -- waited too long: admission refuses such a caller without a decision, and does not wait.
  CONSTRAINT run_events_denial_reason CHECK (
    (kind <> 'launch_denied'
      AND (kind <> 'policy_evaluated' OR payload ->> 'decision' IS DISTINCT FROM 'denied'))
    OR coalesce(
      payload ->> 'reason' IN (
        'policy_revoked', 'policy_superseded', 'fixture_config_superseded',
        'execution_config_superseded', 'policy_not_yet_valid', 'policy_expired',
        'run_mismatch', 'request_mismatch', 'policy_revision_mismatch',
        'fixture_config_mismatch', 'execution_config_mismatch', 'fixture_key_mismatch',
        'resource_limits_exceeded')
      OR (kind = 'launch_denied'
        AND payload ->> 'reason' IN ('operator_not_active', 'dispatch_expired')),
      false)
  )
);
CREATE INDEX idx_run_event_time ON neoraptor.run_events (run_id, recorded_at);
-- Bounds denials: a caller cannot grow this append-only table by repeating a
-- refused start.
CREATE UNIQUE INDEX uniq_run_event_denial ON neoraptor.run_events
  (run_id, (payload ->> 'approval_id'), (payload ->> 'requested_by'), (payload ->> 'reason'))
  WHERE kind = 'policy_evaluated' AND payload ->> 'decision' = 'denied';
-- Facts that hold once, so replay never meets two that contradict each other. M1
-- allows one attempt per run.
CREATE UNIQUE INDEX uniq_run_event_attempt_prepared ON neoraptor.run_events (run_id)
  WHERE kind = 'attempt_prepared';
CREATE UNIQUE INDEX uniq_run_event_aborted ON neoraptor.run_events (run_id)
  WHERE kind = 'run_aborted';
CREATE UNIQUE INDEX uniq_run_event_attempt_outcome ON neoraptor.run_events (run_id, attempt_id)
  WHERE kind = 'attempt_outcome_recorded';
-- The broker decides once whether an attempt may launch.
CREATE UNIQUE INDEX uniq_run_event_launch_decision ON neoraptor.run_events (run_id, attempt_id)
  WHERE kind IN ('launch_authorized', 'launch_denied');
-- The broker looks for a cancellation twice a second while a worker runs.
CREATE INDEX idx_run_event_cancellation ON neoraptor.run_events (attempt_id)
  WHERE kind = 'cancellation_requested';
-- A run's capture closes once. Also serves the capture_open triggers.
CREATE UNIQUE INDEX uniq_run_event_capture_closure ON neoraptor.run_events (run_id)
  WHERE kind = 'capture_closed_unverified';

CREATE TABLE neoraptor.run_capture_accounting (
  run_id         UUID PRIMARY KEY REFERENCES neoraptor.runs (id),
  capture_limit  BIGINT NOT NULL,
  reserved_bytes BIGINT NOT NULL,
  retained_bytes BIGINT NOT NULL,
  updated_at     TIMESTAMPTZ NOT NULL,
  CHECK (capture_limit > 0),
  CHECK (reserved_bytes >= 0),
  CHECK (retained_bytes >= 0),
  CHECK (reserved_bytes + retained_bytes <= capture_limit)
);

CREATE TABLE neoraptor.evidence_artifacts (
  id                   UUID PRIMARY KEY,
  run_id               UUID NOT NULL REFERENCES neoraptor.runs (id),
  attempt_id           UUID NOT NULL,
  lifecycle            neoraptor.artifact_lifecycle NOT NULL,
  capture_completeness neoraptor.capture_completeness,
  capture_reason_code  neoraptor.capture_reason_code,
  max_retained_bytes   BIGINT NOT NULL,
  reserved_bytes       BIGINT NOT NULL,
  retained_bytes       BIGINT NOT NULL,
  -- As declared by the response; NULL when it declared none.
  content_type         TEXT CHECK (octet_length(content_type) BETWEEN 1 AND 255),
  http_status          INTEGER NOT NULL CHECK (http_status BETWEEN 100 AND 599),
  -- As declared by the response; NULL when it declared none.
  content_length       BIGINT CHECK (content_length >= 0),
  -- Computed by require_finalized_bytes_accounted, never by the writer.
  retained_digest      TEXT,
  created_at           TIMESTAMPTZ NOT NULL,
  finalized_at         TIMESTAMPTZ,
  CONSTRAINT uniq_artifact_run_id UNIQUE (run_id, id),
  CONSTRAINT uniq_artifact_attempt_identity UNIQUE (run_id, attempt_id, id),
  -- M1 captures one response per attempt.
  CONSTRAINT uniq_artifact_one_per_attempt UNIQUE (run_id, attempt_id),
  CHECK (retained_bytes <= max_retained_bytes),
  CHECK (lifecycle <> 'staging' OR (capture_completeness IS NULL AND reserved_bytes = max_retained_bytes)),
  CHECK (lifecycle <> 'finalized' OR (capture_completeness IS NOT NULL AND finalized_at IS NOT NULL AND reserved_bytes = 0)),
  CHECK (lifecycle <> 'finalized' OR capture_completeness <> 'complete' OR (retained_digest IS NOT NULL AND capture_reason_code IS NULL)),
  CHECK (lifecycle <> 'finalized' OR capture_completeness <> 'incomplete' OR capture_reason_code IS NOT NULL)
);

CREATE TABLE neoraptor.attempt_observations (
  id           UUID PRIMARY KEY,
  run_id       UUID NOT NULL,
  attempt_id   UUID NOT NULL,
  availability neoraptor.observation_availability NOT NULL,
  reason_code  neoraptor.capture_reason_code,
  artifact_id  UUID,
  event_id     UUID NOT NULL,
  recorded_at  TIMESTAMPTZ NOT NULL,
  CONSTRAINT uniq_observation_run_id UNIQUE (run_id, id),
  CONSTRAINT uniq_attempt_observation UNIQUE (run_id, attempt_id),
  -- An artifact exists exactly when response headers arrived.
  CHECK ((availability = 'unavailable') = (artifact_id IS NULL)),
  CHECK ((availability = 'complete') = (reason_code IS NULL))
);

CREATE TABLE neoraptor.artifact_chunks (
  run_id       UUID NOT NULL,
  artifact_id  UUID NOT NULL,
  chunk_number INTEGER NOT NULL CHECK (chunk_number >= 0),
  chunk_bytes  BYTEA NOT NULL,
  byte_count   INTEGER NOT NULL,
  created_at   TIMESTAMPTZ NOT NULL,
  PRIMARY KEY (run_id, artifact_id, chunk_number),
  CONSTRAINT artifact_chunks_size
    CHECK (byte_count = octet_length(chunk_bytes) AND byte_count BETWEEN 1 AND 16384)
);

CREATE TABLE neoraptor.artifact_event_links (
  run_id      UUID NOT NULL,
  artifact_id UUID PRIMARY KEY,
  event_id    UUID NOT NULL,
  link_kind   TEXT NOT NULL,
  created_at  TIMESTAMPTZ NOT NULL,
  -- Exactly one link kind is in use today; widen only when a second is
  -- actually needed.
  CHECK (link_kind = 'artifact_finalized')
);
CREATE INDEX idx_artifact_event_link_event ON neoraptor.artifact_event_links (run_id, event_id);

-- ============================================================
-- Composite foreign keys (mirrors schema.dbml's bottom Ref: block)
-- ============================================================

-- A run is stored with its accounting and first event, or not at all. Checked
-- at commit, because these rows also reference the run.
ALTER TABLE neoraptor.runs
  ADD CONSTRAINT fk_run_capture_accounting
    FOREIGN KEY (id) REFERENCES neoraptor.run_capture_accounting (run_id)
    DEFERRABLE INITIALLY DEFERRED,
  ADD CONSTRAINT fk_run_first_event
    FOREIGN KEY (id, first_event_sequence)
    REFERENCES neoraptor.run_events (run_id, event_sequence)
    DEFERRABLE INITIALLY DEFERRED;

ALTER TABLE neoraptor.approvals
  ADD CONSTRAINT fk_approval_request
    FOREIGN KEY (run_id, request_id) REFERENCES neoraptor.probe_requests (run_id, id),
  ADD CONSTRAINT fk_approval_configuration
    FOREIGN KEY (run_id, policy_revision_id, fixture_config_revision_id, execution_config_revision_id)
    REFERENCES neoraptor.scope_policies (run_id, id, fixture_config_revision_id, execution_config_revision_id);

ALTER TABLE neoraptor.policy_revocations
  ADD CONSTRAINT fk_revocation_policy
    FOREIGN KEY (run_id, policy_revision_id) REFERENCES neoraptor.scope_policies (run_id, id);

ALTER TABLE neoraptor.execution_attempts
  ADD CONSTRAINT fk_attempt_approval
    FOREIGN KEY (run_id, request_id, approval_id) REFERENCES neoraptor.approvals (run_id, request_id, id);

ALTER TABLE neoraptor.start_idempotency
  ADD CONSTRAINT fk_idempotency_request
    FOREIGN KEY (run_id, request_id) REFERENCES neoraptor.probe_requests (run_id, id),
  ADD CONSTRAINT fk_idempotency_attempt
    FOREIGN KEY (run_id, request_id, approval_id, attempt_id)
    REFERENCES neoraptor.execution_attempts (run_id, request_id, approval_id, id);

ALTER TABLE neoraptor.run_events
  ADD CONSTRAINT fk_event_request
    FOREIGN KEY (run_id, request_id) REFERENCES neoraptor.probe_requests (run_id, id),
  ADD CONSTRAINT fk_event_policy
    FOREIGN KEY (run_id, policy_revision_id) REFERENCES neoraptor.scope_policies (run_id, id),
  ADD CONSTRAINT fk_event_attempt
    FOREIGN KEY (run_id, attempt_id) REFERENCES neoraptor.execution_attempts (run_id, id);

ALTER TABLE neoraptor.evidence_artifacts
  ADD CONSTRAINT fk_artifact_attempt
    FOREIGN KEY (run_id, attempt_id) REFERENCES neoraptor.execution_attempts (run_id, id);

ALTER TABLE neoraptor.attempt_observations
  ADD CONSTRAINT fk_observation_attempt
    FOREIGN KEY (run_id, attempt_id) REFERENCES neoraptor.execution_attempts (run_id, id),
  ADD CONSTRAINT fk_observation_artifact
    FOREIGN KEY (run_id, attempt_id, artifact_id) REFERENCES neoraptor.evidence_artifacts (run_id, attempt_id, id),
  ADD CONSTRAINT fk_observation_event
    FOREIGN KEY (run_id, event_id) REFERENCES neoraptor.run_events (run_id, id);

ALTER TABLE neoraptor.artifact_chunks
  ADD CONSTRAINT fk_chunk_artifact
    FOREIGN KEY (run_id, artifact_id) REFERENCES neoraptor.evidence_artifacts (run_id, id);

ALTER TABLE neoraptor.artifact_event_links
  ADD CONSTRAINT fk_link_artifact
    FOREIGN KEY (run_id, artifact_id) REFERENCES neoraptor.evidence_artifacts (run_id, id),
  ADD CONSTRAINT fk_link_event
    FOREIGN KEY (run_id, event_id) REFERENCES neoraptor.run_events (run_id, id);

-- ============================================================
-- Triggers
-- ============================================================

-- Actor-kind binding on run_events: a role can record a fact only as
-- itself. SECURITY INVOKER (the default) is required here, never DEFINER:
-- see docs/m1-protocol.md.
CREATE FUNCTION neoraptor.enforce_run_events_actor_kind()
RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY INVOKER
AS $$
BEGIN
  IF current_user = 'neoraptor_control' THEN
    IF NEW.actor NOT IN ('operator', 'control_service') THEN
      RAISE EXCEPTION 'neoraptor_control may only insert run_events as operator or control_service, got %', NEW.actor
        USING ERRCODE = '22023';
    END IF;
  ELSIF current_user = 'neoraptor_broker' THEN
    IF NEW.actor <> 'broker' THEN
      RAISE EXCEPTION 'neoraptor_broker may only insert run_events as broker, got %', NEW.actor
        USING ERRCODE = '22023';
    END IF;
  ELSIF current_user = 'neoraptor_ingestion' THEN
    IF NEW.actor <> 'worker_report' THEN
      RAISE EXCEPTION 'neoraptor_ingestion may only insert run_events as worker_report, got %', NEW.actor
        USING ERRCODE = '22023';
    END IF;
  END IF;
  RETURN NEW;
END;
$$;

CREATE TRIGGER run_events_actor_kind_binding
  BEFORE INSERT ON neoraptor.run_events
  FOR EACH ROW
  EXECUTE FUNCTION neoraptor.enforce_run_events_actor_kind();

-- Closed capture: once an operator closes a run's capture, nothing more is
-- captured for it. Both functions take lock class 5 (run capture,
-- docs/m1-protocol.md), so a write and a closure never overlap. Callers take
-- the lock first, before any row; retaking it here is then free.
CREATE FUNCTION neoraptor.lock_run_capture_for_closure()
RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY INVOKER
AS $$
BEGIN
  PERFORM pg_advisory_xact_lock(5, hashtext(NEW.run_id::text));
  RETURN NEW;
END;
$$;

CREATE TRIGGER run_events_capture_closure_lock
  BEFORE INSERT ON neoraptor.run_events
  FOR EACH ROW
  WHEN (NEW.kind = 'capture_closed_unverified')
  EXECUTE FUNCTION neoraptor.lock_run_capture_for_closure();

CREATE FUNCTION neoraptor.reject_write_when_capture_closed()
RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY INVOKER
AS $$
BEGIN
  -- A stricter level keeps the snapshot from before the wait, so the check below
  -- would miss a closure. Any role can choose its level, so refuse it here.
  IF current_setting('transaction_isolation') <> 'read committed' THEN
    RAISE EXCEPTION 'capture writes require READ COMMITTED'
      USING ERRCODE = '55000';
  END IF;
  PERFORM pg_advisory_xact_lock(5, hashtext(NEW.run_id::text));
  -- A separate statement, so it sees a closure committed during the wait.
  IF EXISTS (
    SELECT 1 FROM neoraptor.run_events
    WHERE run_id = NEW.run_id AND kind = 'capture_closed_unverified'
  ) THEN
    RAISE EXCEPTION 'run % capture is closed', NEW.run_id
      USING ERRCODE = '22023';
  END IF;
  RETURN NEW;
END;
$$;

-- Triggers fire in name order: capture_open must sort before the triggers that
-- lock the parent artifact row.
CREATE TRIGGER run_capture_accounting_capture_open
  BEFORE UPDATE ON neoraptor.run_capture_accounting
  FOR EACH ROW
  EXECUTE FUNCTION neoraptor.reject_write_when_capture_closed();

CREATE TRIGGER evidence_artifacts_capture_open
  BEFORE INSERT OR UPDATE ON neoraptor.evidence_artifacts
  FOR EACH ROW
  EXECUTE FUNCTION neoraptor.reject_write_when_capture_closed();

CREATE TRIGGER artifact_chunks_capture_open
  BEFORE INSERT ON neoraptor.artifact_chunks
  FOR EACH ROW
  EXECUTE FUNCTION neoraptor.reject_write_when_capture_closed();

-- Finalized-row immutability: evidence_artifacts.
CREATE FUNCTION neoraptor.reject_finalized_artifact_change()
RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY INVOKER
AS $$
BEGIN
  IF OLD.lifecycle = 'finalized' THEN
    RAISE EXCEPTION 'evidence_artifacts row % is finalized and immutable', OLD.id
      USING ERRCODE = '22023';
  END IF;
  IF TG_OP = 'DELETE' THEN
    RETURN OLD;
  END IF;
  RETURN NEW;
END;
$$;

CREATE TRIGGER evidence_artifacts_finalized_immutable
  BEFORE UPDATE OR DELETE ON neoraptor.evidence_artifacts
  FOR EACH ROW
  EXECUTE FUNCTION neoraptor.reject_finalized_artifact_change();

-- Finalized-row immutability: artifact_chunks. No UPDATE branch: no role is
-- ever granted UPDATE on this table.
CREATE FUNCTION neoraptor.reject_chunk_write_when_artifact_finalized()
RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY INVOKER
AS $$
DECLARE
  parent_lifecycle neoraptor.artifact_lifecycle;
  target_run_id UUID;
  target_artifact_id UUID;
BEGIN
  IF TG_OP = 'DELETE' THEN
    target_run_id := OLD.run_id;
    target_artifact_id := OLD.artifact_id;
  ELSE
    target_run_id := NEW.run_id;
    target_artifact_id := NEW.artifact_id;
  END IF;

  SELECT lifecycle INTO parent_lifecycle
  FROM neoraptor.evidence_artifacts
  WHERE run_id = target_run_id AND id = target_artifact_id
  -- Waits for an in-flight finalization and reads its committed state.
  FOR NO KEY UPDATE;

  IF parent_lifecycle = 'finalized' THEN
    RAISE EXCEPTION 'artifact_chunks row for artifact % is finalized and immutable', target_artifact_id
      USING ERRCODE = '22023';
  END IF;

  IF TG_OP = 'DELETE' THEN
    RETURN OLD;
  END IF;
  RETURN NEW;
END;
$$;

CREATE TRIGGER artifact_chunks_finalized_immutable
  BEFORE INSERT OR DELETE ON neoraptor.artifact_chunks
  FOR EACH ROW
  EXECUTE FUNCTION neoraptor.reject_chunk_write_when_artifact_finalized();

-- Counts each chunk toward its artifact, so the check on max_retained_bytes also
-- bounds staging.
CREATE FUNCTION neoraptor.count_staged_chunk()
RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY INVOKER
AS $$
BEGIN
  UPDATE neoraptor.evidence_artifacts
  SET retained_bytes = retained_bytes + NEW.byte_count
  WHERE run_id = NEW.run_id AND id = NEW.artifact_id;
  RETURN NULL;
END;
$$;

CREATE TRIGGER artifact_chunks_counted
  AFTER INSERT ON neoraptor.artifact_chunks
  FOR EACH ROW
  EXECUTE FUNCTION neoraptor.count_staged_chunk();

-- A finalized artifact holds exactly its accounted bytes, in chunks numbered
-- without gaps. Its digest always comes from those stored bytes.
CREATE FUNCTION neoraptor.require_finalized_bytes_accounted()
RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY INVOKER
AS $$
DECLARE
  chunk_bytes_total BIGINT;
  without_gaps BOOLEAN;
BEGIN
  IF NEW.lifecycle <> 'finalized' THEN
    NEW.retained_digest := NULL;
    RETURN NEW;
  END IF;
  SELECT coalesce(sum(byte_count), 0), count(*) = coalesce(max(chunk_number) + 1, 0)
  INTO chunk_bytes_total, without_gaps
  FROM neoraptor.artifact_chunks
  WHERE run_id = NEW.run_id AND artifact_id = NEW.id;
  IF NEW.retained_bytes IS DISTINCT FROM chunk_bytes_total THEN
    RAISE EXCEPTION 'artifact % retained_bytes does not match its chunk bytes', NEW.id
      USING ERRCODE = '22023';
  END IF;
  IF NOT without_gaps THEN
    RAISE EXCEPTION 'artifact % has a missing chunk', NEW.id
      USING ERRCODE = '22023';
  END IF;
  SELECT 'sha256:' || encode(
           sha256(coalesce(string_agg(chunk_bytes, ''::bytea ORDER BY chunk_number), ''::bytea)),
           'hex')
  INTO NEW.retained_digest
  FROM neoraptor.artifact_chunks
  WHERE run_id = NEW.run_id AND artifact_id = NEW.id;
  RETURN NEW;
END;
$$;

CREATE TRIGGER evidence_artifacts_finalized_accounted
  BEFORE INSERT OR UPDATE ON neoraptor.evidence_artifacts
  FOR EACH ROW
  EXECUTE FUNCTION neoraptor.require_finalized_bytes_accounted();

-- Finalized evidence commits only with its event, the link to it, and the
-- attempt's observation, and all of them must agree with the artifact.
CREATE FUNCTION neoraptor.require_finalization_recorded()
RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY INVOKER
AS $$
BEGIN
  IF NOT EXISTS (
    SELECT 1
    FROM neoraptor.artifact_event_links l
    JOIN neoraptor.run_events e ON e.run_id = l.run_id AND e.id = l.event_id
    JOIN neoraptor.attempt_observations o ON o.run_id = l.run_id AND o.artifact_id = l.artifact_id
    WHERE l.run_id = NEW.run_id AND l.artifact_id = NEW.id
      AND e.kind = 'artifact_finalized' AND e.attempt_id = NEW.attempt_id
      AND e.payload = jsonb_strip_nulls(jsonb_build_object(
        'artifact_id', NEW.id, 'completeness', NEW.capture_completeness,
        'reason', NEW.capture_reason_code, 'http_status', NEW.http_status,
        'retained_bytes', NEW.retained_bytes, 'max_retained_bytes', NEW.max_retained_bytes,
        'digest', NEW.retained_digest))
  ) THEN
    RAISE EXCEPTION 'artifact % is finalized without matching records', NEW.id
      USING ERRCODE = '22023';
  END IF;
  RETURN NULL;
END;
$$;

CREATE CONSTRAINT TRIGGER evidence_artifacts_finalization_recorded
  AFTER INSERT OR UPDATE ON neoraptor.evidence_artifacts
  DEFERRABLE INITIALLY DEFERRED
  FOR EACH ROW
  WHEN (NEW.lifecycle = 'finalized')
  EXECUTE FUNCTION neoraptor.require_finalization_recorded();

CREATE FUNCTION neoraptor.require_observation_supported()
RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY INVOKER
AS $$
DECLARE
  -- As it is at commit, not as it was when this check was queued.
  o neoraptor.attempt_observations;
BEGIN
  SELECT * INTO o FROM neoraptor.attempt_observations WHERE id = NEW.id;
  IF NOT EXISTS (
    SELECT 1 FROM neoraptor.run_events
    WHERE run_id = o.run_id AND id = o.event_id
      AND kind = 'observation_recorded' AND attempt_id = o.attempt_id
      AND payload = jsonb_strip_nulls(jsonb_build_object(
        'availability', o.availability, 'reason', o.reason_code, 'artifact_id', o.artifact_id))
  ) THEN
    RAISE EXCEPTION 'observation % does not match its event', o.id
      USING ERRCODE = '22023';
  END IF;
  IF o.artifact_id IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM neoraptor.evidence_artifacts
    WHERE run_id = o.run_id AND id = o.artifact_id AND lifecycle = 'finalized'
      AND capture_completeness::text = o.availability::text
      AND capture_reason_code IS NOT DISTINCT FROM o.reason_code
  ) THEN
    RAISE EXCEPTION 'observation % does not match its artifact', o.id
      USING ERRCODE = '22023';
  END IF;
  RETURN NULL;
END;
$$;

CREATE CONSTRAINT TRIGGER attempt_observations_supported
  AFTER INSERT ON neoraptor.attempt_observations
  DEFERRABLE INITIALLY DEFERRED
  FOR EACH ROW
  EXECUTE FUNCTION neoraptor.require_observation_supported();

-- Changing an operator waits for in-flight admissions that hold the shared
-- side of this lock, however the change is made. A row lock cannot do this:
-- no application role holds UPDATE on operators.
CREATE FUNCTION neoraptor.lock_operator_status()
RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY INVOKER
AS $$
BEGIN
  PERFORM pg_advisory_xact_lock(0, hashtext(OLD.id::text));
  IF TG_OP = 'DELETE' THEN
    RETURN OLD;
  END IF;
  RETURN NEW;
END;
$$;

CREATE TRIGGER operators_status_lock
  BEFORE UPDATE OR DELETE ON neoraptor.operators
  FOR EACH ROW
  EXECUTE FUNCTION neoraptor.lock_operator_status();

-- Adding a policy revision or a revocation takes the run authorization lock
-- (class 3, docs/m1-protocol.md), so it is strictly ordered against an
-- authorization check of that run, however it is written.
CREATE FUNCTION neoraptor.lock_run_authorization()
RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY INVOKER
AS $$
BEGIN
  PERFORM pg_advisory_xact_lock(3, hashtext(NEW.run_id::text));
  RETURN NEW;
END;
$$;

CREATE TRIGGER scope_policies_authorization_lock
  BEFORE INSERT ON neoraptor.scope_policies
  FOR EACH ROW
  EXECUTE FUNCTION neoraptor.lock_run_authorization();

CREATE TRIGGER policy_revocations_authorization_lock
  BEFORE INSERT ON neoraptor.policy_revocations
  FOR EACH ROW
  EXECUTE FUNCTION neoraptor.lock_run_authorization();

-- Slot release guard (docs/m1-protocol.md#slot-release-guard).
CREATE FUNCTION neoraptor.require_initial_claim()
RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY INVOKER
AS $$
BEGIN
  IF NEW.launch_progress <> 'reserved'
     OR num_nonnulls(NEW.worker_end, NEW.broker_instance_id, NEW.container_id, NEW.create_start_started_at,
                     NEW.start_requested_at, NEW.observed_worker_started_at, NEW.claimed_at,
                     NEW.cleanup_confirmed_at) > 0
  THEN
    RAISE EXCEPTION 'claim for attempt % must start reserved', NEW.attempt_id
      USING ERRCODE = '55000';
  END IF;
  RETURN NEW;
END;
$$;

CREATE TRIGGER execution_claims_initial_state
  BEFORE INSERT ON neoraptor.execution_claims
  FOR EACH ROW
  EXECUTE FUNCTION neoraptor.require_initial_claim();

-- Claim fencing (docs/m1-protocol.md#claim-fencing). NR001: the broker was replaced.
-- NR002: claims of another host are unfinished.
CREATE FUNCTION neoraptor.assign_broker_epoch()
RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY INVOKER
AS $$
BEGIN
  IF current_setting('transaction_isolation') <> 'read committed' THEN
    RAISE EXCEPTION 'registering a broker requires READ COMMITTED' USING ERRCODE = '55000';
  END IF;
  -- Waits for every write of the broker that this one replaces.
  PERFORM pg_advisory_xact_lock(0, hashtext('broker_epoch'));
  IF EXISTS (
    SELECT 1 FROM neoraptor.execution_claims c
    JOIN neoraptor.broker_instances b ON b.id = c.broker_instance_id
    WHERE c.broker_instance_id IS NOT NULL AND c.cleanup_confirmed_at IS NULL
      AND b.host_identity <> NEW.host_identity
  ) THEN
    RAISE EXCEPTION 'another host has unfinished claims' USING ERRCODE = 'NR002';
  END IF;
  SELECT coalesce(max(epoch), 0) + 1 INTO NEW.epoch FROM neoraptor.broker_instances;
  RETURN NEW;
END;
$$;

CREATE TRIGGER broker_instances_epoch
  BEFORE INSERT ON neoraptor.broker_instances
  FOR EACH ROW
  EXECUTE FUNCTION neoraptor.assign_broker_epoch();

-- The current broker's ID, if this transaction states its epoch. Holds off a
-- replacement until the transaction ends.
CREATE FUNCTION neoraptor.require_current_broker()
RETURNS UUID
LANGUAGE plpgsql
SECURITY INVOKER
AS $$
DECLARE
  stated TEXT := current_setting('neoraptor.broker_epoch', true);
  newest neoraptor.broker_instances;
BEGIN
  -- A stricter level keeps the snapshot from before the wait and would miss the
  -- replacement.
  IF current_setting('transaction_isolation') <> 'read committed' THEN
    RAISE EXCEPTION 'broker writes require READ COMMITTED' USING ERRCODE = '55000';
  END IF;
  PERFORM pg_advisory_xact_lock_shared(0, hashtext('broker_epoch'));
  SELECT * INTO newest FROM neoraptor.broker_instances ORDER BY epoch DESC LIMIT 1;
  IF stated IS DISTINCT FROM newest.epoch::text OR stated IS NULL THEN
    RAISE EXCEPTION 'broker epoch "%" is not the current one', stated USING ERRCODE = 'NR001';
  END IF;
  RETURN newest.id;
END;
$$;

CREATE FUNCTION neoraptor.fence_broker_event()
RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY INVOKER
AS $$
BEGIN
  PERFORM neoraptor.require_current_broker();
  RETURN NEW;
END;
$$;

CREATE TRIGGER run_events_broker_fence
  BEFORE INSERT ON neoraptor.run_events
  FOR EACH ROW
  WHEN (NEW.actor = 'broker')
  EXECUTE FUNCTION neoraptor.fence_broker_event();

-- A claim moves only forward, and only its owner launches. A later broker can still
-- record the container it found, the worker's end, and the cleanup.
CREATE FUNCTION neoraptor.guard_execution_claim()
RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY INVOKER
AS $$
DECLARE
  current_broker UUID := neoraptor.require_current_broker();
  evidence neoraptor.event_kind;
BEGIN
  IF (NEW.attempt_id, NEW.worker_identity, NEW.reserved_at)
       IS DISTINCT FROM (OLD.attempt_id, OLD.worker_identity, OLD.reserved_at)
     OR NEW.broker_instance_id IS DISTINCT FROM coalesce(OLD.broker_instance_id, NEW.broker_instance_id)
     OR NEW.container_id IS DISTINCT FROM coalesce(OLD.container_id, NEW.container_id)
     OR NEW.worker_end IS DISTINCT FROM coalesce(OLD.worker_end, NEW.worker_end)
     OR NEW.cleanup_confirmed_at
          IS DISTINCT FROM coalesce(OLD.cleanup_confirmed_at, NEW.cleanup_confirmed_at)
     -- After cleanup the slot may pass to another attempt, so this one is final.
     OR (OLD.cleanup_confirmed_at IS NOT NULL
         AND (NEW.launch_progress, NEW.container_id)
               IS DISTINCT FROM (OLD.launch_progress, OLD.container_id))
  THEN
    RAISE EXCEPTION 'claim for attempt % cannot change what it recorded', OLD.attempt_id
      USING ERRCODE = '55000';
  END IF;
  IF NEW.launch_progress = OLD.launch_progress THEN
    RETURN NEW;
  END IF;

  IF NEW.broker_instance_id IS DISTINCT FROM current_broker THEN
    RAISE EXCEPTION 'claim for attempt % belongs to an earlier broker', OLD.attempt_id
      USING ERRCODE = '55000';
  END IF;
  IF (OLD.launch_progress, NEW.launch_progress) NOT IN (
       ('reserved', 'claimed'),
       ('claimed', 'launch_authorized'),
       ('launch_authorized', 'create_requested'),
       ('create_requested', 'container_created'),
       ('container_created', 'start_requested'),
       ('start_requested', 'worker_started'),
       ('launch_authorized', 'launch_failed'),
       ('create_requested', 'launch_failed'),
       ('container_created', 'launch_failed'),
       ('start_requested', 'launch_failed'))
     OR (OLD.worker_end IS NOT NULL AND NEW.launch_progress <> 'launch_failed')
  THEN
    RAISE EXCEPTION 'claim for attempt % cannot go from % to %',
      OLD.attempt_id, OLD.launch_progress, NEW.launch_progress
      USING ERRCODE = '55000';
  END IF;

  evidence := CASE NEW.launch_progress
    WHEN 'claimed' THEN 'execution_claimed'
    WHEN 'launch_authorized' THEN 'launch_authorized'
    WHEN 'container_created' THEN 'worker_created'
    WHEN 'worker_started' THEN 'worker_started'
    WHEN 'launch_failed' THEN 'launch_failed'
  END;
  IF evidence IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM neoraptor.execution_attempts a
    JOIN neoraptor.run_events v ON v.run_id = a.run_id AND v.attempt_id = a.id
    WHERE a.id = OLD.attempt_id AND v.kind = evidence
  ) THEN
    RAISE EXCEPTION 'claim for attempt % lacks its % event', OLD.attempt_id, evidence
      USING ERRCODE = '55000';
  END IF;
  RETURN NEW;
END;
$$;

CREATE TRIGGER execution_claims_guard
  BEFORE UPDATE ON neoraptor.execution_claims
  FOR EACH ROW
  EXECUTE FUNCTION neoraptor.guard_execution_claim();

-- Why the slot must stay with `attempt`, or NULL if it can be released. The codes
-- match ReleaseBlocker in crates/db/src/slot.rs. Whatever is missing counts against
-- the release.
CREATE FUNCTION neoraptor.slot_release_blocker(attempt UUID)
RETURNS TEXT
LANGUAGE sql
STABLE
SECURITY INVOKER
AS $$
  SELECT CASE
    WHEN c.cleanup_confirmed_at IS NULL OR (e.launched AND NOT e.stopped)
      THEN 'worker_not_confirmed'
    WHEN NOT e.has_outcome
      THEN 'outcome_missing'
    WHEN (e.capture_closed OR (s.settled AND (NOT e.launched OR s.observed))) IS NOT TRUE
      THEN 'capture_unresolved'
  END
  FROM (VALUES (attempt)) AS wanted (id)
  LEFT JOIN neoraptor.execution_attempts a ON a.id = wanted.id
  LEFT JOIN neoraptor.execution_claims c ON c.attempt_id = a.id
  CROSS JOIN LATERAL (
    SELECT count(*) FILTER (WHERE v.attempt_id = a.id AND v.kind = 'launch_authorized') > 0
             AS launched,
           count(*) FILTER (WHERE v.attempt_id = a.id AND v.kind = 'worker_stopped') > 0
             AS stopped,
           count(*) FILTER (WHERE v.attempt_id = a.id AND v.kind = 'attempt_outcome_recorded') > 0
             AS has_outcome,
           count(*) FILTER (WHERE v.kind = 'capture_closed_unverified') > 0
             AS capture_closed
    FROM neoraptor.run_events v
    WHERE v.run_id = a.run_id
  ) e
  CROSS JOIN LATERAL (
    SELECT (
             SELECT r.reserved_bytes = 0
                    AND r.retained_bytes = (
                      SELECT coalesce(sum(f.retained_bytes), 0)
                      FROM neoraptor.evidence_artifacts f
                      WHERE f.run_id = a.run_id AND f.lifecycle = 'finalized')
             FROM neoraptor.run_capture_accounting r
             WHERE r.run_id = a.run_id
           )
           AND NOT EXISTS (
             SELECT 1 FROM neoraptor.evidence_artifacts f
             WHERE f.run_id = a.run_id AND f.lifecycle = 'staging'
           ) AS settled,
           EXISTS (
             SELECT 1 FROM neoraptor.attempt_observations o
             WHERE o.run_id = a.run_id AND o.attempt_id = a.id
           ) AS observed
  ) s
$$;

CREATE FUNCTION neoraptor.guard_execution_slot()
RETURNS TRIGGER
LANGUAGE plpgsql
SECURITY INVOKER
AS $$
DECLARE
  blocker TEXT;
BEGIN
  IF OLD.state = 'recovery_disabled' AND NEW.state = 'enabled'
     AND OLD.active_attempt_id IS NOT NULL THEN
    RAISE EXCEPTION 'the execution slot is enabled only when it is free'
      USING ERRCODE = '55000';
  END IF;
  IF NEW.active_attempt_id IS NOT DISTINCT FROM OLD.active_attempt_id THEN
    RETURN NEW;
  END IF;

  IF OLD.active_attempt_id IS NULL THEN
    IF OLD.state <> 'enabled' OR NEW.state <> 'enabled' OR NOT EXISTS (
      SELECT 1 FROM neoraptor.execution_claims
      WHERE attempt_id = NEW.active_attempt_id
        AND launch_progress = 'reserved' AND cleanup_confirmed_at IS NULL
    ) THEN
      RAISE EXCEPTION 'attempt % cannot occupy the execution slot', NEW.active_attempt_id
        USING ERRCODE = '55000';
    END IF;
    RETURN NEW;
  END IF;

  IF NEW.active_attempt_id IS NOT NULL THEN
    RAISE EXCEPTION 'the execution slot is held by attempt %', OLD.active_attempt_id
      USING ERRCODE = '55000';
  END IF;
  blocker := neoraptor.slot_release_blocker(OLD.active_attempt_id);
  IF blocker IS NOT NULL THEN
    RAISE EXCEPTION 'attempt % keeps the execution slot: %', OLD.active_attempt_id, blocker
      USING ERRCODE = '55000';
  END IF;
  RETURN NEW;
END;
$$;

CREATE TRIGGER deployment_execution_slot_guard
  BEFORE UPDATE ON neoraptor.deployment_execution_slot
  FOR EACH ROW
  EXECUTE FUNCTION neoraptor.guard_execution_slot();

-- ============================================================
-- Privileges
-- ============================================================

REVOKE ALL ON SCHEMA neoraptor FROM PUBLIC;
GRANT USAGE ON SCHEMA neoraptor TO neoraptor_control, neoraptor_broker, neoraptor_ingestion;
-- No ALTER DEFAULT PRIVILEGES: a table added by a future migration starts
-- with no grant to any role until this file is updated to grant it.

REVOKE ALL ON ALL TABLES IN SCHEMA neoraptor FROM PUBLIC;

GRANT SELECT ON neoraptor.operators TO neoraptor_control;
-- Only what tells whether an operator may still act.
GRANT SELECT (id, active) ON neoraptor.operators TO neoraptor_broker;

GRANT SELECT, INSERT ON neoraptor.fixture_config_revisions TO neoraptor_control;
GRANT SELECT ON neoraptor.fixture_config_revisions TO neoraptor_broker;

GRANT SELECT, INSERT ON neoraptor.resource_limits TO neoraptor_control;
GRANT SELECT ON neoraptor.resource_limits TO neoraptor_broker, neoraptor_ingestion;

GRANT SELECT, INSERT ON neoraptor.execution_config_revisions TO neoraptor_control;
GRANT SELECT ON neoraptor.execution_config_revisions TO neoraptor_broker;

GRANT SELECT ON neoraptor.deployment_identity TO neoraptor_control;

GRANT SELECT, INSERT ON neoraptor.runs TO neoraptor_control;
GRANT SELECT ON neoraptor.runs TO neoraptor_broker, neoraptor_ingestion;

GRANT SELECT, INSERT ON neoraptor.scope_policies TO neoraptor_control;
GRANT SELECT ON neoraptor.scope_policies TO neoraptor_broker;

GRANT SELECT, INSERT ON neoraptor.probe_requests TO neoraptor_control;
GRANT SELECT ON neoraptor.probe_requests TO neoraptor_broker;

GRANT SELECT, INSERT ON neoraptor.approvals TO neoraptor_control;
GRANT SELECT ON neoraptor.approvals TO neoraptor_broker;
-- Only what sizes a capture reservation.
GRANT SELECT (id, run_id, resource_limits_id) ON neoraptor.approvals TO neoraptor_ingestion;

GRANT SELECT, INSERT ON neoraptor.policy_revocations TO neoraptor_control;
GRANT SELECT ON neoraptor.policy_revocations TO neoraptor_broker;

GRANT SELECT, INSERT ON neoraptor.execution_attempts TO neoraptor_control;
GRANT SELECT ON neoraptor.execution_attempts TO neoraptor_broker, neoraptor_ingestion;

GRANT SELECT, INSERT ON neoraptor.start_idempotency TO neoraptor_control;

GRANT SELECT, INSERT ON neoraptor.broker_instances TO neoraptor_broker;

GRANT SELECT, INSERT ON neoraptor.execution_claims TO neoraptor_control;
GRANT SELECT, UPDATE ON neoraptor.execution_claims TO neoraptor_broker;

GRANT SELECT, UPDATE ON neoraptor.deployment_execution_slot TO neoraptor_control;
GRANT SELECT ON neoraptor.deployment_execution_slot TO neoraptor_broker;

GRANT SELECT, INSERT ON neoraptor.run_events TO neoraptor_control, neoraptor_broker, neoraptor_ingestion;

GRANT SELECT, INSERT ON neoraptor.run_capture_accounting TO neoraptor_control;
GRANT SELECT, UPDATE ON neoraptor.run_capture_accounting TO neoraptor_ingestion;

GRANT SELECT ON neoraptor.evidence_artifacts TO neoraptor_control;
GRANT SELECT, INSERT, UPDATE ON neoraptor.evidence_artifacts TO neoraptor_ingestion;

GRANT SELECT ON neoraptor.attempt_observations TO neoraptor_control;
GRANT SELECT, INSERT ON neoraptor.attempt_observations TO neoraptor_ingestion;

GRANT SELECT ON neoraptor.artifact_chunks TO neoraptor_control;
GRANT SELECT, INSERT ON neoraptor.artifact_chunks TO neoraptor_ingestion;

GRANT SELECT ON neoraptor.artifact_event_links TO neoraptor_control;
GRANT SELECT, INSERT ON neoraptor.artifact_event_links TO neoraptor_ingestion;

-- Defense in depth: explicitly deny UPDATE/DELETE on every append-only
-- table, even where no grant was made above, against a future grant added
-- by mistake.
REVOKE UPDATE, DELETE ON
  neoraptor.run_events,
  neoraptor.scope_policies,
  neoraptor.probe_requests,
  neoraptor.approvals,
  neoraptor.policy_revocations,
  neoraptor.fixture_config_revisions,
  neoraptor.execution_config_revisions,
  neoraptor.resource_limits,
  neoraptor.start_idempotency,
  neoraptor.broker_instances,
  neoraptor.attempt_observations,
  neoraptor.artifact_event_links
FROM neoraptor_control, neoraptor_broker, neoraptor_ingestion;
REVOKE DELETE ON neoraptor.evidence_artifacts, neoraptor.artifact_chunks
FROM neoraptor_control, neoraptor_broker, neoraptor_ingestion;
