//! M1 persistence crate: the `neoraptor` PostgreSQL schema migration and its
//! integration tests. See `docs/m1-protocol.md` and `crates/db/schema.dbml`
//! for the design this crate implements.

pub mod admission;
pub mod approval;
mod authorization;
pub mod broker;
pub mod configuration;
pub mod events;
pub mod evidence;
mod labels;
mod limits;
mod locks;
mod payload;
pub mod policy;
pub mod recovery;
pub mod replay;
pub mod runs;
pub mod slot;
pub mod stop;
mod storage;
mod transaction;

pub use payload::Payload;
pub use storage::StorageError;

/// The three M1 application roles. Each test connects as one of these, never
/// as a superuser or the migration role.
pub mod roles {
    pub const CONTROL: &str = "neoraptor_control";
    pub const BROKER: &str = "neoraptor_broker";
    pub const INGESTION: &str = "neoraptor_ingestion";
}
