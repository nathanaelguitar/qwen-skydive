//! Shared protocol types, model client, prompt, settings and action log.
pub mod actionlog;
pub mod client;
pub(crate) mod http;
pub mod prompt;
pub mod repeat_guard;
pub mod selftest;
pub mod settings;
pub mod types;
pub mod urlparse;
pub use types::*;
