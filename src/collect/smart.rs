use crate::collect::cf_util::{
    OwnedCF, OwnedIOObject, cf_dict_get_bool, cf_dict_get_dict, cf_dict_get_string,
};
use crate::model::{NvmeSmartHealth, SmartDeviceReport, SmartSnapshot};
use core_foundation_sys::base::{CFTypeRef, kCFAllocatorDefault};
use core_foundation_sys::dictionary::{CFDictionaryRef, CFMutableDictionaryRef};
use core_foundation_sys::uuid::{CFUUIDBytes, CFUUIDGetConstantUUIDWithBytes, CFUUIDRef};
use io_kit_sys::types::{io_iterator_t, io_registry_entry_t, io_service_t};
use io_kit_sys::{
    IOIteratorNext, IORegistryEntryCreateCFProperties, IORegistryEntryGetName,
    IORegistryEntryGetParentEntry, IORegistryEntryGetRegistryEntryID, IOServiceGetMatchingServices,
    IOServiceMatching, kIOMasterPortDefault,
};
use mach2::kern_return::KERN_SUCCESS;
use std::ffi::{CStr, CString, c_char, c_void};
use std::time::Instant;

// ============================================================================
// Official Apple SDK ABI from <IOKit/storage/nvme/NVMeSMARTLibExternal.h> & <IOKit/IOCFPlugIn.h>
// ============================================================================

const IO_SERVICE_PLANE: &str = "IOService";

#[repr(C)]
struct IUnknownC {
    _reserved: *mut c_void,
    query_interface: Option<
        unsafe extern "C" fn(
            this_ptr: *mut c_void,
            iid: CFUUIDBytes,
            ppv: *mut *mut c_void,
        ) -> i32,
    >,
    add_ref: Option<unsafe extern "C" fn(this_ptr: *mut c_void) -> u32>,
    release: Option<unsafe extern "C" fn(this_ptr: *mut c_void) -> u32>,
}

#[repr(C)]
struct IoNvmeSmartInterface {
    iunknown: IUnknownC,
    version: u16,
    revision: u16,
    smart_read_data:
        Option<unsafe extern "C" fn(interface: *mut c_void, data: *mut [u8; 512]) -> i32>,
}

extern "C" {
    fn IOCreatePlugInInterfaceForService(
        service: io_service_t,
        plugin_type: CFUUIDRef,
        interface_type: CFUUIDRef,
        the_interface: *mut *mut *mut IUnknownC,
        the_score: *mut i32,
    ) -> i32;

    fn IODestroyPlugInInterface(interface: *mut *mut IUnknownC) -> i32;
}

/// `kIONVMeSMARTUserClientTypeID` = AA0FA6F9-C2D6-457F-B10B-59A13253292F
fn uuid_nvme_smart_user_client() -> CFUUIDRef {
    unsafe {
        CFUUIDGetConstantUUIDWithBytes(
            kCFAllocatorDefault,
            0xAA, 0x0F, 0xA6, 0xF9, 0xC2, 0xD6, 0x45, 0x7F,
            0xB1, 0x0B, 0x59, 0xA1, 0x32, 0x53, 0x29, 0x2F,
        )
    }
}

/// `kIOCFPlugInInterfaceID` = C244E858-109C-11D4-91D4-0050E4C6426F
fn uuid_iocf_plugin() -> CFUUIDRef {
    unsafe {
        CFUUIDGetConstantUUIDWithBytes(
            kCFAllocatorDefault,
            0xC2, 0x44, 0xE8, 0x58, 0x10, 0x9C, 0x11, 0xD4,
            0x91, 0xD4, 0x00, 0x50, 0xE4, 0xC6, 0x42, 0x6F,
        )
    }
}

/// `kIONVMeSMARTInterfaceID` = CCD1DB19-FD9A-4DAF-BF95-12454B230AB6
fn uuid_bytes_nvme_smart_interface() -> CFUUIDBytes {
    CFUUIDBytes {
        byte0: 0xCC,
        byte1: 0xD1,
        byte2: 0xDB,
        byte3: 0x19,
        byte4: 0xFD,
        byte5: 0x9A,
        byte6: 0x4D,
        byte7: 0xAF,
        byte8: 0xBF,
        byte9: 0x95,
        byte10: 0x12,
        byte11: 0x45,
        byte12: 0x4B,
        byte13: 0x23,
        byte14: 0x0A,
        byte15: 0xB6,
    }
}

struct OwnedPlugIn(*mut *mut IUnknownC);

impl Drop for OwnedPlugIn {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                // Apple's IODestroyPlugInInterface dereferences *interface to call Stop/Release.
                if !(*self.0).is_null() {
                    let _ = IODestroyPlugInInterface(self.0);
                }
            }
        }
    }
}

