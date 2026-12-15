//! `meepo-agent`'s [`ModelClient`](meepo_agent::ModelClient) on top of genai.
//!
//! genai's types stop at this crate's edge: the agent and its journal only ever see Meepo's own
//! `Message`, so upgrading genai cannot invalidate stored history.

mod client;
mod errors;
mod from_genai;
mod to_genai;

pub use client::{Endpoint, GenaiClient, Protocol};
