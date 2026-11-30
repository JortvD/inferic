//! Nebius tenant discovery, spot pricing, and instance lifecycle.
//! Adapted from Faultic ee8b8ddc4c95e20b89d850dc7db7aede95fe07a9.

mod error;
pub mod nebius;
mod settings;

pub use error::Error;
pub use settings::Settings;
