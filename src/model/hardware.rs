use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityStatus {
    Available,
    Degraded,
    Unavailable,
}

#[derive(Debug, Clone, Serialize)]
pub struct CapabilityEntry {
    pub domain: String,
    pub status: CapabilityStatus,
    pub source: String,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ThermalGroup {
    Cpu,
    Gpu,
    Memory,
    Storage,
    Battery,
    System,
    Other,
}

impl ThermalGroup {
    pub fn label(self) -> &'static str {
        match self {
            ThermalGroup::Cpu => "CPU",
            ThermalGroup::Gpu => "GPU",
            ThermalGroup::Memory => "Memory",
            ThermalGroup::Storage => "Storage",
            ThermalGroup::Battery => "Battery",
            ThermalGroup::System => "System",
            ThermalGroup::Other => "Other",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FanStatus {
    Fans { fans: Vec<FanReading> },
    Fanless { verified_by: String },
    Unavailable { reason: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct FanReading {
    pub index: u32,
    pub current_rpm: Option<f64>,
    pub min_rpm: Option<f64>,
    pub max_rpm: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SensorReading {
    pub key: String,
    pub label: String,
    pub group: ThermalGroup,
    pub value: f64,
    pub unit: String,
    pub source: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClusterPerfReading {
    pub name: String,
    pub active_pct: f64,
    pub active_freq_mhz: Option<f64>,
    pub max_freq_mhz: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerDomainState {
    /// Fresh calibrated measurement from the current window
    Valid,
    /// Waiting for boundary calibration on coalesced/coarse energy buckets
    Calibrating,
    /// Holding last calibrated value across a quiet coalesced frame
    Held,
    /// Channel stayed at zero across continuous active duration (>=10s)
    Frozen,
    /// Unit unknown or invalid reading
    Unavailable,
}

#[derive(Debug, Clone, Serialize)]
pub struct PowerDomainReading {
    pub name: String,
    pub watts: Option<f64>,
    pub state: PowerDomainState,
    pub source: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SocTelemetrySnapshot {
    pub clusters: Vec<ClusterPerfReading>,
    pub gpu_active_pct: Option<f64>,
    pub gpu_active_freq_mhz: Option<f64>,
    pub gpu_max_freq_mhz: Option<f64>,
    pub power_domains: Vec<PowerDomainReading>,
    /// Populated ONLY when every discovered power domain has a valid/held wattage (never a partial sum)
    pub total_soc_power_w: Option<f64>,
    pub source: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct BluetoothDeviceBattery {
    pub name: String,
    pub transport: Option<String>,
    /// Single/primary battery percentage (e.g. Magic Mouse, Keyboard, Beats, single pod)
    pub battery_pct: Option<u8>,
    /// AirPods / wireless earbuds Left battery percentage
    pub left_pct: Option<u8>,
    /// AirPods / wireless earbuds Right battery percentage
    pub right_pct: Option<u8>,
    /// AirPods / wireless earbuds Charging Case battery percentage
    pub case_pct: Option<u8>,
    pub vendor_id: Option<u32>,
    pub product_id: Option<u32>,
}

impl BluetoothDeviceBattery {
    pub fn format_battery_summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(l) = self.left_pct {
            parts.push(format!("L:{l}%"));
        }
        if let Some(r) = self.right_pct {
            parts.push(format!("R:{r}%"));
        }
        if let Some(c) = self.case_pct {
            parts.push(format!("Case:{c}%"));
        }
        if parts.is_empty() {
            if let Some(m) = self.battery_pct {
                return format!("{m}%");
            }
            "--".into()
        } else {
            parts.join(" ")
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BluetoothSnapshot {
    pub devices: Vec<BluetoothDeviceBattery>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HardwareSnapshot {
    pub fan_status: FanStatus,
    pub temperatures: Vec<SensorReading>,
    pub power_sensors: Vec<SensorReading>,
    pub capabilities: Vec<CapabilityEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SmcRawProbe {
    pub key: String,
    pub data_type: String,
    pub data_size: u32,
    pub raw_hex: String,
    pub decoded: Option<f64>,
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct IohidProbe {
    pub available: bool,
    pub detail: String,
    pub sensors: Vec<SensorReading>,
}

#[derive(Debug, Clone, Serialize)]
pub struct IoReportDeltaEntry {
    pub group: String,
    pub subgroup: String,
    pub channel: String,
    pub unit: String,
    pub value_summary: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct IoReportProbe {
    pub available: bool,
    pub detail: String,
    pub channels_found: usize,
    pub sample_channels: Vec<String>,
    pub live_deltas: Vec<IoReportDeltaEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SpikeReport {
    pub arch: String,
    pub os_version: String,
    pub smc_available: bool,
    pub smc_detail: String,
    pub smc_elapsed_ms: u64,
    pub smc_probes: Vec<SmcRawProbe>,
    pub iohid: IohidProbe,
    pub ioreport: IoReportProbe,
    pub gpu_devices: Vec<crate::model::gpu::GpuDeviceStats>,
    pub smart_probes: Vec<crate::model::disk::SmartDeviceReport>,
}
