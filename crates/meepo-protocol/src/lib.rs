//! Wire contracts shared by the server, the worker and the console.
//!
//! Every type here is defined once in Rust; the JSON Schema bundle and the TypeScript types the
//! console imports are generated from it (see [`contract`]). The worker channel speaks JSON-RPC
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
pub mod prompt;
pub mod reasoning;
pub mod snapshot;
pub mod tool;
