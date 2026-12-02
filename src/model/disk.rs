use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct BlockDeviceStats {
    pub entry_id: u64,
    pub name: String,
    pub is_virtual: bool,
    pub read_bytes_per_sec: Option<f64>,
    pub write_bytes_per_sec: Option<f64>,
    pub read_iops: Option<f64>,
    pub write_iops: Option<f64>,
    pub total_read_bytes: u64,
    pub total_write_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct VolumeStats {
    pub mount_point: String,
    pub device_name: String,
    pub fs_type: String,
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub used_bytes: u64,
    pub apfs_container_shared: bool,
}

impl VolumeStats {
    pub fn used_pct(&self) -> f64 {
        if self.total_bytes == 0 {
            0.0
        } else {
            (self.used_bytes as f64 / self.total_bytes as f64) * 100.0
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct NvmeSmartHealth {
    pub critical_warning: u8,
    pub temperature_c: Option<f64>,
    pub available_spare_pct: u8,
    pub available_spare_threshold_pct: u8,
    pub percentage_used: u8,
    /// Upper-bound bytes read (NVMe spec: `data_units_read * 512_000`, rounded up in 1000x512B units; `None` if 0/unreported or overflow)
    pub data_read_bytes: Option<u128>,
    /// Upper-bound bytes written (NVMe spec: `data_units_written * 512_000`, rounded up in 1000x512B units; `None` if 0/unreported or overflow)
    pub data_written_bytes: Option<u128>,
    pub power_cycles: u128,
    pub power_on_hours: u128,
    pub unsafe_shutdowns: u128,
    pub media_errors: u128,
    pub error_log_entries: u128,
}

#[derive(Debug, Clone, Serialize)]
pub struct SmartDeviceReport {
    pub entry_id: u64,
    pub device_name: String,
    pub model: Option<String>,
    pub interconnect: Option<String>,
    pub service_found: bool,
    pub interface_opened: bool,
    pub log_readable: bool,
    pub health: Option<NvmeSmartHealth>,
    pub detail: String,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SmartSnapshot {
    pub devices: Vec<SmartDeviceReport>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiskSnapshot {
    pub total_read_bytes_per_sec: Option<f64>,
    pub total_write_bytes_per_sec: Option<f64>,
    pub devices: Vec<BlockDeviceStats>,
    pub volumes: Vec<VolumeStats>,
}
