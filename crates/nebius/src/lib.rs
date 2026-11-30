//! Nebius tenant discovery, spot pricing, and instance lifecycle.
//! Adapted from Faultic ee8b8ddc4c95e20b89d850dc7db7aede95fe07a9.

mod adapter;
mod auth;
mod client;
mod diagnostics;
mod error;
mod instances;
mod inventory;
mod lifecycle;
mod market;
mod projects;
mod settings;
mod staging;
mod transport;
mod wire;

pub use auth::{Credentials, id_has_prefix};
pub use client::{Nebius, storage_host};
pub use error::Error;
pub use inventory::WORKER_PLATFORMS;
pub use projects::NebiusProject;
pub use settings::Settings;
