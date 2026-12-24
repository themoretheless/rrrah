//! Unified GPU memory budget shared across RAW atlas, raster textures,
//! model buffers, filmstrip, and the embedded library grid renderer.

use rrrah_core::MemoryBudget;

/// Single optional GPU budget root replacing the four per-subsystem GPU caps.
#[derive(Debug, Clone, Default)]
pub(crate) struct GpuBudgetSet {
    root: Option<MemoryBudget>,
}

impl GpuBudgetSet {
    pub(crate) fn from_mb(gpu_memory_mb: Option<u64>) -> Self {
        Self {
            root: gpu_memory_mb.map(|mb| MemoryBudget::new(mb.saturating_mul(1024 * 1024))),
        }
    }

    pub(crate) fn shared(&self) -> Option<MemoryBudget> {
        self.root.clone()
    }
}
