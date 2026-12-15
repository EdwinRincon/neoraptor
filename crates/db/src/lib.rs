//! M1 persistence crate: the `neoraptor` PostgreSQL schema migration and its
//! integration tests. See `docs/m1-protocol.md` and `crates/db/schema.dbml`
//! for the design this crate implements; this crate holds no application
//! logic yet.

/// The three M1 application roles. Each test connects as one of these, never
/// as a superuser or the migration role.
pub mod roles {
    pub const CONTROL: &str = "neoraptor_control";
    pub const BROKER: &str = "neoraptor_broker";
    pub const INGESTION: &str = "neoraptor_ingestion";
}

/// Relative path to the migration directory, for `sqlx::migrate!`.
pub const MIGRATIONS_PATH: &str = "./migrations";
