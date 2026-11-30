pub mod bootstrap;
mod signing;
mod staging;

pub use signing::ArtifactStore;
pub use staging::{Staging, StagingConnection, StagingEvent, StagingReporter, staging_channel};

mod nebius_setup;

pub use nebius_setup::{DiscoveredProjects, NebiusSetup, ProjectDiscovery, connect, discover};

use anyhow::Result;
use inferic_provider::{Inventory, Placement, Provider};
use std::sync::Arc;

pub struct Installation {
    pub provider: Arc<dyn Provider>,
    pub artifacts: ArtifactStore,
    pub bucket_project: String,
}

pub const MINIMUM_VRAM_GB: u32 = 80;
pub const BOOT_DISK_GIB: i64 = 256;
pub const CONTEXT_LIMIT: u32 = 65_536;

impl Installation {
    pub async fn inventory(&self) -> Result<Inventory> {
        let mut inventory = self.provider.inventory(MINIMUM_VRAM_GB).await?;
        Placement::rank(&mut inventory.placements);
        Ok(inventory)
    }
}
