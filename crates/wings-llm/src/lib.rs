#![doc = include_str!("../README.md")]

pub mod error;
pub mod model;

pub use error::Error;
pub use model::{Model, ModelConfig, Provider};
// Keep Rig's complete response and stream semantics, including usage and non-text content.
pub use rig_core::completion::{CompletionRequest, CompletionResponse, Message};
pub use rig_core::streaming::{CompletionStream, Item, StreamEvent};
