pub mod bootstrap;
mod signing;
mod staging;

pub use inferic_nebius::WORKER_PLATFORMS;
pub use signing::ArtifactStore;
pub use staging::{Staging, StagingConnection, StagingEvent, StagingReporter, staging_channel};

mod nebius_setup;

pub use nebius_setup::{
    DiscoveredProjects, NebiusSetup, ProjectDiscovery, connect, discover, placement_provider,
};

use anyhow::Result;
use inferic_provider::{Inventory, Placement, Provider};
use std::sync::Arc;

pub struct Installation {
    pub provider: Arc<dyn Provider>,
    pub artifacts: Arc<ArtifactStore>,
    pub bucket_project: String,
}

pub const MINIMUM_VRAM_GB: u32 = inferic_protocol::WorkerCapacity::MINIMUM_VRAM_GIB;
pub const BOOT_DISK_GIB: i64 = 256;
// Nebius Network SSD reaches its 450 MiB/s bandwidth ceiling at 960 GiB.
pub const STAGING_BOOT_DISK_GIB: i64 = 960;

impl Installation {
    pub async fn inventory(&self) -> Result<Inventory> {
        let mut inventory = self.provider.inventory(MINIMUM_VRAM_GB).await?;
        Placement::rank(&mut inventory.placements);
        Ok(inventory)
    }
}
