//! The MCP host of a worker: connects to the external tool servers named in `worker.toml`,
//! discovers their tools and offers them to the agent loop as ordinary tools.
//!
//! A [`Generation`] is one all-or-nothing set of connections. Whoever holds a generation, or any
//! tool taken from it, keeps its connections open; the last holder to let go closes them. That
//! makes a reload simple: connect a new generation, publish it if it worked, and let old holders
//! (warm sessions) finish with the old one.

mod config;
mod generation;
mod tool;

pub use config::{ConfigError, McpConfig, ServerConfig, validate};
pub use generation::{Generation, McpError};
