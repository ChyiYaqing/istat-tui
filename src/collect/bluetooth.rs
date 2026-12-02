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
use std::io::Read;
use std::os::fd::AsRawFd;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const AUDIO_BT_REFRESH_INTERVAL: Duration = Duration::from_secs(30);
const SP_BLUETOOTH_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_SP_STDOUT_BYTES: usize = 2 * 1024 * 1024;

/// Read-only collector for wireless / Bluetooth peripheral battery levels:
/// 1) Native IORegistry HID (`AppleDeviceManagementHIDEventService` / `IOBluetoothHIDDriver`)
///    via per-key `IORegistryEntryCreateCFProperty` allow-list (Magic Mouse/Keyboard/Trackpad).
/// 2) Slow-cadence (30s) Bluetooth audio battery query (`/usr/sbin/system_profiler SPBluetoothDataType -json`)
///    for AirPods / Beats Left/Right/Case levels using non-blocking `poll` bounded by a single
///    2s deadline + cancellation check (never hangs on inherited pipe writers or blocks shutdown).
/// Zero `sudo`, zero Bluetooth radio scanning, never stores MAC addresses or serial numbers.
pub struct IoKitBluetoothSampler {
    cached_audio: Vec<BluetoothDeviceBattery>,
    last_audio_at: Option<Instant>,
}

impl IoKitBluetoothSampler {
    pub fn new() -> Self {
        Self {
            cached_audio: Vec::new(),
            last_audio_at: None,
        }
    }

    pub fn sample(&mut self) -> Reading<BluetoothSnapshot> {
        self.sample_with_cancel(|| false)
    }

    pub fn sample_with_cancel<F>(&mut self, is_cancelled: F) -> Reading<BluetoothSnapshot>
    where
        F: Fn() -> bool,
    {
        let mut devices = Vec::new();
        let mut seen_entry_ids: HashSet<u64> = HashSet::new();

        for class_name in ["AppleDeviceManagementHIDEventService", "IOBluetoothHIDDriver"] {
            scan_hid_class(class_name, &mut devices, &mut seen_entry_ids);
        }

        if !is_cancelled()
            && self
                .last_audio_at
                .is_none_or(|t| t.elapsed() >= AUDIO_BT_REFRESH_INTERVAL)
        {
            if let Some(fresh_audio) = query_bluetooth_audio_batteries(&is_cancelled) {
                self.cached_audio = fresh_audio;
            }
            // Record attempt timestamp regardless so repeated failures don't hot-loop every 9s
            self.last_audio_at = Some(Instant::now());
        }

        merge_bluetooth_devices(&mut devices, &self.cached_audio);
        devices.sort_by(|a, b| a.name.cmp(&b.name));
        Reading::Valid(Sample::now(
            BluetoothSnapshot { devices },
            None,
            "iokit:HID+SPBluetooth",
        ))
    }
}

/// Merges profiler audio battery entries into IORegistry HID entries:
/// - Matches only when normalized name AND `(vendor_id, product_id)` match (so distinct devices
///   sharing a name are preserved).
/// - When matched, enriches the existing entry with any `left_pct`/`right_pct`/`case_pct` or
///   missing `battery_pct` instead of dropping profiler details.
pub fn merge_bluetooth_devices(
    hid_devices: &mut Vec<BluetoothDeviceBattery>,
    audio_devices: &[BluetoothDeviceBattery],
) {
    for audio in audio_devices {
        let audio_name_lower = audio.name.to_ascii_lowercase();
        let matched = hid_devices.iter_mut().find(|h| {
            h.name.to_ascii_lowercase() == audio_name_lower
                && h.vendor_id == audio.vendor_id
                && h.product_id == audio.product_id
        });
        if let Some(existing) = matched {
            if existing.battery_pct.is_none() {
                existing.battery_pct = audio.battery_pct;
            }
            if existing.left_pct.is_none() {
                existing.left_pct = audio.left_pct;
            }
            if existing.right_pct.is_none() {
                existing.right_pct = audio.right_pct;
            }
            if existing.case_pct.is_none() {
                existing.case_pct = audio.case_pct;
            }
        } else {
            hid_devices.push(audio.clone());
        }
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
        battery_pct: Some(pct as u8),
        left_pct: None,
        right_pct: None,
        case_pct: None,
        vendor_id,
        product_id,
    })
}

