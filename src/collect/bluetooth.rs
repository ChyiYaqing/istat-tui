use crate::collect::cf_util::{OwnedCF, OwnedIOObject, cf_string_from_str, cf_string_to_rust};
use crate::model::{BluetoothDeviceBattery, BluetoothSnapshot, Reading, Sample};
use core_foundation_sys::base::{CFGetTypeID, CFTypeRef, kCFAllocatorDefault};
use core_foundation_sys::number::{CFNumberGetTypeID, CFNumberGetValue, CFNumberRef, kCFNumberSInt64Type};
use core_foundation_sys::string::{CFStringGetTypeID, CFStringRef};
use io_kit_sys::types::{io_iterator_t, io_service_t};
use io_kit_sys::{
    IOIteratorNext, IORegistryEntryCreateCFProperty, IORegistryEntryGetRegistryEntryID,
    IOServiceGetMatchingServices, IOServiceMatching, kIOMasterPortDefault,
};
use mach2::kern_return::KERN_SUCCESS;
use std::collections::HashSet;
use std::ffi::{CString, c_void};

/// Read-only IORegistry collector for wireless / Bluetooth HID peripheral battery levels
/// (e.g. Magic Mouse, Magic Keyboard, Magic Trackpad, third-party HID devices).
/// Queries only the 5 allow-listed property keys individually (`IORegistryEntryCreateCFProperty`)
/// so MAC addresses and serial numbers never enter process memory.
pub struct IoKitBluetoothSampler;

impl IoKitBluetoothSampler {
    pub fn new() -> Self {
        Self
    }

    pub fn sample(&self) -> Reading<BluetoothSnapshot> {
        let mut devices = Vec::new();
        let mut seen_entry_ids: HashSet<u64> = HashSet::new();

        for class_name in ["AppleDeviceManagementHIDEventService", "IOBluetoothHIDDriver"] {
            scan_hid_class(class_name, &mut devices, &mut seen_entry_ids);
        }

        devices.sort_by(|a, b| a.name.cmp(&b.name));
        Reading::Valid(Sample::now(
            BluetoothSnapshot { devices },
            None,
            "iokit:AppleDeviceManagementHIDEventService",
        ))
    }
}

fn read_entry_i64(svc: io_service_t, key: &str) -> Option<i64> {
    let cf_key = cf_string_from_str(key)?;
    let raw = unsafe {
        IORegistryEntryCreateCFProperty(
            svc,
            cf_key.as_ptr() as CFStringRef,
            kCFAllocatorDefault,
            0,
        )
    };
    let val = unsafe { OwnedCF::from_raw(raw as CFTypeRef) }?;
    unsafe {
        if CFGetTypeID(val.as_ptr()) != CFNumberGetTypeID() {
            return None;
        }
        let mut out: i64 = 0;
        if CFNumberGetValue(
            val.as_ptr() as CFNumberRef,
            kCFNumberSInt64Type,
            &mut out as *mut i64 as *mut c_void,
        ) {
            Some(out)
        } else {
            None
        }
    }
}

fn read_entry_string(svc: io_service_t, key: &str) -> Option<String> {
    let cf_key = cf_string_from_str(key)?;
    let raw = unsafe {
        IORegistryEntryCreateCFProperty(
            svc,
            cf_key.as_ptr() as CFStringRef,
            kCFAllocatorDefault,
            0,
        )
    };
    let val = unsafe { OwnedCF::from_raw(raw as CFTypeRef) }?;
    unsafe {
        if CFGetTypeID(val.as_ptr()) != CFStringGetTypeID() {
            return None;
        }
        cf_string_to_rust(val.as_ptr() as CFStringRef)
    }
}

fn scan_hid_class(
    class_name: &str,
    out: &mut Vec<BluetoothDeviceBattery>,
    seen_entry_ids: &mut HashSet<u64>,
) {
    let Ok(c_name) = CString::new(class_name) else {
        return;
    };
    let matching = unsafe { IOServiceMatching(c_name.as_ptr()) };
    if matching.is_null() {
        return;
    }
    let mut iter: io_iterator_t = 0;
    let kr = unsafe { IOServiceGetMatchingServices(kIOMasterPortDefault, matching, &mut iter) };
    if kr != KERN_SUCCESS {
        return;
    }
    let Some(iter_guard) = OwnedIOObject::from_raw(iter) else {
        return;
    };

    loop {
        let svc: io_service_t = unsafe { IOIteratorNext(iter_guard.raw()) };
        let Some(svc_guard) = OwnedIOObject::from_raw(svc) else {
            break;
        };

        let mut entry_id: u64 = 0;
        if unsafe { IORegistryEntryGetRegistryEntryID(svc_guard.raw(), &mut entry_id) } != 0 {
            continue;
        }
        if !seen_entry_ids.insert(entry_id) {
            continue;
        }

        // Check BatteryPercent first to skip non-battery HID services cheaply
        let Some(raw_pct) = read_entry_i64(svc_guard.raw(), "BatteryPercent") else {
            continue;
        };
        let raw_name = read_entry_string(svc_guard.raw(), "Product");
        let raw_transport = read_entry_string(svc_guard.raw(), "Transport");
        let raw_vid = read_entry_i64(svc_guard.raw(), "VendorID");
        let raw_pid = read_entry_i64(svc_guard.raw(), "ProductID");

        if let Some(dev) = build_device_entry(raw_name, raw_transport, Some(raw_pct), raw_vid, raw_pid) {
            out.push(dev);
        }
    }
}

pub fn build_device_entry(
    product: Option<String>,
    transport: Option<String>,
    battery_pct: Option<i64>,
    vendor_id: Option<i64>,
    product_id: Option<i64>,
) -> Option<BluetoothDeviceBattery> {
    let pct = battery_pct?;
    if !(0..=100).contains(&pct) {
        return None;
    }
    let name = product
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Wireless HID Device".into());
    let transport = transport
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let vendor_id = vendor_id.and_then(|v| u32::try_from(v).ok()).filter(|&v| v > 0);
    let product_id = product_id.and_then(|v| u32::try_from(v).ok()).filter(|&v| v > 0);

    Some(BluetoothDeviceBattery {
        name,
        transport,
        battery_pct: pct as u8,
        vendor_id,
        product_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bluetooth_battery_entry_validates_percentage_and_fields() {
        let dev = build_device_entry(
            Some("  Magic Mouse 2 ".into()),
            Some("Bluetooth".into()),
            Some(83),
            Some(76),
            Some(617),
        )
        .unwrap();
        assert_eq!(dev.name, "Magic Mouse 2");
        assert_eq!(dev.transport.as_deref(), Some("Bluetooth"));
        assert_eq!(dev.battery_pct, 83);
        assert_eq!(dev.vendor_id, Some(76));
        assert_eq!(dev.product_id, Some(617));

        // Reject missing or out-of-range battery percent
        assert!(build_device_entry(Some("Keyboard".into()), None, None, None, None).is_none());
        assert!(build_device_entry(Some("Keyboard".into()), None, Some(-1), None, None).is_none());
        assert!(build_device_entry(Some("Keyboard".into()), None, Some(101), None, None).is_none());
    }
}
