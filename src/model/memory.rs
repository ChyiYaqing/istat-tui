use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryPressure {
    Normal,
    Warning,
    Critical,
    Unknown(i32),
}

impl MemoryPressure {
    pub fn from_level(level: i32) -> Self {
        match level {
            1 => MemoryPressure::Normal,
            2 => MemoryPressure::Warning,
            4 => MemoryPressure::Critical,
            other => MemoryPressure::Unknown(other),
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            MemoryPressure::Normal => "Normal",
            MemoryPressure::Warning => "Warning",
            MemoryPressure::Critical => "Critical",
            MemoryPressure::Unknown(_) => "Unknown",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct MemorySnapshot {
    pub page_size_bytes: u64,
    pub total_bytes: u64,
    /// Formula: app_bytes (internal - purgeable) + wired_bytes + compressed_bytes
    pub used_bytes: u64,
    pub used_formula: &'static str,
    pub app_bytes: u64,
    pub wired_bytes: u64,
    /// Physical RAM currently occupied by the VM compressor (`compressor_page_count`)
    pub compressed_bytes: u64,
    /// Active + inactive file-backed/cached pages (`external_page_count`)
    pub cached_files_bytes: u64,
    pub active_bytes: u64,
    pub inactive_bytes: u64,
    /// Raw free pages (`free_count`, note: includes speculative pages on XNU)
    pub free_bytes: u64,
    pub speculative_bytes: u64,
    pub purgeable_bytes: u64,
    pub swap_total_bytes: Option<u64>,
    pub swap_used_bytes: Option<u64>,
    pub swapins_total: u64,
    pub swapouts_total: u64,
    pub pressure: Option<MemoryPressure>,
}

impl MemorySnapshot {
    pub fn used_pct(&self) -> f64 {
        if self.total_bytes == 0 {
            0.0
        } else {
            (self.used_bytes as f64 / self.total_bytes as f64) * 100.0
        }
    }
}
