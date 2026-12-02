use crate::collect::{
    MAX_VALID_DELTA_WINDOW, MachHostPort, SleepDetector, host_arch, read_sysctl_string,
    read_sysctl_u32,
};
use crate::model::{
    CoreUsage, CpuSnapshot, CpuTopology, PerfLevelInfo, Reading, Sample, UnavailableReason,
};
use mach2::kern_return::KERN_SUCCESS;
use mach2::message::mach_msg_type_number_t;
use mach2::traps::mach_task_self;
use mach2::vm::mach_vm_deallocate;
use mach2::vm_types::{integer_t, mach_vm_address_t, mach_vm_size_t, natural_t};
use std::time::Instant;

// Standard XNU <mach/processor_info.h> / <mach/machine.h> ABI constants
const PROCESSOR_CPU_LOAD_INFO: integer_t = 2;
const CPU_STATE_USER: usize = 0;
const CPU_STATE_SYSTEM: usize = 1;
const CPU_STATE_IDLE: usize = 2;
const CPU_STATE_NICE: usize = 3;
const CPU_STATE_MAX: usize = 4;

extern "C" {
    fn host_processor_info(
        host: mach2::mach_types::host_t,
        flavor: integer_t,
        out_processor_count: *mut natural_t,
        out_processor_info: *mut *mut integer_t,
        out_processor_info_cnt: *mut mach_msg_type_number_t,
    ) -> mach2::kern_return::kern_return_t;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreTicks {
    pub user: u32,
    pub system: u32,
    pub idle: u32,
    pub nice: u32,
}

struct MachBufferGuard {
    ptr: *mut integer_t,
    byte_len: usize,
}

impl Drop for MachBufferGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() && self.byte_len > 0 {
            unsafe {
                let _ = mach_vm_deallocate(
                    mach_task_self(),
                    self.ptr as mach_vm_address_t,
                    self.byte_len as mach_vm_size_t,
                );
            }
        }
    }
}

pub struct MachCpuSampler {
    host_port: Result<MachHostPort, String>,
    topology: CpuTopology,
    sleep_detector: SleepDetector,
    prev: Option<(Instant, Vec<CoreTicks>)>,
}

impl MachCpuSampler {
    pub fn new() -> Self {
        Self {
            host_port: MachHostPort::acquire(),
            topology: read_cpu_topology(),
            sleep_detector: SleepDetector::new(),
            prev: None,
        }
    }

    pub fn sample(&mut self) -> Reading<CpuSnapshot> {
        let host = match &self.host_port {
            Ok(p) => p.raw(),
            Err(err) => {
                return Reading::Unavailable {
                    reason: UnavailableReason::ReadFailed(err.clone()),
                };
            }
        };

        let slept = self.sleep_detector.slept_since_last_check();
        let now = Instant::now();
        let curr = match read_raw_core_ticks(host) {
            Ok(ticks) => ticks,
            Err(err) => {
                self.prev = None;
                return Reading::Unavailable {
                    reason: UnavailableReason::ReadFailed(err),
                };
            }
        };

        if slept {
            self.prev = Some((now, curr));
            return Reading::WarmingUp;
        }

        let Some((prev_at, prev_ticks)) = self.prev.take() else {
            self.prev = Some((now, curr));
            return Reading::WarmingUp;
        };

        let dt = now.saturating_duration_since(prev_at);
        if dt.is_zero() || dt > MAX_VALID_DELTA_WINDOW || prev_ticks.len() != curr.len() {
            self.prev = Some((now, curr));
            return Reading::WarmingUp;
        }

        let Some(computed) = compute_cpu_delta(&prev_ticks, &curr) else {
            self.prev = Some((now, curr));
            return Reading::WarmingUp;
        };

        self.prev = Some((now, curr));
        let load_avg = read_load_avg();

        Reading::Valid(Sample::now(
            CpuSnapshot {
                total_pct: computed.total_pct,
                user_pct: computed.user_pct,
                system_pct: computed.system_pct,
                nice_pct: computed.nice_pct,
                idle_pct: computed.idle_pct,
                load_avg,
                cores: computed.cores,
                topology: self.topology.clone(),
            },
            Some(dt),
            "mach:host_processor_info",
        ))
    }
}

