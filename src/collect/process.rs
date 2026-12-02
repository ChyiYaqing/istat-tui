use crate::collect::{MAX_VALID_DELTA_WINDOW, SleepDetector, ticks_to_ns};
use crate::model::{ProcessInfo, ProcessSnapshot, Reading, Sample, UnavailableReason};
use mach2::mach_time::{mach_timebase_info, mach_timebase_info_data_t};
use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ProcKey {
    pid: i32,
    start_sec: u64,
    start_usec: u64,
}

#[derive(Debug, Clone, Copy)]
struct PrevProcCpu {
    at: Instant,
    total_cpu_ns: u64,
}

pub struct LibprocProcessSampler {
    sleep_detector: SleepDetector,
    pid_buf: Vec<i32>,
    prev: HashMap<ProcKey, PrevProcCpu>,
    timebase_numer: u64,
    timebase_denom: u64,
}

impl LibprocProcessSampler {
    pub fn new() -> Self {
        let mut info = mach_timebase_info_data_t { numer: 1, denom: 1 };
        unsafe {
            let _ = mach_timebase_info(&mut info);
        }
        Self {
            sleep_detector: SleepDetector::new(),
            pid_buf: Vec::with_capacity(1024),
            prev: HashMap::new(),
            timebase_numer: (info.numer as u64).max(1),
            timebase_denom: (info.denom as u64).max(1),
        }
    }

    pub fn clear_baseline(&mut self) {
        self.prev.clear();
    }

    pub fn sample(&mut self) -> Reading<ProcessSnapshot> {
        self.sample_with_cancel(|| false)
            .unwrap_or(Reading::WarmingUp)
    }

    /// Scans processes, checking `is_cancelled` periodically so leaving the Processes tab aborts immediately.
    /// Returns `None` if cancelled mid-scan.
    pub fn sample_with_cancel<F>(&mut self, is_cancelled: F) -> Option<Reading<ProcessSnapshot>>
    where
        F: Fn() -> bool,
    {
        if is_cancelled() {
            return None;
        }

        if self.sleep_detector.slept_since_last_check() {
            self.prev.clear();
        }

        let pid_count = match self.list_all_pids() {
            Ok(n) => n,
            Err(err) => {
                return Some(Reading::Unavailable {
                    reason: UnavailableReason::ReadFailed(err),
                });
            }
        };

        let mut processes = Vec::with_capacity(pid_count);
        let mut next_prev = HashMap::with_capacity(pid_count);

        for idx in 0..pid_count {
            if idx % 32 == 0 && is_cancelled() {
                return None;
            }
            let pid = self.pid_buf[idx];
            if pid <= 0 {
                continue;
            }
            let mut info: libc::proc_taskallinfo = unsafe { std::mem::zeroed() };
            let ret = unsafe {
                libc::proc_pidinfo(
                    pid,
                    libc::PROC_PIDTASKALLINFO,
                    0,
                    &mut info as *mut libc::proc_taskallinfo as *mut c_void,
                    std::mem::size_of::<libc::proc_taskallinfo>() as libc::c_int,
                )
            };
            if ret != std::mem::size_of::<libc::proc_taskallinfo>() as libc::c_int {
                continue;
            }

            // Record per-PID timestamp right after `proc_pidinfo` returns to eliminate scan-order drift
            let sampled_at = Instant::now();

            let name = extract_proc_name(&info.pbsd);
            let start_sec = info.pbsd.pbi_start_tvsec;
            let start_usec = info.pbsd.pbi_start_tvusec;
            let key = ProcKey {
                pid,
                start_sec,
                start_usec,
            };

            let raw_ticks = info
                .ptinfo
                .pti_total_user
                .saturating_add(info.ptinfo.pti_total_system);
            let total_cpu_ns = ticks_to_ns(raw_ticks, self.timebase_numer, self.timebase_denom);

            let cpu_pct = if let Some(prev) = self.prev.get(&key) {
                let dt = sampled_at.saturating_duration_since(prev.at);
                compute_proc_cpu_pct(
                    prev.total_cpu_ns,
                    total_cpu_ns,
                    dt.as_nanos() as u64,
                    dt <= MAX_VALID_DELTA_WINDOW,
                )
            } else {
                None
            };

            next_prev.insert(
                key,
                PrevProcCpu {
                    at: sampled_at,
                    total_cpu_ns,
                },
            );

            processes.push(ProcessInfo {
                pid,
                ppid: info.pbsd.pbi_ppid as i32,
                name,
                cpu_pct,
                rss_bytes: info.ptinfo.pti_resident_size,
                virtual_bytes: info.ptinfo.pti_virtual_size,
                threads: info.ptinfo.pti_threadnum,
                start_time_sec: start_sec,
            });
        }

        if is_cancelled() {
            return None;
        }

        self.prev = next_prev;

        processes.sort_by(|a, b| {
            b.cpu_pct
                .unwrap_or(-1.0)
                .total_cmp(&a.cpu_pct.unwrap_or(-1.0))
                .then_with(|| b.rss_bytes.cmp(&a.rss_bytes))
        });

        let total_count = processes.len();
        Some(Reading::Valid(Sample::now(
            ProcessSnapshot {
                total_count,
                processes,
            },
            None,
            "libproc:PROC_PIDTASKALLINFO",
        )))
    }

