//! Gate A: "no role holds UPDATE or DELETE on an append-only table, and no
//! role has more than its documented grants" (docs/testing.md), plus the
//! catalog checks from the Gate A roles review (schema USAGE, no
//! ALTER DEFAULT PRIVILEGES entries, no CREATE on the schema, no RLS
//! policies silently relied on).

mod common;

use common::{sqlstate, start_env};
use sqlx::Row;

const APPEND_ONLY_TABLES: &[&str] = &[
    "run_events",
    "scope_policies",
    "probe_requests",
    "approvals",
    "policy_revocations",
    "fixture_config_revisions",
    "execution_config_revisions",
    "resource_limits",
    "start_idempotency",
    "broker_instances",
    "attempt_observations",
    "artifact_event_links",
];

/// Catalog check: exhaustive over every append-only table and every
/// application role, not a sample. A single unexpected row here is itself
/// the failure (table + role + privilege named by the query).
#[tokio::test]
async fn no_role_has_update_or_delete_on_an_append_only_table() {
    let env = start_env().await;

    let rows = sqlx::query(
        "SELECT table_name, grantee, privilege_type \
         FROM information_schema.role_table_grants \
         WHERE table_schema = 'neoraptor' \
           AND table_name = ANY($1) \
           AND privilege_type IN ('UPDATE', 'DELETE') \
           AND grantee IN ('neoraptor_control', 'neoraptor_broker', 'neoraptor_ingestion')",
    )
    .bind(APPEND_ONLY_TABLES)
    .fetch_all(&env.migrator)
    .await
    .expect("query role_table_grants");

    let offending: Vec<String> = rows
        .iter()
        .map(|r| {
            format!(
                "{}.{}: {}",
                r.get::<String, _>("grantee"),
                r.get::<String, _>("table_name"),
                r.get::<String, _>("privilege_type")
            )
        })
        .collect();
    assert!(
        offending.is_empty(),
        "unexpected UPDATE/DELETE grants: {offending:?}"
    );
}

/// Recovery finalizes evidence instead of deleting it, so nobody needs to.
#[tokio::test]
async fn no_role_can_delete_anything() {
    let env = start_env().await;
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.role_table_grants \
         WHERE table_schema = 'neoraptor' AND privilege_type IN ('DELETE', 'TRUNCATE') \
           AND grantee IN ('neoraptor_control', 'neoraptor_broker', 'neoraptor_ingestion')",
    )
    .fetch_all(&env.migrator)
    .await
    .expect("query role_table_grants");
    assert!(tables.is_empty(), "unexpected grants: {tables:?}");
}

/// Catalog check: only control writes limits; the broker reads them for its
/// final check, and ingestion to size a reservation.
#[tokio::test]
async fn only_control_can_write_limits() {
    let env = start_env().await;
    let mut grants: Vec<(String, String)> = sqlx::query_as(
        "SELECT grantee::text, privilege_type::text \
         FROM information_schema.role_table_grants \
         WHERE table_schema = 'neoraptor' AND table_name = 'resource_limits' \
           AND grantee IN ('neoraptor_control', 'neoraptor_broker', 'neoraptor_ingestion')",
    )
    .fetch_all(&env.migrator)
    .await
    .expect("query role_table_grants");
    grants.sort();
    let expected = [
        ("neoraptor_broker", "SELECT"),
        ("neoraptor_control", "INSERT"),
        ("neoraptor_control", "SELECT"),
        ("neoraptor_ingestion", "SELECT"),
    ]
    .map(|(role, privilege)| (role.to_string(), privilege.to_string()));
    assert_eq!(grants, expected);
}

/// Ingestion handles untrusted bytes, so it sees only which limits were
/// approved, not who approved them or for what.
#[tokio::test]
async fn ingestion_reads_only_the_limits_of_an_approval() {
    let env = start_env().await;
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.role_column_grants \
         WHERE table_schema = 'neoraptor' AND table_name = 'approvals' \
           AND grantee = 'neoraptor_ingestion' ORDER BY 1",
    )
    .fetch_all(&env.migrator)
    .await
    .expect("query role_column_grants");
    assert_eq!(columns, ["id", "resource_limits_id", "run_id"]);
}