pub struct ComputedCpu {
    pub total_pct: f64,
    pub user_pct: f64,
    pub system_pct: f64,
    pub nice_pct: f64,
    pub idle_pct: f64,
    pub cores: Vec<CoreUsage>,
}

/// Pure function to compute per-core and aggregate CPU usage from adjacent tick snapshots.
/// Returns `None` if core counts differ or any tick counter moved backward (reset).
pub fn compute_cpu_delta(prev: &[CoreTicks], curr: &[CoreTicks]) -> Option<ComputedCpu> {
    if prev.len() != curr.len() || prev.is_empty() {
        return None;
    }

    let mut sum_user: u64 = 0;
    let mut sum_sys: u64 = 0;
    let mut sum_nice: u64 = 0;
    let mut sum_idle: u64 = 0;
    let mut cores = Vec::with_capacity(curr.len());

    for (idx, (p, c)) in prev.iter().zip(curr.iter()).enumerate() {
        // Unsigned wrapping difference handles 32-bit tick rollover; huge negative jump > u32::MAX/2 treated as reset.
        let du = c.user.wrapping_sub(p.user);
        let ds = c.system.wrapping_sub(p.system);
        let dn = c.nice.wrapping_sub(p.nice);
        let di = c.idle.wrapping_sub(p.idle);

        if du > (u32::MAX / 2)
            || ds > (u32::MAX / 2)
            || dn > (u32::MAX / 2)
            || di > (u32::MAX / 2)
        {
            return None;
        }

        let du = du as u64;
        let ds = ds as u64;
        let dn = dn as u64;
        let di = di as u64;
        let total = du + ds + dn + di;

        let (user_pct, system_pct, nice_pct, idle_pct, total_pct) = if total == 0 {
            (0.0, 0.0, 0.0, 100.0, 0.0)
        } else {
            let t = total as f64;
            let u = (du as f64 / t) * 100.0;
            let s = (ds as f64 / t) * 100.0;
            let n = (dn as f64 / t) * 100.0;
            let i = (di as f64 / t) * 100.0;
            (u, s, n, i, ((du + ds + dn) as f64 / t) * 100.0)
        };

        sum_user += du;
        sum_sys += ds;
        sum_nice += dn;
        sum_idle += di;

        cores.push(CoreUsage {
            core_index: idx,
            total_pct,
            user_pct,
            system_pct,
            nice_pct,
            idle_pct,
        });
    }

    let grand_total = sum_user + sum_sys + sum_nice + sum_idle;
    let (user_pct, system_pct, nice_pct, idle_pct, total_pct) = if grand_total == 0 {
        (0.0, 0.0, 0.0, 100.0, 0.0)
    } else {
        let t = grand_total as f64;
        (
            (sum_user as f64 / t) * 100.0,
            (sum_sys as f64 / t) * 100.0,
            (sum_nice as f64 / t) * 100.0,
            (sum_idle as f64 / t) * 100.0,
            ((sum_user + sum_sys + sum_nice) as f64 / t) * 100.0,
        )
    };

    Some(ComputedCpu {
        total_pct,
        user_pct,
        system_pct,
        nice_pct,
        idle_pct,
        cores,
    })
}

