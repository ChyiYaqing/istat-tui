use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuKind {
    AppleSilicon,
    Integrated,
    Discrete,
    Unknown,
}

impl GpuKind {
    pub fn label(self) -> &'static str {
        match self {
            GpuKind::AppleSilicon => "Apple GPU",
            GpuKind::Integrated => "iGPU",
            GpuKind::Discrete => "dGPU",
            GpuKind::Unknown => "GPU",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct GpuDeviceStats {
    pub entry_id: u64,
    pub name: String,
    pub io_class: String,
    pub kind: GpuKind,
    pub device_util_pct: Option<f64>,
    pub renderer_util_pct: Option<f64>,
    pub tiler_util_pct: Option<f64>,
    /// Dedicated VRAM (Intel/AMD dGPU or reported totalMB). `None` for unified Apple Silicon memory.
    pub vram_total_bytes: Option<u64>,
    pub vram_used_bytes: Option<u64>,
    /// Shared/system memory currently in use by GPU driver.
    pub shared_mem_in_use_bytes: Option<u64>,
    pub shared_mem_alloc_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GpuSnapshot {
    pub devices: Vec<GpuDeviceStats>,
}
