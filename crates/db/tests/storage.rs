//! Which database failures a caller may retry (docs/m1-protocol.md, "Transaction and
//! ordering requirements").

mod common;

use common::start_env;
use neoraptor_db::StorageError;

#[tokio::test]
async fn only_transient_failures_are_retryable() {
    let env = start_env().await;
    for (sqlstate, retryable) in [
        ("08006", true),
        ("25P03", true),
        ("40001", true),
        ("40P01", true),
        ("53300", true),
        ("55P03", true),
        ("57P01", true),
        ("57P02", true),
        ("57P03", true),
        ("22023", false),
        ("23505", false),
        ("23514", false),
        ("25006", false),
        ("42501", false),
        ("57014", false),
    ] {
        let raise =
            format!("DO $$ BEGIN RAISE EXCEPTION 'test' USING ERRCODE = '{sqlstate}'; END $$");
        let error = sqlx::raw_sql(sqlx::AssertSqlSafe(raise))
            .execute(&env.control)
            .await
            .expect_err("the statement raises");
        assert_eq!(common::sqlstate(&error), sqlstate);
        assert_eq!(
            StorageError::from(error).is_retryable(),
            retryable,
            "{sqlstate}"
        );
    }
}

#[test]
fn a_lost_connection_or_commit_is_retryable_and_a_bad_row_is_not() {
    let lost = || sqlx::Error::Io(std::io::ErrorKind::ConnectionReset.into());
    assert!(StorageError::Database(lost()).is_retryable());
    assert!(StorageError::Database(sqlx::Error::PoolTimedOut).is_retryable());
    assert!(StorageError::Indeterminate(lost()).is_retryable());
    assert!(!StorageError::Database(sqlx::Error::RowNotFound).is_retryable());
}