fn read_raw_core_ticks(host: mach2::mach_types::host_t) -> Result<Vec<CoreTicks>, String> {
    let mut num_cpus: natural_t = 0;
    let mut info_ptr: *mut integer_t = std::ptr::null_mut();
    let mut info_cnt: mach_msg_type_number_t = 0;

    let kr = unsafe {
        host_processor_info(
            host,
            PROCESSOR_CPU_LOAD_INFO,
            &mut num_cpus,
            &mut info_ptr,
            &mut info_cnt,
        )
    };
    if kr != KERN_SUCCESS {
        return Err(format!("host_processor_info failed with kern_return {kr}"));
    }

    let byte_len = (info_cnt as usize).saturating_mul(std::mem::size_of::<integer_t>());
    let _guard = MachBufferGuard {
        ptr: info_ptr,
        byte_len,
    };

    if info_ptr.is_null() || num_cpus == 0 {
        return Err("host_processor_info returned empty buffer".to_string());
    }

    let stride = CPU_STATE_MAX as usize;
    let needed = (num_cpus as usize).saturating_mul(stride);
    if (info_cnt as usize) < needed {
        return Err(format!(
            "host_processor_info element count {info_cnt} < expected {needed}"
        ));
    }

    let slice = unsafe { std::slice::from_raw_parts(info_ptr, info_cnt as usize) };
    let mut out = Vec::with_capacity(num_cpus as usize);
    for i in 0..(num_cpus as usize) {
        let base = i * stride;
        out.push(CoreTicks {
            user: slice[base + CPU_STATE_USER as usize] as u32,
            system: slice[base + CPU_STATE_SYSTEM as usize] as u32,
            idle: slice[base + CPU_STATE_IDLE as usize] as u32,
            nice: slice[base + CPU_STATE_NICE as usize] as u32,
        });
    }
    Ok(out)
}

fn read_load_avg() -> [f64; 3] {
    let mut loads = [0.0f64; 3];
    let n = unsafe { libc::getloadavg(loads.as_mut_ptr(), 3) };
    if n == 3 { loads } else { [0.0, 0.0, 0.0] }
}

fn read_cpu_topology() -> CpuTopology {
    let brand = read_sysctl_string("machdep.cpu.brand_string")
        .or_else(|| read_sysctl_string("hw.model"))
        .unwrap_or_else(|| "Apple Mac".to_string());
    let physical_cores = read_sysctl_u32("hw.physicalcpu").unwrap_or(0);
    let logical_cores = read_sysctl_u32("hw.logicalcpu").unwrap_or(0);
    let nperf = read_sysctl_u32("hw.nperflevels").unwrap_or(0);

    let mut perf_levels = Vec::new();
    for idx in 0..nperf {
        let name = read_sysctl_string(&format!("hw.perflevel{idx}.name"))
            .unwrap_or_else(|| format!("Level {idx}"));
        let phys = read_sysctl_u32(&format!("hw.perflevel{idx}.physicalcpu")).unwrap_or(0);
        let logi = read_sysctl_u32(&format!("hw.perflevel{idx}.logicalcpu")).unwrap_or(0);
        perf_levels.push(PerfLevelInfo {
            index: idx,
            name,
            physical_cores: phys,
            logical_cores: logi,
        });
    }

    CpuTopology {
        arch: host_arch(),
        brand,
        physical_cores,
        logical_cores,
        perf_levels,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_delta_computes_exact_percentages() {
        let prev = vec![
            CoreTicks {
                user: 100,
                system: 50,
                idle: 850,
                nice: 0,
            },
            CoreTicks {
                user: 200,
                system: 100,
                idle: 700,
                nice: 0,
            },
        ];
        let curr = vec![
            CoreTicks {
                user: 120,
                system: 60,
                idle: 920,
                nice: 0,
            },
            CoreTicks {
                user: 250,
                system: 120,
                idle: 730,
                nice: 0,
            },
        ];
        let out = compute_cpu_delta(&prev, &curr).expect("valid delta");
        assert_eq!(out.cores.len(), 2);
        assert!((out.cores[0].total_pct - 30.0).abs() < 1e-6);
        assert!((out.cores[1].total_pct - 70.0).abs() < 1e-6);
        assert!((out.total_pct - 50.0).abs() < 1e-6);
    }

    #[test]
    fn cpu_delta_handles_u32_rollover_and_rejects_mismatch() {
        let prev = vec![CoreTicks {
            user: u32::MAX - 5,
            system: 10,
            idle: 100,
            nice: 0,
        }];
        let curr = vec![CoreTicks {
            user: 4,
            system: 20,
            idle: 180,
            nice: 0,
        }];
        let out = compute_cpu_delta(&prev, &curr).expect("rollover handled");
        assert!((out.cores[0].total_pct - 20.0).abs() < 1e-6);

        assert!(compute_cpu_delta(&prev, &[]).is_none());
    }
}
