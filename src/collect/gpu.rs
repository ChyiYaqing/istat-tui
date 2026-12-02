use crate::collect::cf_util::{
    OwnedCF, OwnedIOObject, cf_dict_get_data, cf_dict_get_dict, cf_dict_get_i64, cf_dict_get_string,
};
use crate::model::{GpuDeviceStats, GpuKind, GpuSnapshot, Reading, Sample, UnavailableReason};
use core_foundation_sys::base::{CFTypeRef, kCFAllocatorDefault};
use core_foundation_sys::dictionary::{CFDictionaryRef, CFMutableDictionaryRef};
use io_kit_sys::types::{io_iterator_t, io_registry_entry_t};
use io_kit_sys::{
    IOIteratorNext, IORegistryEntryCreateCFProperties, IORegistryEntryGetName,
    IORegistryEntryGetParentEntry, IORegistryEntryGetRegistryEntryID, IOServiceGetMatchingServices,
    IOServiceMatching, kIOMasterPortDefault,
};
use std::ffi::{CStr, CString, c_char};

const IO_SERVICE_PLANE: &str = "IOService";

/// Read-only `IOAccelerator` GPU sampler supporting Apple Silicon AGX, Intel iGPU, and AMD dGPU.
/// Reads IORegistry properties via `IORegistryEntryCreateCFProperties` without calling `IOServiceOpen`.
pub struct IoAcceleratorGpuSampler;

impl IoAcceleratorGpuSampler {
    pub fn new() -> Self {
        Self
    }

    pub fn sample(&self) -> Reading<GpuSnapshot> {
        match read_gpu_devices() {
            Ok(devices) if !devices.is_empty() => Reading::Valid(Sample::now(
                GpuSnapshot { devices },
                None,
                "iokit:IOAccelerator",
            )),
            Ok(_) => Reading::Unavailable {
                reason: UnavailableReason::HardwareMissing,
            },
            Err(err) => Reading::Unavailable {
                reason: UnavailableReason::ReadFailed(err),
            },
        }
    }
}

pub fn read_gpu_devices() -> Result<Vec<GpuDeviceStats>, String> {
    let class_name = CString::new("IOAccelerator").unwrap();
    let matching = unsafe { IOServiceMatching(class_name.as_ptr()) };
    if matching.is_null() {
        return Err("IOServiceMatching(IOAccelerator) returned null".into());
    }

    let mut iter: io_iterator_t = 0;
    let kr = unsafe { IOServiceGetMatchingServices(kIOMasterPortDefault, matching, &mut iter) };
    if kr != 0 {
        return Err(format!("IOServiceGetMatchingServices(IOAccelerator) failed: {kr}"));
    }
    let Some(iter_guard) = OwnedIOObject::from_raw(iter) else {
        return Ok(Vec::new());
    };

    let mut devices = Vec::new();

    loop {
        let entry = unsafe { IOIteratorNext(iter_guard.raw()) };
        let Some(entry_guard) = OwnedIOObject::from_raw(entry) else {
            break;
        };

        let mut entry_id: u64 = 0;
        if unsafe { IORegistryEntryGetRegistryEntryID(entry_guard.raw(), &mut entry_id) } != 0 {
            continue;
        }

        let mut props_ref: CFMutableDictionaryRef = std::ptr::null_mut();
        let kr = unsafe {
            IORegistryEntryCreateCFProperties(
                entry_guard.raw(),
                &mut props_ref,
                kCFAllocatorDefault,
                0,
            )
        };
        if kr != 0 || props_ref.is_null() {
            continue;
        }
        let Some(props_guard) = (unsafe { OwnedCF::from_raw(props_ref as CFTypeRef) }) else {
            continue;
        };
        let dict = props_guard.as_ptr() as CFDictionaryRef;

        let io_class = unsafe { cf_dict_get_string(dict, "IOClass") }
            .or_else(|| registry_entry_name(entry_guard.raw()))
            .unwrap_or_else(|| "IOAccelerator".to_string());

        let (parent_model, parent_vram) = read_parent_pci_info(entry_guard.raw());
        let name = unsafe { cf_dict_get_string(dict, "model") }
            .or(parent_model)
            .unwrap_or_else(|| friendly_gpu_name(&io_class));

        let kind = classify_gpu(&io_class, &name);

        let (vram_total_bytes, mut vram_used_bytes) = if kind == GpuKind::AppleSilicon {
            // Apple Silicon uses unified system memory; never report VRAM
            (None, None)
        } else {
            let vram_mb = unsafe { cf_dict_get_i64(dict, "VRAM,totalMB") }
                .filter(|&v| v > 0)
                .map(|mb| (mb as u64).saturating_mul(1024 * 1024))
                .or(parent_vram);
            (vram_mb, None)
        };

        let mut device_util_pct = None;
        let mut renderer_util_pct = None;
        let mut tiler_util_pct = None;
        let mut shared_mem_in_use_bytes = None;
        let mut shared_mem_alloc_bytes = None;

        if let Some(stats) = unsafe { cf_dict_get_dict(dict, "PerformanceStatistics") } {
            device_util_pct = unsafe { cf_dict_get_i64(stats, "Device Utilization %") }
                .filter(|&v| (0..=100).contains(&v))
                .map(|v| v as f64);
            renderer_util_pct = unsafe { cf_dict_get_i64(stats, "Renderer Utilization %") }
                .filter(|&v| (0..=100).contains(&v))
                .map(|v| v as f64);
            tiler_util_pct = unsafe { cf_dict_get_i64(stats, "Tiler Utilization %") }
                .filter(|&v| (0..=100).contains(&v))
                .map(|v| v as f64);

            if kind == GpuKind::Discrete {
                vram_used_bytes = unsafe {
                    cf_dict_get_i64(stats, "vramUsedBytes")
                        .filter(|&v| v >= 0)
                        .or_else(|| cf_dict_get_i64(stats, "inUseVidMemoryBytes").filter(|&v| v >= 0))
                }
                .map(|v| v as u64);
            }

            shared_mem_in_use_bytes = unsafe {
                cf_dict_get_i64(stats, "In use system memory")
                    .filter(|&v| v >= 0)
                    .or_else(|| cf_dict_get_i64(stats, "inUseSysMemoryBytes").filter(|&v| v >= 0))
            }
            .map(|v| v as u64);

            // Only populate `shared_mem_alloc_bytes` from Apple Silicon's explicit `Alloc system memory`
            // (do not conflate Intel `gartUsedBytes` with allocated shared memory)
            shared_mem_alloc_bytes = unsafe {
                cf_dict_get_i64(stats, "Alloc system memory").filter(|&v| v >= 0)
            }
            .map(|v| v as u64);
        }

        devices.push(GpuDeviceStats {
            entry_id,
            name,
            io_class,
            kind,
            device_util_pct,
            renderer_util_pct,
            tiler_util_pct,
            vram_total_bytes,
            vram_used_bytes,
            shared_mem_in_use_bytes,
            shared_mem_alloc_bytes,
        });
    }

    // Put active / Apple Silicon / Integrated GPUs first in deterministic order
    devices.sort_by(|a, b| {
        let a_has_util = a.device_util_pct.is_some() as u8;
        let b_has_util = b.device_util_pct.is_some() as u8;
        b_has_util
            .cmp(&a_has_util)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.entry_id.cmp(&b.entry_id))
    });

    Ok(devices)
}