/// Catalog check: no role was ever granted CREATE on the neoraptor schema.
#[tokio::test]
async fn no_application_role_has_create_on_the_schema() {
    let env = start_env().await;
    for role in [
        "neoraptor_control",
        "neoraptor_broker",
        "neoraptor_ingestion",
    ] {
        let has_create: bool =
            sqlx::query_scalar("SELECT has_schema_privilege($1, 'neoraptor', 'CREATE')")
                .bind(role)
                .fetch_one(&env.migrator)
                .await
                .expect("has_schema_privilege");
        assert!(!has_create, "{role} must not have CREATE on neoraptor");
    }
}

/// Catalog check: the migration never issues ALTER DEFAULT PRIVILEGES for
/// the three application roles; a future table must start inaccessible.
#[tokio::test]
async fn no_default_privileges_are_set_for_application_roles() {
    let env = start_env().await;
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_default_acl d \
         JOIN pg_roles r ON r.oid = d.defaclrole \
         WHERE r.rolname IN ('neoraptor_control', 'neoraptor_broker', 'neoraptor_ingestion')",
    )
    .fetch_one(&env.migrator)
    .await
    .expect("query pg_default_acl");
    assert_eq!(
        count, 0,
        "no default ACL should exist for an application role"
    );
}

/// Catalog check: row-level security stays out of M1 scope; no policy was
/// silently added for the schema's tables.
#[tokio::test]
async fn no_row_level_security_policy_exists() {
    let env = start_env().await;
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pg_policies WHERE schemaname = 'neoraptor'")
            .fetch_one(&env.migrator)
            .await
            .expect("query pg_policies");
    assert_eq!(count, 0, "RLS is out of M1 scope; no policy should exist");
}

/// Runtime spot-check (not just catalog introspection): a denied UPDATE on
/// the most security-critical append-only table fails with exactly
/// insufficient_privilege (SQLSTATE 42501), not merely "an error".
#[tokio::test]
async fn control_update_on_run_events_is_denied_with_42501() {
    let env = start_env().await;
    let err = sqlx::query("UPDATE neoraptor.run_events SET actor_reference = 'x' WHERE false")
        .execute(&env.control)
        .await
        .expect_err("UPDATE on run_events must be rejected");
    assert_eq!(
        sqlstate(&err),
        "42501",
        "expected insufficient_privilege, got {err}"
    );
}

/// Positive control for the test above: neoraptor_control's actual grant
/// (SELECT on run_events) succeeds.
#[tokio::test]
async fn control_select_on_run_events_succeeds() {
    let env = start_env().await;
    sqlx::query("SELECT 1 FROM neoraptor.run_events WHERE false")
        .execute(&env.control)
        .await
        .expect("SELECT on run_events must succeed for neoraptor_control");
}

/// Runtime spot-check: neoraptor_broker has no grant at all on `runs`
/// beyond SELECT; INSERT is denied with 42501.
#[tokio::test]
async fn broker_insert_on_runs_is_denied_with_42501() {
    let env = start_env().await;
    let err = sqlx::query(
        "INSERT INTO neoraptor.runs (id, tenant_id, engagement_id, created_by, created_at) \
         VALUES (gen_random_uuid(), gen_random_uuid(), gen_random_uuid(), gen_random_uuid(), now())",
    )
    .execute(&env.broker)
    .await
    .expect_err("INSERT on runs must be rejected for neoraptor_broker");
    assert_eq!(
        sqlstate(&err),
        "42501",
        "expected insufficient_privilege, got {err}"
    );
}

/// Positive control: neoraptor_control's actual INSERT grant on `runs`
/// succeeds (exercised through the shared seed helper).
#[tokio::test]
async fn control_insert_on_runs_succeeds() {
    let env = start_env().await;
    let operator_id = common::seed_operator(&env).await;
    let (tenant_id, engagement_id) = common::seed_deployment_identity(&env).await;
    common::seed_run(&env, operator_id, tenant_id, engagement_id).await;
}
