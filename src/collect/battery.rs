use crate::collect::cf_util::{
    OwnedCF, OwnedIOObject, cf_dict_get_bool, cf_dict_get_dict, cf_dict_get_i64, cf_dict_get_string,
    cf_string_to_rust,
};
use crate::model::{PowerSnapshot, PowerSourceKind, Reading, Sample, UnavailableReason};
use core_foundation_sys::array::{CFArrayGetCount, CFArrayGetValueAtIndex, CFArrayRef};
use core_foundation_sys::base::{CFTypeRef, kCFAllocatorDefault};
use core_foundation_sys::dictionary::CFDictionaryRef;
use core_foundation_sys::string::CFStringRef;
use io_kit_sys::{
    IORegistryEntryCreateCFProperties, IOServiceGetMatchingService, IOServiceMatching,
    kIOMasterPortDefault,
};
use std::ffi::CString;

extern "C" {
    fn IOPSCopyPowerSourcesInfo() -> CFTypeRef;
    fn IOPSCopyPowerSourcesList(blob: CFTypeRef) -> CFArrayRef;
    fn IOPSGetPowerSourceDescription(blob: CFTypeRef, ps: CFTypeRef) -> CFDictionaryRef;
    fn IOPSGetProvidingPowerSourceType(blob: CFTypeRef) -> CFStringRef;
}

pub struct IoKitBatterySampler;

impl IoKitBatterySampler {
    pub fn new() -> Self {
        Self
    }

    pub fn sample(&self) -> Reading<PowerSnapshot> {
        let mut snap = PowerSnapshot {
            has_internal_battery: false,
            power_source: PowerSourceKind::Unknown,
            charge_pct: None,
            is_charging: None,
            is_charged: None,
            time_remaining_mins: None,
            voltage_v: None,
            amperage_a: None,
            battery_net_power_w: None,
            cycle_count: None,
            health_pct: None,
            battery_temp_c: None,
            adapter_rated_watts: None,
            system_input_power_w: None,
            system_load_power_w: None,
            system_input_voltage_v: None,
            system_input_current_a: None,
        };

        let iops_ok = populate_from_iops(&mut snap);
        let smart_ok = populate_from_smart_battery(&mut snap);

        if !iops_ok && !smart_ok {
            return Reading::Unavailable {
                reason: UnavailableReason::ReadFailed(
                    "neither IOPowerSources nor AppleSmartBattery returned data".into(),
                ),
            };
        }

        let source = match (iops_ok, smart_ok) {
            (true, true) => "iokit:AppleSmartBattery+IOPowerSources",
            (true, false) => "iokit:IOPowerSources",
            (false, true) => "iokit:AppleSmartBattery",
            (false, false) => unreachable!(),
        };

        Reading::Valid(Sample::now(snap, None, source))
    }
}

/// Decodes `AppleSmartBattery` raw `Temperature` property.
/// Observed encodings across macOS Intel & Apple Silicon:
/// - Centi-Celsius (0.01 °C), e.g. `3045` -> `30.45 °C`
/// - Centi-Kelvin (0.01 K), e.g. `30315` -> `30.00 °C`
pub fn decode_battery_temperature(raw: i64) -> Option<f64> {
    if (25_000..=38_000).contains(&raw) {
        Some((raw as f64 / 100.0) - 273.15)
    } else if (-2_000..=10_000).contains(&raw) {
        Some(raw as f64 / 100.0)
    } else {
        None
    }
}

