pub mod cpu;
pub mod disk;
pub mod gpu;
pub mod hardware;
pub mod memory;
pub mod network;
pub mod power;
pub mod process;

use serde::Serialize;
use std::collections::VecDeque;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub use cpu::{CoreUsage, CpuSnapshot, CpuTopology, PerfLevelInfo};
pub use disk::{BlockDeviceStats, DiskSnapshot, NvmeSmartHealth, SmartDeviceReport, SmartSnapshot, VolumeStats};
pub use gpu::{GpuDeviceStats, GpuKind, GpuSnapshot};
pub use hardware::{
    BluetoothDeviceBattery, BluetoothSnapshot, CapabilityEntry, CapabilityStatus,
    ClusterPerfReading, FanReading, FanStatus, HardwareSnapshot, PowerDomainReading,
    PowerDomainState, SensorReading, SocTelemetrySnapshot, SpikeReport, ThermalGroup,
};
pub use memory::{MemoryPressure, MemorySnapshot};
pub use network::{InterfaceKind, InterfaceStats, NetworkSnapshot, WifiLinkInfo};
pub use power::{PowerSnapshot, PowerSourceKind};
pub use process::{ProcessInfo, ProcessSnapshot};

#[allow(dead_code)]
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnavailableReason {
    HardwareMissing,
    PermissionDenied,
    Unsupported(String),
    ReadFailed(String),
}

#[derive(Debug, Clone, Serialize)]
pub struct Sample<T> {
    pub value: T,
    #[serde(skip)]
    #[allow(dead_code)]
    pub sampled_at: Instant,
    pub sampled_at_unix_ms: u64,
    pub window_ms: Option<u64>,
    pub source: String,
}

impl<T> Sample<T> {
    pub fn now(value: T, window: Option<Duration>, source: impl Into<String>) -> Self {
        let unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        Self {
            value,
            sampled_at: Instant::now(),
            sampled_at_unix_ms: unix_ms,
            window_ms: window.map(|d| d.as_millis() as u64),
            source: source.into(),
        }
    }
}

#[allow(dead_code)]
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Reading<T> {
    Valid(Sample<T>),
    WarmingUp,
    Unavailable {
        reason: UnavailableReason,
    },
    Stale {
        last_valid: Sample<T>,
        reason: String,
    },
}

impl<T> Reading<T> {
    pub fn value(&self) -> Option<&T> {
        match self {
            Reading::Valid(s) => Some(&s.value),
            Reading::Stale { last_valid, .. } => Some(&last_valid.value),
            Reading::WarmingUp | Reading::Unavailable { .. } => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RingBuffer<T> {
    cap: usize,
    buf: VecDeque<T>,
}

impl<T> RingBuffer<T> {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            buf: VecDeque::with_capacity(cap.max(1)),
        }
    }

    pub fn push(&mut self, item: T) {
        if self.buf.len() == self.cap {
            self.buf.pop_front();
        }
        self.buf.push_back(item);
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.buf.iter()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CoreDomainSnapshot {
    pub cpu: Reading<CpuSnapshot>,
    pub memory: Reading<MemorySnapshot>,
    pub network: Reading<NetworkSnapshot>,
    pub disks: Reading<DiskSnapshot>,
}

impl CoreDomainSnapshot {
    pub fn warming_up() -> Self {
        Self {
            cpu: Reading::WarmingUp,
            memory: Reading::WarmingUp,
            network: Reading::WarmingUp,
            disks: Reading::WarmingUp,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct HardwareDomainSnapshot {
    pub power: Reading<PowerSnapshot>,
    pub gpu: Reading<GpuSnapshot>,
    pub soc: Reading<SocTelemetrySnapshot>,
    pub wifi: Reading<WifiLinkInfo>,
    pub bluetooth: Reading<BluetoothSnapshot>,
    pub hardware: Reading<HardwareSnapshot>,
}

impl HardwareDomainSnapshot {
    pub fn warming_up() -> Self {
        Self {
            power: Reading::WarmingUp,
            gpu: Reading::WarmingUp,
            soc: Reading::WarmingUp,
            wifi: Reading::WarmingUp,
            bluetooth: Reading::WarmingUp,
            hardware: Reading::WarmingUp,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FullSnapshot {
    pub host_arch: String,
    pub os_version: String,
    pub assembled_at_unix_ms: u64,
    pub core: CoreDomainSnapshot,
    pub hardware: HardwareDomainSnapshot,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub processes: Option<Reading<ProcessSnapshot>>,
}
