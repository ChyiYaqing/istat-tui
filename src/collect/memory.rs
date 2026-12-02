use crate::collect::{MachHostPort, read_sysctl_i32, read_sysctl_u64};
use crate::model::{MemoryPressure, MemorySnapshot, Reading, Sample, UnavailableReason};
use mach2::kern_return::KERN_SUCCESS;
use mach2::message::mach_msg_type_number_t;
use mach2::vm_statistics::vm_statistics64;
use mach2::vm_types::integer_t;
use std::ffi::{CString, c_void};

// Standard XNU <mach/host_info.h> ABI constants
const HOST_VM_INFO64: integer_t = 4;
const HOST_VM_INFO64_COUNT: mach_msg_type_number_t =
    (std::mem::size_of::<vm_statistics64>() / std::mem::size_of::<integer_t>())
        as mach_msg_type_number_t;

extern "C" {
    fn host_statistics64(
        host_priv: mach2::mach_types::host_t,
        flavor: integer_t,
        host_info_out: *mut integer_t,
        host_info_out_cnt: *mut mach_msg_type_number_t,
    ) -> mach2::kern_return::kern_return_t;
}

pub const USED_MEMORY_FORMULA: &str = "app(internal-purgeable) + wired + compressed";

pub struct MachMemorySampler {
    host_port: Result<MachHostPort, String>,
    page_size: Option<u64>,
    total_bytes: Option<u64>,
}

impl MachMemorySampler {
    pub fn new() -> Self {
        let raw_ps = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let page_size = if raw_ps > 0 { Some(raw_ps as u64) } else { None };
        let total_bytes = read_sysctl_u64("hw.memsize").filter(|&v| v > 0);
        Self {
            host_port: MachHostPort::acquire(),
            page_size,
            total_bytes,
        }
    }

    pub fn sample(&self) -> Reading<MemorySnapshot> {
        let host = match &self.host_port {
            Ok(p) => p.raw(),
            Err(err) => {
                return Reading::Unavailable {
                    reason: UnavailableReason::ReadFailed(err.clone()),
                };
            }
        };
        let Some(page_size) = self.page_size else {
            return Reading::Unavailable {
                reason: UnavailableReason::ReadFailed("sysconf(_SC_PAGESIZE) failed".into()),
            };
        };
        let Some(total_bytes) = self.total_bytes else {
            return Reading::Unavailable {
                reason: UnavailableReason::ReadFailed("sysctl(hw.memsize) failed".into()),
            };
        };

        let mut vm_stat: vm_statistics64 = unsafe { std::mem::zeroed() };
        let mut count: mach_msg_type_number_t = HOST_VM_INFO64_COUNT;

        let kr = unsafe {
            host_statistics64(
                host,
                HOST_VM_INFO64,
                &mut vm_stat as *mut vm_statistics64 as *mut integer_t,
                &mut count,
            )
        };
        if kr != KERN_SUCCESS {
            return Reading::Unavailable {
                reason: UnavailableReason::ReadFailed(format!(
                    "host_statistics64 failed with kern_return {kr}"
                )),
            };
        }
        if count < HOST_VM_INFO64_COUNT {
            return Reading::Unavailable {
                reason: UnavailableReason::ReadFailed(format!(
                    "host_statistics64 short count {count} < {HOST_VM_INFO64_COUNT}"
                )),
            };
        }

        let swap = read_swap_usage();
        let pressure = read_sysctl_i32("kern.memorystatus_vm_pressure_level")
            .map(MemoryPressure::from_level);

        let snap = build_memory_snapshot(
            page_size,
            total_bytes,
            &vm_stat,
            swap.map(|(t, _)| t),
            swap.map(|(_, u)| u),
            pressure,
        );

        Reading::Valid(Sample::now(snap, None, "mach:host_statistics64"))
    }
}

pub fn build_memory_snapshot(
    page_size: u64,
    total_bytes: u64,
    vm: &vm_statistics64,
    swap_total_bytes: Option<u64>,
    swap_used_bytes: Option<u64>,
    pressure: Option<MemoryPressure>,
) -> MemorySnapshot {
    let app_pages = (vm.internal_page_count as u64).saturating_sub(vm.purgeable_count as u64);
    let app_bytes = app_pages.saturating_mul(page_size);
    let wired_bytes = (vm.wire_count as u64).saturating_mul(page_size);
    let compressed_bytes = (vm.compressor_page_count as u64).saturating_mul(page_size);
    let used_bytes = app_bytes
        .saturating_add(wired_bytes)
        .saturating_add(compressed_bytes);

    MemorySnapshot {
        page_size_bytes: page_size,
        total_bytes,
        used_bytes,
        used_formula: USED_MEMORY_FORMULA,
        app_bytes,
        wired_bytes,
        compressed_bytes,
        cached_files_bytes: (vm.external_page_count as u64).saturating_mul(page_size),
        active_bytes: (vm.active_count as u64).saturating_mul(page_size),
        inactive_bytes: (vm.inactive_count as u64).saturating_mul(page_size),
        free_bytes: (vm.free_count as u64).saturating_mul(page_size),
        speculative_bytes: (vm.speculative_count as u64).saturating_mul(page_size),
        purgeable_bytes: (vm.purgeable_count as u64).saturating_mul(page_size),
        swap_total_bytes,
        swap_used_bytes,
        swapins_total: vm.swapins,
        swapouts_total: vm.swapouts,
        pressure,
    }
}

fn read_swap_usage() -> Option<(u64, u64)> {
    let cname = CString::new("vm.swapusage").ok()?;
    let mut usage: libc::xsw_usage = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of::<libc::xsw_usage>();
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            &mut usage as *mut libc::xsw_usage as *mut c_void,
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc == 0 && size == std::mem::size_of::<libc::xsw_usage>() {
        Some((usage.xsu_total, usage.xsu_used))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_formula_is_explicit_and_non_overlapping() {
        let mut vm: vm_statistics64 = unsafe { std::mem::zeroed() };
        vm.internal_page_count = 1000;
        vm.purgeable_count = 100;
        vm.wire_count = 300;
        vm.compressor_page_count = 200;
        vm.external_page_count = 400;
        vm.free_count = 500;
        vm.speculative_count = 50;

        let snap = build_memory_snapshot(
            4096,
            16 * 1024 * 1024,
            &vm,
            Some(1024),
            Some(256),
            Some(MemoryPressure::Normal),
        );
        assert_eq!(snap.app_bytes, 900 * 4096);
        assert_eq!(snap.wired_bytes, 300 * 4096);
        assert_eq!(snap.compressed_bytes, 200 * 4096);
        assert_eq!(snap.used_bytes, 1400 * 4096);
        assert_eq!(snap.cached_files_bytes, 400 * 4096);
        assert_eq!(snap.speculative_bytes, 50 * 4096);
    }
}