fn populate_from_iops(snap: &mut PowerSnapshot) -> bool {
    let Some(blob) = (unsafe { OwnedCF::from_raw(IOPSCopyPowerSourcesInfo()) }) else {
        return false;
    };

    let mut got_any = false;
    unsafe {
        let providing = IOPSGetProvidingPowerSourceType(blob.as_ptr());
        if let Some(s) = cf_string_to_rust(providing) {
            let parsed = match s.as_str() {
                "AC Power" => PowerSourceKind::AcPower,
                "Battery Power" => PowerSourceKind::Battery,
                "UPS Power" => PowerSourceKind::Ups,
                _ => PowerSourceKind::Unknown,
            };
            if parsed != PowerSourceKind::Unknown {
                snap.power_source = parsed;
                got_any = true;
            }
        }

        let Some(list) = OwnedCF::from_raw(IOPSCopyPowerSourcesList(blob.as_ptr()) as CFTypeRef)
        else {
            return got_any;
        };
        let count = CFArrayGetCount(list.as_ptr() as CFArrayRef);
        for i in 0..count {
            let ps = CFArrayGetValueAtIndex(list.as_ptr() as CFArrayRef, i) as CFTypeRef;
            let desc = IOPSGetPowerSourceDescription(blob.as_ptr(), ps);
            if desc.is_null() {
                continue;
            }
            let ps_type = cf_dict_get_string(desc, "Type").unwrap_or_default();
            if ps_type == "InternalBattery" {
                got_any = true;
                snap.has_internal_battery = true;
                if let (Some(curr), Some(max)) = (
                    cf_dict_get_i64(desc, "Current Capacity"),
                    cf_dict_get_i64(desc, "Max Capacity"),
                ) {
                    if max > 0 {
                        snap.charge_pct =
                            Some(((curr as f64 / max as f64) * 100.0).clamp(0.0, 100.0));
                    }
                }
                snap.is_charging = cf_dict_get_bool(desc, "Is Charging");
                snap.is_charged = cf_dict_get_bool(desc, "Is Charged");

                let time_to_empty = cf_dict_get_i64(desc, "Time to Empty").filter(|&v| v > 0);
                let time_to_full = cf_dict_get_i64(desc, "Time to Full Charge").filter(|&v| v > 0);
                snap.time_remaining_mins = if snap.is_charging == Some(true) {
                    time_to_full
                } else {
                    time_to_empty
                };
                break;
            }
        }
    }
    got_any
}