/// Runs `/usr/sbin/system_profiler SPBluetoothDataType -json` using non-blocking `poll(2)` on stdout
/// under a single shared deadline + cancellation predicate.
/// Returns `None` on spawn error, timeout, cancellation, non-zero exit, or invalid JSON so callers
/// preserve their last valid cache instead of clearing it.
fn query_bluetooth_audio_batteries<F>(is_cancelled: &F) -> Option<Vec<BluetoothDeviceBattery>>
where
    F: Fn() -> bool,
{
    if is_cancelled() {
        return None;
    }

    let mut child = Command::new("/usr/sbin/system_profiler")
        .args(["SPBluetoothDataType", "-json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let mut stdout = match child.stdout.take() {
        Some(s) => s,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
    };

    let fd = stdout.as_raw_fd();
    let nonblock_ok = unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        flags >= 0 && libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) == 0
    };
    if !nonblock_ok {
        let _ = child.kill();
        let reap_until = Instant::now() + Duration::from_millis(100);
        while Instant::now() < reap_until {
            if let Ok(Some(_)) = child.try_wait() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(stdout);
        return None;
    }

    let deadline = Instant::now() + SP_BLUETOOTH_TIMEOUT;
    let mut raw_bytes = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut pipe_eof = false;
    let mut exit_status = None;

    while !pipe_eof || exit_status.is_none() {
        if is_cancelled() || Instant::now() >= deadline {
            let _ = child.kill();
            // Bounded reap (up to 100ms) so shutdown/timeout never hangs indefinitely
            let reap_until = Instant::now() + Duration::from_millis(100);
            while Instant::now() < reap_until {
                if let Ok(Some(_)) = child.try_wait() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            drop(stdout);
            return None;
        }

        if exit_status.is_none() {
            if let Ok(Some(st)) = child.try_wait() {
                exit_status = Some(st);
            }
        }

        if !pipe_eof {
            let rem_ms = deadline
                .saturating_duration_since(Instant::now())
                .as_millis()
                .clamp(1, 40) as libc::c_int;
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let prc = unsafe { libc::poll(&mut pfd, 1, rem_ms) };
            if prc > 0 && (pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
                loop {
                    match stdout.read(&mut chunk) {
                        Ok(0) => {
                            pipe_eof = true;
                            break;
                        }
                        Ok(n) => {
                            if raw_bytes.len().saturating_add(n) > MAX_SP_STDOUT_BYTES {
                                let _ = child.kill();
                                let _ = child.try_wait();
                                drop(stdout);
                                return None;
                            }
                            raw_bytes.extend_from_slice(&chunk[..n]);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => {
                            pipe_eof = true;
                            break;
                        }
                    }
                }
            }
        } else {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    drop(stdout);
    if !exit_status.is_some_and(|s| s.success()) || raw_bytes.is_empty() {
        return None;
    }
    let text = std::str::from_utf8(&raw_bytes).ok()?;
    parse_sp_bluetooth_audio_json(text)
}

fn parse_pct_value(val: &serde_json::Value) -> Option<u8> {
    if let Some(n) = val.as_u64() {
        return (n <= 100).then_some(n as u8);
    }
    let s = val.as_str()?.trim().trim_end_matches('%').trim();
    let n = s.parse::<u16>().ok()?;
    (n <= 100).then_some(n as u8)
}

fn parse_hex_or_dec_u32(val: &serde_json::Value) -> Option<u32> {
    if let Some(n) = val.as_u64() {
        return u32::try_from(n).ok().filter(|&v| v > 0);
    }
    let s = val.as_str()?.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok().filter(|&v| v > 0)
    } else {
        s.parse::<u32>().ok().filter(|&v| v > 0)
    }
}

/// Pure parser for `system_profiler SPBluetoothDataType -json`.
/// Returns `None` on malformed JSON, `Some(devices)` on valid JSON (deduplicated across sections).
/// Extracts ONLY connected Bluetooth devices exposing battery level fields (AirPods L/R/Case, Beats/Headphones Main),
/// completely ignoring `device_address` / MAC addresses and serial numbers.
pub fn parse_sp_bluetooth_audio_json(raw: &str) -> Option<Vec<BluetoothDeviceBattery>> {
    let root = serde_json::from_str::<serde_json::Value>(raw).ok()?;
    let sections = root.get("SPBluetoothDataType")?.as_array()?;

    let mut out = Vec::new();
    let mut seen: HashSet<(String, Option<u32>, Option<u32>)> = HashSet::new();

    for section in sections {
        let Some(connected) = section.get("device_connected").and_then(|v| v.as_array()) else {
            continue;
        };
        for item in connected {
            let Some(obj) = item.as_object() else {
                continue;
            };
            for (raw_name, props) in obj {
                let Some(pmap) = props.as_object() else {
                    continue;
                };
                let main_pct = pmap
                    .get("device_batteryLevelMain")
                    .and_then(parse_pct_value);
                let left_pct = pmap
                    .get("device_batteryLevelLeft")
                    .and_then(parse_pct_value);
                let right_pct = pmap
                    .get("device_batteryLevelRight")
                    .and_then(parse_pct_value);
                let case_pct = pmap
                    .get("device_batteryLevelCase")
                    .and_then(parse_pct_value);

                if main_pct.is_none()
                    && left_pct.is_none()
                    && right_pct.is_none()
                    && case_pct.is_none()
                {
                    continue;
                }

                let name = raw_name.trim().to_string();
                if name.is_empty() {
                    continue;
                }
                let minor_type = pmap
                    .get("device_minorType")
                    .and_then(|v| v.as_str())
                    .map(|s| format!("Bluetooth {s}"))
                    .unwrap_or_else(|| "Bluetooth Audio".into());
                let vendor_id = pmap.get("device_vendorID").and_then(parse_hex_or_dec_u32);
                let product_id = pmap.get("device_productID").and_then(parse_hex_or_dec_u32);

                let key = (name.to_ascii_lowercase(), vendor_id, product_id);
                if !seen.insert(key) {
                    continue;
                }

                out.push(BluetoothDeviceBattery {
                    name,
                    transport: Some(minor_type),
                    battery_pct: main_pct,
                    left_pct,
                    right_pct,
                    case_pct,
                    vendor_id,
                    product_id,
                });
            }
        }
    }
    Some(out)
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
        assert_eq!(dev.battery_pct, Some(83));
        assert_eq!(dev.format_battery_summary(), "83%");
        assert_eq!(dev.vendor_id, Some(76));
        assert_eq!(dev.product_id, Some(617));

        assert!(build_device_entry(Some("Keyboard".into()), None, None, None, None).is_none());
        assert!(build_device_entry(Some("Keyboard".into()), None, Some(-1), None, None).is_none());
        assert!(build_device_entry(Some("Keyboard".into()), None, Some(101), None, None).is_none());
    }

    #[test]
    fn sp_bluetooth_json_parses_airpods_dedups_and_merges_safely() {
        assert!(parse_sp_bluetooth_audio_json("{invalid json").is_none());

        let sample = r#"{
          "SPBluetoothDataType": [{
            "device_connected": [
              {
                "AirPods Pro": {
                  "device_address": "AA:BB:CC:DD:EE:FF",
                  "device_minorType": "Headphones",
                  "device_vendorID": "0x004C",
                  "device_productID": "0x2014",
                  "device_batteryLevelLeft": "95%",
                  "device_batteryLevelRight": "92%",
                  "device_batteryLevelCase": "64%"
                }
              },
              {
                "AirPods Pro": {
                  "device_vendorID": "0x004C",
                  "device_productID": "0x2014",
                  "device_batteryLevelLeft": "95%"
                }
              },
              {
                "Beats Studio": {
                  "device_minorType": "Headphones",
                  "device_batteryLevelMain": "80%"
                }
              }
            ]
          }]
        }"#;

        let devs = parse_sp_bluetooth_audio_json(sample).unwrap();
        assert_eq!(devs.len(), 2);
        assert_eq!(devs[0].format_battery_summary(), "L:95% R:92% Case:64%");
        assert_eq!(devs[1].format_battery_summary(), "80%");

        // Merging must enrich matching VID/PID device and preserve distinct VID/PID device with same name
        let mut hid = vec![
            build_device_entry(Some("AirPods Pro".into()), Some("Bluetooth".into()), Some(93), Some(0x004C), Some(0x2014)).unwrap(),
            build_device_entry(Some("Beats Studio".into()), Some("Bluetooth".into()), Some(50), Some(0x1234), Some(0x5678)).unwrap(),
        ];
        merge_bluetooth_devices(&mut hid, &devs);
        assert_eq!(hid.len(), 3); // AirPods enriched in place; distinct-VID Beats kept alongside profiler Beats
        assert_eq!(hid[0].left_pct, Some(95));
        assert_eq!(hid[0].case_pct, Some(64));
    }
}
