//! The Feishu channel: the long connection that receives events, the message router and the
//! streaming cards that show runs.

pub mod api;

pub mod card;
mod card_content;
mod components;
pub mod content;
mod forward;
mod gateway;
mod history;
pub mod listing;
mod platform;
pub mod proto;
mod question_card;
mod quote;
mod runtime;
mod streamer;
pub mod ws;

pub use runtime::{RuntimeDeps, spawn};