    fn list_all_pids(&mut self) -> Result<usize, String> {
        let estimated = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        if estimated <= 0 {
            return Err("proc_listallpids count query failed".into());
        }

        let mut needed = (estimated as usize) + (estimated as usize / 4) + 64;
        for _ in 0..3 {
            if self.pid_buf.len() < needed {
                self.pid_buf.resize(needed, 0);
            }
            let buf_bytes = (self.pid_buf.len() * std::mem::size_of::<i32>()) as libc::c_int;
            let actual = unsafe {
                libc::proc_listallpids(self.pid_buf.as_mut_ptr() as *mut c_void, buf_bytes)
            };
            // On Darwin libproc, syscall failure maps to 0 as well as negative values
            if actual <= 0 {
                return Err("proc_listallpids read failed".into());
            }
            let count = actual as usize;
            if count < self.pid_buf.len() {
                return Ok(count);
            }
            // Buffer may have been truncated by concurrent process creation; grow and retry
            needed = self.pid_buf.len().saturating_mul(2);
        }

        Err("proc_listallpids buffer remained full after retries (potentially truncated)".into())
    }
}

fn extract_proc_name(pbsd: &libc::proc_bsdinfo) -> String {
    let long_name = unsafe { CStr::from_ptr(pbsd.pbi_name.as_ptr()) }
        .to_string_lossy()
        .trim()
        .to_string();
    if !long_name.is_empty() {
        return long_name;
    }
    unsafe { CStr::from_ptr(pbsd.pbi_comm.as_ptr()) }
        .to_string_lossy()
        .trim()
        .to_string()
}

pub fn compute_proc_cpu_pct(
    prev_cpu_ns: u64,
    curr_cpu_ns: u64,
    wall_dt_ns: u64,
    window_valid: bool,
) -> Option<f64> {
    if !window_valid || wall_dt_ns == 0 || curr_cpu_ns < prev_cpu_ns {
        return None;
    }
    let delta_ns = curr_cpu_ns - prev_cpu_ns;
    Some((delta_ns as f64 / wall_dt_ns as f64) * 100.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_cpu_pct_allows_multithreaded_over_100() {
        let pct = compute_proc_cpu_pct(1_000_000_000, 3_500_000_000, 1_000_000_000, true);
        assert_eq!(pct, Some(250.0));
        assert_eq!(compute_proc_cpu_pct(500, 100, 1_000_000, true), None);
    }
}
