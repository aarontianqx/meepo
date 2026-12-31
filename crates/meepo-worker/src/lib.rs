//! The worker: connects to the server, runs the turns it is dispatched and reports their events.
//!
//! A run outlives connections. Its events wait in a [`run_channel`] queue until the server
//! acknowledges them, and a run that loses the link waits for the next connection and resends.

mod attachment_file;
mod cli;
pub use cli::{client, identity_doctor, shim};
mod cold_summary;
mod config;
mod identity;
mod link;
mod live;
mod media;
mod models;
mod prompt;
mod rebuild;
mod registry;
mod reload;
mod restore;
mod run;
mod run_channel;
mod server_tool;
mod settings;
mod sink;
mod skills;
mod supervisor;
mod team;
mod turn_input;
mod worker_file;
mod workspace;

pub use config::{ConfigError, WorkerConfig};
pub use live::{LiveConfig, Settings};
pub use meepo_tools::InstructionLimits;
pub use models::{EchoModels, ModelProvider, ProviderModels};
pub use prompt::Sources;
pub use reload::{POLL, settings_of, watch as watch_config};
pub use supervisor::{ConnectionError, Worker};
pub use worker_file::{FileError, WorkerFile};
