//! Wire contracts shared by the server and worker.
//!
//! [`contract`] exports their JSON Schema bundle. The worker channel speaks JSON-RPC
//! 2.0: [`jsonrpc`] frames it, [`method`] names every request and notification, and the other
//! modules define their payloads.

pub mod contract;
pub mod delta;
pub mod dispatch;
pub mod error;
pub mod events;
pub mod handshake;
pub mod jsonrpc;
pub mod limits;
pub mod method;
pub mod notice;
pub mod process;
pub mod prompt;
pub mod reasoning;
pub mod snapshot;
pub mod tool;
