//! SQLite adapter for the control plane.
//!
//! All writes run on one dedicated thread that owns the only write connection, so every `Tx*`
//! port method is an atomic `BEGIN IMMEDIATE` transaction and writers never contend. Reads go
//! through a small pool of read-only connections (WAL), so they never wait for a write.

mod access;
mod channel;
mod db;
mod enrollment;
mod error;
mod extensions;
mod im;
mod maintenance;
mod member;
mod memory;
mod migrations;
mod outbound;
mod question;
mod registry;
mod retrieval;
mod rows;
mod schedules;
mod secret;
mod session;
mod settings;
mod space;
mod store;
mod tickets;
mod webhook;
mod worker;

pub use db::Db;
pub use error::{OpenError, TxError};
pub use rusqlite::{Connection, Transaction};
pub use secret::{SecretError, SecretKey};
pub use store::SqliteStore;