fn populate_from_smart_battery(snap: &mut PowerSnapshot) -> bool {
    let class_name = CString::new("AppleSmartBattery").unwrap();
    let matching = unsafe { IOServiceMatching(class_name.as_ptr()) };
    if matching.is_null() {
        return false;
    }

    let service = unsafe { IOServiceGetMatchingService(kIOMasterPortDefault, matching) };
    let Some(service_guard) = OwnedIOObject::from_raw(service) else {
        return false;
    };

    let mut props_ref: core_foundation_sys::dictionary::CFMutableDictionaryRef =
        std::ptr::null_mut();
    let kr = unsafe {
        IORegistryEntryCreateCFProperties(service_guard.raw(), &mut props_ref, kCFAllocatorDefault, 0)
    };
    if kr != 0 || props_ref.is_null() {
        return false;
    }
    let Some(props_guard) = (unsafe { OwnedCF::from_raw(props_ref as CFTypeRef) }) else {
        return false;
    };
    let dict = props_guard.as_ptr() as CFDictionaryRef;
    let mut got_any = false;

    unsafe {
        if let Some(installed) = cf_dict_get_bool(dict, "BatteryInstalled") {
            got_any = true;
            if installed {
                snap.has_internal_battery = true;
            }
        }
        if let Some(ext) = cf_dict_get_bool(dict, "ExternalConnected") {
            got_any = true;
            if snap.power_source == PowerSourceKind::Unknown {
                snap.power_source = if ext {
                    PowerSourceKind::AcPower
                } else {
                    PowerSourceKind::Battery
                };
            }
        }
        if let Some(mv) = cf_dict_get_i64(dict, "Voltage").filter(|&v| v > 0) {
            got_any = true;
            snap.voltage_v = Some(mv as f64 / 1000.0);
        }
        let ma = cf_dict_get_i64(dict, "InstantAmperage")
            .filter(|&v| (-30_000..=30_000).contains(&v))
            .or_else(|| {
                cf_dict_get_i64(dict, "Amperage").filter(|&v| (-30_000..=30_000).contains(&v))
            });
        if let Some(ma) = ma {
            got_any = true;
            let amps = ma as f64 / 1000.0;
            snap.amperage_a = Some(amps);
            if let Some(v) = snap.voltage_v {
                snap.battery_net_power_w = Some(v * amps);
            }
        }
        if let Some(cycles) = cf_dict_get_i64(dict, "CycleCount").and_then(|v| u32::try_from(v).ok())
        {
            got_any = true;
            snap.cycle_count = Some(cycles);
        }
        let batt_data = cf_dict_get_dict(dict, "BatteryData");
        // Validate each candidate individually so an invalid top-level value never shadows a valid nested field
        let design = cf_dict_get_i64(dict, "DesignCapacity")
            .filter(|&v| v > 100)
            .or_else(|| {
                batt_data.and_then(|bd| cf_dict_get_i64(bd, "DesignCapacity").filter(|&v| v > 100))
            });
        let raw_max = cf_dict_get_i64(dict, "AppleRawMaxCapacity")
            .filter(|&v| v > 100)
            .or_else(|| {
                batt_data
                    .and_then(|bd| cf_dict_get_i64(bd, "AppleRawMaxCapacity").filter(|&v| v > 100))
            })
            .or_else(|| {
                batt_data
                    .and_then(|bd| cf_dict_get_i64(bd, "FullChargeCapacity").filter(|&v| v > 100))
            })
            .or_else(|| cf_dict_get_i64(dict, "MaxCapacity").filter(|&v| v > 100));
        if let (Some(max_mah), Some(design_mah)) = (raw_max, design) {
            got_any = true;
            snap.health_pct = Some((max_mah as f64 / design_mah as f64) * 100.0);
        }
        if let Some(raw_temp) = cf_dict_get_i64(dict, "Temperature") {
            if let Some(c) = decode_battery_temperature(raw_temp) {
                got_any = true;
                snap.battery_temp_c = Some(c);
            }
        }
        if let Some(adapter) = cf_dict_get_dict(dict, "AdapterDetails") {
            if let Some(watts) = cf_dict_get_i64(adapter, "Watts").filter(|&w| w > 0) {
                got_any = true;
                snap.adapter_rated_watts = Some(watts as f64);
            }
        }
        if let Some(telem) = cf_dict_get_dict(dict, "PowerTelemetryData") {
            // Units in AppleSmartBattery PowerTelemetryData: mW, mV, mA
            if let Some(mw) = cf_dict_get_i64(telem, "SystemPowerIn").filter(|&v| (0..=500_000).contains(&v)) {
                got_any = true;
                snap.system_input_power_w = Some(mw as f64 / 1000.0);
            }
            if let Some(mw) = cf_dict_get_i64(telem, "SystemLoad").filter(|&v| (0..=500_000).contains(&v)) {
                got_any = true;
                snap.system_load_power_w = Some(mw as f64 / 1000.0);
            }
            if let Some(mv) = cf_dict_get_i64(telem, "SystemVoltageIn").filter(|&v| (0..=100_000).contains(&v)) {
                got_any = true;
                snap.system_input_voltage_v = Some(mv as f64 / 1000.0);
            }
            if let Some(ma) = cf_dict_get_i64(telem, "SystemCurrentIn").filter(|&v| (0..=50_000).contains(&v)) {
                got_any = true;
                snap.system_input_current_a = Some(ma as f64 / 1000.0);
            }
        }
        if snap.charge_pct.is_none() {
            let raw_curr = cf_dict_get_i64(dict, "AppleRawCurrentCapacity")
                .filter(|&v| v >= 0)
                .or_else(|| {
                    batt_data
                        .and_then(|bd| cf_dict_get_i64(bd, "AppleRawCurrentCapacity").filter(|&v| v >= 0))
                });
            if let (Some(curr), Some(max)) = (raw_curr, raw_max) {
                if max > 0 {
                    got_any = true;
                    snap.charge_pct =
                        Some(((curr as f64 / max as f64) * 100.0).clamp(0.0, 100.0));
                }
            }
        }
    }

    got_any
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_temperature_decodes_both_centi_celsius_and_centi_kelvin() {
        // Real Intel MBP reading observed: 3045 -> 30.45 C
        assert_eq!(decode_battery_temperature(3045), Some(30.45));
        // Centi-Kelvin encoding: 30315 -> 30.00 C
        let ck = decode_battery_temperature(30315).unwrap();
        assert!((ck - 30.0).abs() < 1e-6);
        assert_eq!(decode_battery_temperature(999_999), None);
    }
}