struct OwnedNvmeSmart(*mut *mut IoNvmeSmartInterface);

impl Drop for OwnedNvmeSmart {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let vtbl = *self.0;
                if !vtbl.is_null() {
                    if let Some(release_fn) = (*vtbl).iunknown.release {
                        let _ = release_fn(self.0 as *mut c_void);
                    }
                }
            }
        }
    }
}

// ============================================================================
// Pure 512-byte NVMe SMART / Health Information Log parser (NVMe 1.0c+ §5.10.1.2)
// ============================================================================

fn read_u128_le(slice: &[u8]) -> u128 {
    let mut arr = [0u8; 16];
    arr.copy_from_slice(&slice[..16]);
    u128::from_le_bytes(arr)
}

pub fn parse_nvme_smart_log(buf: &[u8; 512]) -> NvmeSmartHealth {
    let critical_warning = buf[0];
    let temp_k = u16::from_le_bytes([buf[1], buf[2]]);
    // NVMe spec §5.10.1.2: Composite Temperature 0 means not reported; non-zero is Kelvin.
    let temperature_c = (temp_k > 0).then(|| temp_k as f64 - 273.15);
    let available_spare_pct = buf[3];
    let available_spare_threshold_pct = buf[4];
    let percentage_used = buf[5];

    // NVMe spec §5.10.1.2: Data Units Read/Written are reported in thousands of 512-byte sectors
    // (rounded up; 0 indicates not reported). Checked multiplication avoids silent saturation.
    let data_units_read = read_u128_le(&buf[32..48]);
    let data_units_written = read_u128_le(&buf[48..64]);
    let data_read_bytes = (data_units_read > 0)
        .then(|| data_units_read.checked_mul(512_000))
        .flatten();
    let data_written_bytes = (data_units_written > 0)
        .then(|| data_units_written.checked_mul(512_000))
        .flatten();
    let power_cycles = read_u128_le(&buf[112..128]);
    let power_on_hours = read_u128_le(&buf[128..144]);
    let unsafe_shutdowns = read_u128_le(&buf[144..160]);
    let media_errors = read_u128_le(&buf[160..176]);
    let error_log_entries = read_u128_le(&buf[176..192]);

    NvmeSmartHealth {
        critical_warning,
        temperature_c,
        available_spare_pct,
        available_spare_threshold_pct,
        percentage_used,
        data_read_bytes,
        data_written_bytes,
        power_cycles,
        power_on_hours,
        unsafe_shutdowns,
        media_errors,
        error_log_entries,
    }
}

