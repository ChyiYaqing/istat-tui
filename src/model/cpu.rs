use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct PerfLevelInfo {
    pub index: u32,
    pub name: String,
    pub physical_cores: u32,
    pub logical_cores: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct CpuTopology {
    pub arch: String,
    pub brand: String,
    pub physical_cores: u32,
    pub logical_cores: u32,
    pub perf_levels: Vec<PerfLevelInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CoreUsage {
    pub core_index: usize,
    pub total_pct: f64,
    pub user_pct: f64,
    pub system_pct: f64,
    pub nice_pct: f64,
    pub idle_pct: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct CpuSnapshot {
    pub total_pct: f64,
    pub user_pct: f64,
    pub system_pct: f64,
    pub nice_pct: f64,
    pub idle_pct: f64,
    pub load_avg: [f64; 3],
    pub cores: Vec<CoreUsage>,
    pub topology: CpuTopology,
}
