//! PostgreSQL persistence and transactional control-plane operations.
mod access;
mod channel;
mod db;
mod enrollment;
mod error;
mod events;
mod extensions;
mod im;
mod maintenance;
mod member;
mod memory;
mod outbound;
mod question;
mod registry;
mod retrieval;
mod rows;
mod schedules;
pub mod schema;
mod secret;
mod session;
mod settings;
mod space;
mod store;
mod tickets;
mod webhook;
mod windows;
mod worker;

pub use error::OpenError;
pub use secret::{SecretError, SecretKey};
pub use store::PgStore;

#[cfg(test)]
extern crate self as meepo_server_store;
#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;
#[cfg(test)]
mod transactions;