/// Probes all non-virtual `IOBlockStorageDevice` entries for NVMe SMART health via `NVMeSMARTLib`.
/// Runs strictly on-demand (explicit user trigger or `--dump-sensors`), never inside hot polling loops.
pub fn query_nvme_smart_all() -> SmartSnapshot {
    let mut reports = Vec::new();

    let Ok(class_name) = CString::new("IOBlockStorageDevice") else {
        return SmartSnapshot { devices: reports };
    };
    let matching = unsafe { IOServiceMatching(class_name.as_ptr()) };
    if matching.is_null() {
        return SmartSnapshot { devices: reports };
    }
    let mut iter: io_iterator_t = 0;
    let kr = unsafe { IOServiceGetMatchingServices(kIOMasterPortDefault, matching, &mut iter) };
    if kr != KERN_SUCCESS {
        return SmartSnapshot { devices: reports };
    }
    let Some(iter_guard) = OwnedIOObject::from_raw(iter) else {
        return SmartSnapshot { devices: reports };
    };

    loop {
        let svc: io_service_t = unsafe { IOIteratorNext(iter_guard.raw()) };
        let Some(svc_guard) = OwnedIOObject::from_raw(svc) else {
            break;
        };

        let start = Instant::now();
        let mut entry_id: u64 = 0;
        if unsafe { IORegistryEntryGetRegistryEntryID(svc_guard.raw(), &mut entry_id) } != 0 {
            continue;
        }

        let dev_name = registry_name(svc_guard.raw()).unwrap_or_else(|| "IOBlockStorageDevice".into());

        let mut props_ref: CFMutableDictionaryRef = std::ptr::null_mut();
        let mut nvme_smart_capable = false;
        let mut interconnect: Option<String> = None;
        let mut model: Option<String> = None;

        if unsafe {
            IORegistryEntryCreateCFProperties(svc_guard.raw(), &mut props_ref, kCFAllocatorDefault, 0)
        } == 0
            && !props_ref.is_null()
        {
            if let Some(props_guard) = unsafe { OwnedCF::from_raw(props_ref as CFTypeRef) } {
                let dict = props_guard.as_ptr() as CFDictionaryRef;
                nvme_smart_capable =
                    unsafe { cf_dict_get_bool(dict, "NVMe SMART Capable") }.unwrap_or(false);
                model = unsafe {
                    cf_dict_get_string(dict, "Model Number")
                        .or_else(|| {
                            cf_dict_get_dict(dict, "Device Characteristics")
                                .and_then(|dc| cf_dict_get_string(dc, "Product Name"))
                        })
                }
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
                if let Some(proto) = unsafe { cf_dict_get_dict(dict, "Protocol Characteristics") } {
                    interconnect = unsafe { cf_dict_get_string(proto, "Physical Interconnect") };
                }
            }
        }

        // Skip virtual disk images (DMG / sparsebundle) from SMART reports
        if dev_name.contains("DiskImage")
            || interconnect
                .as_deref()
                .is_some_and(|s| s.contains("Virtual") || s.contains("Disk Image"))
        {
            continue;
        }

        if model.is_none() {
            model = read_parent_model(svc_guard.raw());
        }

        if !nvme_smart_capable {
            reports.push(SmartDeviceReport {
                entry_id,
                device_name: dev_name,
                model,
                interconnect,
                service_found: true,
                interface_opened: false,
                log_readable: false,
                health: None,
                detail: "NVMe SMART Capable is false/absent (USB bridge or non-NVMe)".into(),
                elapsed_ms: start.elapsed().as_millis() as u64,
            });
            continue;
        }

        let (interface_opened, log_readable, health, detail) =
            read_nvme_smart_via_plugin(svc_guard.raw());

        reports.push(SmartDeviceReport {
            entry_id,
            device_name: dev_name,
            model,
            interconnect,
            service_found: true,
            interface_opened,
            log_readable,
            health,
            detail,
            elapsed_ms: start.elapsed().as_millis() as u64,
        });
    }

    reports.sort_by(|a, b| a.device_name.cmp(&b.device_name).then_with(|| a.entry_id.cmp(&b.entry_id)));
    SmartSnapshot { devices: reports }
}

fn read_nvme_smart_via_plugin(
    service: io_service_t,
) -> (bool, bool, Option<NvmeSmartHealth>, String) {
    let mut plugin_raw: *mut *mut IUnknownC = std::ptr::null_mut();
    let mut score: i32 = 0;

    let kr = unsafe {
        IOCreatePlugInInterfaceForService(
            service,
            uuid_nvme_smart_user_client(),
            uuid_iocf_plugin(),
            &mut plugin_raw,
            &mut score,
        )
    };
    if kr != KERN_SUCCESS || plugin_raw.is_null() {
        return (
            false,
            false,
            None,
            format!("IOCreatePlugInInterfaceForService failed (kr=0x{:x})", kr as u32),
        );
    }
    let vtbl = unsafe { *plugin_raw };
    if vtbl.is_null() {
        return (false, false, None, "IOCFPlugIn vtable is null".into());
    }
    let _plugin_guard = OwnedPlugIn(plugin_raw);
    let Some(query_interface) = (unsafe { (*vtbl).query_interface }) else {
        return (false, false, None, "IOCFPlugIn QueryInterface is null".into());
    };

    let mut smart_raw: *mut c_void = std::ptr::null_mut();
    let hr = unsafe {
        query_interface(
            plugin_raw as *mut c_void,
            uuid_bytes_nvme_smart_interface(),
            &mut smart_raw,
        )
    };
    if hr != 0 || smart_raw.is_null() {
        return (
            false,
            false,
            None,
            format!("QueryInterface(IONVMeSMARTInterface) failed (hr=0x{:x})", hr as u32),
        );
    }

    // Drop smart_guard BEFORE _plugin_guard (reverse declaration order!)
    let smart_ptr = smart_raw as *mut *mut IoNvmeSmartInterface;
    let _smart_guard = OwnedNvmeSmart(smart_ptr);

    let smart_vtbl = unsafe { *smart_ptr };
    if smart_vtbl.is_null() {
        return (true, false, None, "IONVMeSMARTInterface vtable is null".into());
    }
    let Some(smart_read_data) = (unsafe { (*smart_vtbl).smart_read_data }) else {
        return (true, false, None, "IONVMeSMARTInterface SMARTReadData is null".into());
    };

    let mut log_buf = [0u8; 512];
    let kr = unsafe { smart_read_data(smart_ptr as *mut c_void, &mut log_buf) };
    if kr != KERN_SUCCESS {
        return (
            true,
            false,
            None,
            format!("SMARTReadData failed (kr=0x{:x})", kr as u32),
        );
    }

    let health = parse_nvme_smart_log(&log_buf);
    (true, true, Some(health), "NVMeSMARTLib SMARTReadData ok".into())
}