fn registry_entry_name(entry: io_registry_entry_t) -> Option<String> {
    let mut name_buf = [0 as c_char; 128];
    if unsafe { IORegistryEntryGetName(entry, name_buf.as_mut_ptr()) } == 0 {
        let s = unsafe { CStr::from_ptr(name_buf.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}

fn read_parent_pci_info(entry: io_registry_entry_t) -> (Option<String>, Option<u64>) {
    let Ok(plane) = CString::new(IO_SERVICE_PLANE) else {
        return (None, None);
    };
    let mut parent: io_registry_entry_t = 0;
    if unsafe { IORegistryEntryGetParentEntry(entry, plane.as_ptr(), &mut parent) } != 0 {
        return (None, None);
    }
    let Some(parent_guard) = OwnedIOObject::from_raw(parent) else {
        return (None, None);
    };
    let mut props: CFMutableDictionaryRef = std::ptr::null_mut();
    if unsafe {
        IORegistryEntryCreateCFProperties(parent_guard.raw(), &mut props, kCFAllocatorDefault, 0)
    } != 0
        || props.is_null()
    {
        return (None, None);
    }
    let Some(props_guard) = (unsafe { OwnedCF::from_raw(props as CFTypeRef) }) else {
        return (None, None);
    };
    let dict = props_guard.as_ptr() as CFDictionaryRef;

    let model = unsafe { cf_dict_get_string(dict, "model") }.or_else(|| {
        unsafe { cf_dict_get_data(dict, "model") }.and_then(|bytes| {
            let nul = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
            let s = String::from_utf8_lossy(&bytes[..nul]).trim().to_string();
            if s.is_empty() { None } else { Some(s) }
        })
    });

    let vram = unsafe { cf_dict_get_i64(dict, "VRAM,totalMB") }
        .filter(|&v| v > 0)
        .map(|mb| (mb as u64).saturating_mul(1024 * 1024))
        .or_else(|| {
            unsafe { cf_dict_get_data(dict, "VRAM,totalsize") }.and_then(|bytes| {
                if bytes.len() == 4 {
                    let v = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as u64;
                    (v > 0).then_some(v)
                } else if bytes.len() >= 8 {
                    let v = u64::from_le_bytes([
                        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6],
                        bytes[7],
                    ]);
                    (v > 0).then_some(v)
                } else {
                    None
                }
            })
        });

    (model, vram)
}

pub fn classify_gpu(io_class: &str, name: &str) -> GpuKind {
    let c = io_class.to_lowercase();
    let n = name.to_lowercase();
    if c.contains("agxaccelerator") || n.starts_with("apple m") {
        GpuKind::AppleSilicon
    } else if c.contains("intel") || n.contains("intel") {
        GpuKind::Integrated
    } else if c.contains("amd")
        || c.contains("radeon")
        || c.contains("nvidia")
        || n.contains("radeon")
        || n.contains("amd")
        || n.contains("nvidia")
    {
        GpuKind::Discrete
    } else {
        GpuKind::Unknown
    }
}

fn friendly_gpu_name(io_class: &str) -> String {
    if io_class.contains("Intel") {
        "Intel Integrated GPU".into()
    } else if io_class.contains("AMDRadeon") {
        "AMD Radeon GPU".into()
    } else {
        io_class.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_classification_covers_apple_intel_and_amd() {
        assert_eq!(classify_gpu("AGXAcceleratorG16G", "Apple M4"), GpuKind::AppleSilicon);
        assert_eq!(classify_gpu("IntelAccelerator", "Intel HD Graphics 630"), GpuKind::Integrated);
        assert_eq!(
            classify_gpu("AMDRadeonX4000_AMDBaffinGraphicsAccelerator", "Radeon Pro 560"),
            GpuKind::Discrete
        );
    }
}
