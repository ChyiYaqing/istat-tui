use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct ProcessInfo {
    pub pid: i32,
    pub ppid: i32,
    pub name: String,
    /// Single logical CPU = 100.0%, multi-threaded processes may exceed 100%
    pub cpu_pct: Option<f64>,
    pub rss_bytes: u64,
    pub virtual_bytes: u64,
    pub threads: i32,
    pub start_time_sec: u64,
    pub start_time_usec: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProcessSnapshot {
    pub total_count: usize,
    pub processes: Vec<ProcessInfo>,
}
