pub mod battery;
pub mod bluetooth;
pub mod cf_util;
pub mod cpu;
pub mod disk;
pub mod gpu;
pub mod ioreport;
pub mod memory;
pub mod network;
pub mod process;
pub mod smart;
pub mod spike;
pub mod wifi;

#[cfg(test)]
mod fixture_tests;

use mach2::mach_init::mach_host_self;
use mach2::mach_port::mach_port_deallocate;
use mach2::mach_time::{mach_absolute_time, mach_timebase_info, mach_timebase_info_data_t};
use mach2::mach_types::host_t;
use mach2::port::MACH_PORT_NULL;
use mach2::traps::mach_task_self;
use std::ffi::{CStr, CString, c_void};
use std::time::Duration;

extern "C" {
    fn mach_continuous_time() -> u64;
}

/// Maximum elapsed awake window before treating a delta as invalid.
pub const MAX_VALID_DELTA_WINDOW: Duration = Duration::from_secs(30);

/// Sleep duration threshold (in nanoseconds) between continuous clock and uptime clock
/// that triggers baseline reset across all delta-based samplers.
const SLEEP_DETECT_THRESHOLD_NS: u64 = 1_000_000_000;

/// RAII owner for a Mach host send right returned by `mach_host_self()`.
pub struct MachHostPort(host_t);

impl MachHostPort {
    pub fn acquire() -> Result<Self, String> {
        let port = unsafe { mach_host_self() };
        if port == MACH_PORT_NULL {
            Err("mach_host_self returned MACH_PORT_NULL".into())
        } else {
            Ok(Self(port))
        }
    }

    pub fn raw(&self) -> host_t {
        self.0
    }
}

impl Drop for MachHostPort {
    fn drop(&mut self) {
        if self.0 != MACH_PORT_NULL {
            unsafe {
                let _ = mach_port_deallocate(mach_task_self(), self.0);
            }
        }
    }
}

/// Detects macOS system sleep by comparing `mach_continuous_time()` (advances during sleep)
/// with `mach_absolute_time()` (paused during sleep, same clock backing Rust's `Instant`).
pub struct SleepDetector {
    numer: u64,
    denom: u64,
    last_sleep_offset_ticks: u64,
}

impl SleepDetector {
    pub fn new() -> Self {
        let mut info = mach_timebase_info_data_t { numer: 1, denom: 1 };
        unsafe {
            let _ = mach_timebase_info(&mut info);
        }
        Self {
            numer: (info.numer as u64).max(1),
            denom: (info.denom as u64).max(1),
            last_sleep_offset_ticks: current_sleep_offset_ticks(),
        }
    }

    /// Returns `true` if the host slept since the previous check, updating the stored offset.
    pub fn slept_since_last_check(&mut self) -> bool {
        let curr = current_sleep_offset_ticks();
        let delta_ticks = curr.saturating_sub(self.last_sleep_offset_ticks);
        self.last_sleep_offset_ticks = curr;
        let delta_ns = ticks_to_ns(delta_ticks, self.numer, self.denom);
        delta_ns >= SLEEP_DETECT_THRESHOLD_NS
    }
}

fn current_sleep_offset_ticks() -> u64 {
    unsafe {
        let cont = mach_continuous_time();
        let abs = mach_absolute_time();
        cont.saturating_sub(abs)
    }
}

pub fn ticks_to_ns(ticks: u64, numer: u64, denom: u64) -> u64 {
    if denom == 0 {
        return ticks;
    }
    ((ticks as u128).saturating_mul(numer as u128) / (denom as u128)) as u64
}

/// Pure helper to compute per-second rate from monotonic cumulative counters.
/// Returns `None` on counter wrap/reset, zero/negative dt, or overly large window.
pub fn compute_rate(prev: u64, curr: u64, dt: Duration) -> Option<f64> {
    if curr < prev || dt.is_zero() || dt > MAX_VALID_DELTA_WINDOW {
        return None;
    }
    let dt_secs = dt.as_secs_f64();
    if dt_secs <= 0.0 {
        return None;
    }
    Some((curr - prev) as f64 / dt_secs)
}

pub fn read_sysctl_string(name: &str) -> Option<String> {
    let cname = CString::new(name).ok()?;
    let mut size: libc::size_t = 0;
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size];
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            buf.as_mut_ptr() as *mut c_void,
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    let nul_pos = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    CStr::from_bytes_with_nul(&buf[..=nul_pos.min(buf.len().saturating_sub(1))])
        .ok()
        .map(|s| s.to_string_lossy().trim().to_string())
        .or_else(|| {
            std::str::from_utf8(&buf[..nul_pos])
                .ok()
                .map(|s| s.trim().to_string())
        })
}

pub fn read_sysctl_u64(name: &str) -> Option<u64> {
    let cname = CString::new(name).ok()?;
    let mut val: u64 = 0;
    let mut size = std::mem::size_of::<u64>();
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            &mut val as *mut u64 as *mut c_void,
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc == 0 && size == std::mem::size_of::<u64>() {
        Some(val)
    } else {
        None
    }
}

pub fn read_sysctl_i32(name: &str) -> Option<i32> {
    let cname = CString::new(name).ok()?;
    let mut val: i32 = 0;
    let mut size = std::mem::size_of::<i32>();
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            &mut val as *mut i32 as *mut c_void,
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc == 0 && size == std::mem::size_of::<i32>() {
        Some(val)
    } else {
        None
    }
}

pub fn read_sysctl_u32(name: &str) -> Option<u32> {
    let cname = CString::new(name).ok()?;
    let mut val: u32 = 0;
    let mut size = std::mem::size_of::<u32>();
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            &mut val as *mut u32 as *mut c_void,
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc == 0 && size == std::mem::size_of::<u32>() {
        Some(val)
    } else {
        None
    }
}

pub fn host_arch() -> String {
    std::env::consts::ARCH.to_string()
}

pub fn os_version() -> String {
    let prod = read_sysctl_string("kern.osproductversion").unwrap_or_else(|| "unknown".into());
    let build = read_sysctl_string("kern.osversion").unwrap_or_default();
    if build.is_empty() {
        format!("macOS {prod}")
    } else {
        format!("macOS {prod} ({build})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_handles_normal_reset_and_sleep_gap() {
        assert_eq!(
            compute_rate(100, 300, Duration::from_secs(2)),
            Some(100.0)
        );
        assert_eq!(compute_rate(500, 100, Duration::from_secs(1)), None);
        assert_eq!(compute_rate(100, 200, Duration::ZERO), None);
        assert_eq!(compute_rate(100, 200, Duration::from_secs(60)), None);
    }

    #[test]
    fn apple_silicon_and_intel_timebase_conversion_is_accurate() {
        assert_eq!(ticks_to_ns(24_000_000, 125, 3), 1_000_000_000);
        assert_eq!(ticks_to_ns(1_000_000_000, 1, 1), 1_000_000_000);
    }
}
