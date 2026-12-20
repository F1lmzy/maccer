//! Taildrop extension.
//!
//! Sends files and clipboard text to online Tailscale peers and manages the
//! daemon-owned Taildrop inbox. The opt-in extension follows the same shape as
//! the Rex extension: pure parsing/model rules, a shared provider handle with
//! a bounded snapshot cache, a provider registered in embedded/service/agent
//! backends, and a service adapter that publishes provider-owned input fields,
//! confirmations and details.

pub mod model;
pub mod provider;
pub mod transport;

pub use model::{
    COMMAND_DESCRIPTION, COMMAND_ID, COMMAND_PREFIX, PROVIDER_ID, Target, WaitingFile,
};
pub use provider::{TaildropHandle, TaildropProvider, TaildropSettings};
pub use transport::{
    BackendSnapshot, NativeBackend, SavedFile, TaildropBackend, UploadMode, UploadOutcome,
};