fn registry_name(entry: io_registry_entry_t) -> Option<String> {
    let mut name_buf = [0 as c_char; 128];
    if unsafe { IORegistryEntryGetName(entry, name_buf.as_mut_ptr()) } == 0 {
        let s = unsafe { CStr::from_ptr(name_buf.as_ptr()) }
            .to_string_lossy()
            .trim()
            .to_string();
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}

fn read_parent_model(entry: io_registry_entry_t) -> Option<String> {
    let plane = CString::new(IO_SERVICE_PLANE).ok()?;
    let mut parent: io_registry_entry_t = 0;
    if unsafe { IORegistryEntryGetParentEntry(entry, plane.as_ptr(), &mut parent) } != 0 {
        return None;
    }
    let parent_guard = OwnedIOObject::from_raw(parent)?;
    let mut props: CFMutableDictionaryRef = std::ptr::null_mut();
    if unsafe {
        IORegistryEntryCreateCFProperties(parent_guard.raw(), &mut props, kCFAllocatorDefault, 0)
    } != 0
        || props.is_null()
    {
        return None;
    }
    let props_guard = unsafe { OwnedCF::from_raw(props as CFTypeRef) }?;
    let dict = props_guard.as_ptr() as CFDictionaryRef;
    unsafe { cf_dict_get_string(dict, "Model Number") }
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn nvme_smart_interface_abi_offsets_match_sdk() {
        // IUNKNOWN_C_GUTS = 4 pointers (32B on 64-bit) + version(u16) + revision(u16) + 4B pad = 40B
        assert_eq!(size_of::<IUnknownC>(), 32);
        assert_eq!(offset_of!(IoNvmeSmartInterface, version), 32);
        assert_eq!(offset_of!(IoNvmeSmartInterface, revision), 34);
        assert_eq!(offset_of!(IoNvmeSmartInterface, smart_read_data), 40);
    }

    #[test]
    fn nvme_smart_512b_parser_decodes_standard_fields() {
        let mut buf = [0u8; 512];
        buf[0] = 0x00; // critical_warning
        // 310 K = 36.85 C
        buf[1..3].copy_from_slice(&310u16.to_le_bytes());
        buf[3] = 100; // available_spare
        buf[4] = 10;  // threshold
        buf[5] = 4;   // percentage_used
        // 2000 data units read -> 2000 * 512_000 = 1_024_000_000 bytes
        buf[32..48].copy_from_slice(&2000u128.to_le_bytes());
        buf[48..64].copy_from_slice(&4000u128.to_le_bytes());
        buf[112..128].copy_from_slice(&120u128.to_le_bytes()); // power_cycles
        buf[128..144].copy_from_slice(&850u128.to_le_bytes()); // power_on_hours
        buf[144..160].copy_from_slice(&3u128.to_le_bytes());   // unsafe_shutdowns
        buf[160..176].copy_from_slice(&0u128.to_le_bytes());   // media_errors

        let h = parse_nvme_smart_log(&buf);
        assert_eq!(h.critical_warning, 0);
        assert!((h.temperature_c.unwrap() - 36.85).abs() < 1e-6);
        assert_eq!(h.available_spare_pct, 100);
        assert_eq!(h.available_spare_threshold_pct, 10);
        assert_eq!(h.percentage_used, 4);
        assert_eq!(h.data_read_bytes, Some(1_024_000_000));
        assert_eq!(h.data_written_bytes, Some(2_048_000_000));
        assert_eq!(h.power_cycles, 120);
        assert_eq!(h.power_on_hours, 850);
        assert_eq!(h.unsafe_shutdowns, 3);
        assert_eq!(h.media_errors, 0);

        // Unreported zero counters, overflow, and high-temperature Kelvin fault (>450 K)
        let mut edge = [0u8; 512];
        edge[1..3].copy_from_slice(&500u16.to_le_bytes()); // 226.85 C
        edge[48..64].copy_from_slice(&u128::MAX.to_le_bytes()); // overflow -> None
        let eh = parse_nvme_smart_log(&edge);
        assert!((eh.temperature_c.unwrap() - 226.85).abs() < 1e-6);
        assert_eq!(eh.data_read_bytes, None);
        assert_eq!(eh.data_written_bytes, None);

        let zero_temp = parse_nvme_smart_log(&[0u8; 512]);
        assert_eq!(zero_temp.temperature_c, None);
    }
}
