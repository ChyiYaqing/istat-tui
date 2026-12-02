use crate::collect::cf_util::{
    OwnedCF, OwnedIOObject, cf_dict_get_dict, cf_dict_get_i64, cf_dict_get_string,
};
use crate::collect::{SleepDetector, compute_rate};
use crate::model::{
    BlockDeviceStats, DiskSnapshot, Reading, Sample, UnavailableReason, VolumeStats,
};
use core_foundation_sys::base::{CFTypeRef, kCFAllocatorDefault};
use core_foundation_sys::dictionary::CFDictionaryRef;
use io_kit_sys::types::{io_iterator_t, io_registry_entry_t};
use io_kit_sys::{
    IOIteratorNext, IORegistryEntryCreateCFProperties, IORegistryEntryGetChildIterator,
    IORegistryEntryGetName, IORegistryEntryGetParentEntry, IORegistryEntryGetRegistryEntryID,
    IOServiceGetMatchingServices, IOServiceMatching, kIOMasterPortDefault,
};
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char};
use std::time::{Duration, Instant};

const IO_SERVICE_PLANE: &str = "IOService";

#[derive(Debug, Clone)]
struct RawBlockDevice {
    entry_id: u64,
    name: String,
    is_virtual: bool,
    read_bytes: u64,
    write_bytes: u64,
    read_ops: u64,
    write_ops: u64,
}

#[derive(Debug, Clone, Copy)]
struct PrevBlockCounters {
    at: Instant,
    read_bytes: u64,
    write_bytes: u64,
    read_ops: u64,
    write_ops: u64,
}

pub struct IoKitDiskSampler {
    sleep_detector: SleepDetector,
    prev: HashMap<u64, PrevBlockCounters>,
    last_sample_at: Option<Instant>,
    last_volume_refresh: Option<Instant>,
    cached_volumes: Vec<VolumeStats>,
}

impl IoKitDiskSampler {
    pub fn new() -> Self {
        Self {
            sleep_detector: SleepDetector::new(),
            prev: HashMap::new(),
            last_sample_at: None,
            last_volume_refresh: None,
            cached_volumes: Vec::new(),
        }
    }

    pub fn sample(&mut self) -> Reading<DiskSnapshot> {
        if self.sleep_detector.slept_since_last_check() {
            // Clear baseline before I/O read so post-wake failure cannot retain pre-sleep state
            self.prev.clear();
            self.last_sample_at = None;
        }
        let now = Instant::now();
        let raw_devices = match read_raw_block_devices() {
            Ok(d) => d,
            Err(err) => {
                return Reading::Unavailable {
                    reason: UnavailableReason::ReadFailed(err),
                };
            }
        };

        let should_refresh_vols = self
            .last_volume_refresh
            .map(|t| now.saturating_duration_since(t) >= Duration::from_secs(5))
            .unwrap_or(true);
        if should_refresh_vols {
            self.cached_volumes = read_mounted_volumes();
            self.last_volume_refresh = Some(now);
        }

        let window = self.last_sample_at.map(|t| now.saturating_duration_since(t));
        self.last_sample_at = Some(now);

        let mut devices = Vec::with_capacity(raw_devices.len());
        let mut next_prev = HashMap::with_capacity(raw_devices.len());
        let mut total_read_bps: Option<f64> = None;
        let mut total_write_bps: Option<f64> = None;

        for raw in raw_devices {
            let (r_bps, w_bps, r_iops, w_iops) = if let Some(prev) = self.prev.get(&raw.entry_id) {
                let dt = now.saturating_duration_since(prev.at);
                (
                    compute_rate(prev.read_bytes, raw.read_bytes, dt),
                    compute_rate(prev.write_bytes, raw.write_bytes, dt),
                    compute_rate(prev.read_ops, raw.read_ops, dt),
                    compute_rate(prev.write_ops, raw.write_ops, dt),
                )
            } else {
                (None, None, None, None)
            };

            next_prev.insert(
                raw.entry_id,
                PrevBlockCounters {
                    at: now,
                    read_bytes: raw.read_bytes,
                    write_bytes: raw.write_bytes,
                    read_ops: raw.read_ops,
                    write_ops: raw.write_ops,
                },
            );

            // Exclude virtual disk images from physical aggregate I/O to avoid double-counting
            if !raw.is_virtual {
                if let Some(r) = r_bps {
                    *total_read_bps.get_or_insert(0.0) += r;
                }
                if let Some(w) = w_bps {
                    *total_write_bps.get_or_insert(0.0) += w;
                }
            }

            devices.push(BlockDeviceStats {
                entry_id: raw.entry_id,
                name: raw.name,
                is_virtual: raw.is_virtual,
                read_bytes_per_sec: r_bps,
                write_bytes_per_sec: w_bps,
                read_iops: r_iops,
                write_iops: w_iops,
                total_read_bytes: raw.read_bytes,
                total_write_bytes: raw.write_bytes,
            });
        }

        self.prev = next_prev;
        devices.sort_by(|a, b| {
            a.is_virtual
                .cmp(&b.is_virtual)
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.entry_id.cmp(&b.entry_id))
        });

        let valid_window = window.filter(|w| !w.is_zero() && *w <= Duration::from_secs(30));
        Reading::Valid(Sample::now(
            DiskSnapshot {
                total_read_bytes_per_sec: total_read_bps,
                total_write_bytes_per_sec: total_write_bps,
                devices,
                volumes: self.cached_volumes.clone(),
            },
            valid_window,
            "iokit:IOBlockStorageDriver",
        ))
    }
}

fn read_raw_block_devices() -> Result<Vec<RawBlockDevice>, String> {
    let class_name = CString::new("IOBlockStorageDriver").unwrap();
    let matching = unsafe { IOServiceMatching(class_name.as_ptr()) };
    if matching.is_null() {
        return Err("IOServiceMatching(IOBlockStorageDriver) returned null".into());
    }

    let mut iter: io_iterator_t = 0;
    let kr = unsafe { IOServiceGetMatchingServices(kIOMasterPortDefault, matching, &mut iter) };
    if kr != 0 {
        return Err(format!("IOServiceGetMatchingServices failed: {kr}"));
    }
    let Some(iter_guard) = OwnedIOObject::from_raw(iter) else {
        return Ok(Vec::new());
    };

    let mut out = Vec::new();
    let mut fallback_idx = 0usize;

    loop {
        let entry = unsafe { IOIteratorNext(iter_guard.raw()) };
        let Some(entry_guard) = OwnedIOObject::from_raw(entry) else {
            break;
        };

        let mut entry_id: u64 = 0;
        if unsafe { IORegistryEntryGetRegistryEntryID(entry_guard.raw(), &mut entry_id) } != 0 {
            continue;
        }

        let mut props_ref: core_foundation_sys::dictionary::CFMutableDictionaryRef =
            std::ptr::null_mut();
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

        let stats_dict =
            unsafe { cf_dict_get_dict(props_guard.as_ptr() as CFDictionaryRef, "Statistics") };
        let Some(stats) = stats_dict else {
            continue;
        };

        let read_bytes = unsafe { cf_dict_get_i64(stats, "Bytes (Read)") }.unwrap_or(0).max(0) as u64;
        let write_bytes = unsafe { cf_dict_get_i64(stats, "Bytes (Write)") }.unwrap_or(0).max(0) as u64;
        let read_ops = unsafe { cf_dict_get_i64(stats, "Operations (Read)") }.unwrap_or(0).max(0) as u64;
        let write_ops = unsafe { cf_dict_get_i64(stats, "Operations (Write)") }.unwrap_or(0).max(0) as u64;

        let is_virtual = detect_virtual_parent(entry_guard.raw());
        let name = find_child_bsd_name(entry_guard.raw()).unwrap_or_else(|| {
            fallback_idx += 1;
            format!("storage{fallback_idx}")
        });

        out.push(RawBlockDevice {
            entry_id,
            name,
            is_virtual,
            read_bytes,
            write_bytes,
            read_ops,
            write_ops,
        });
    }

    Ok(out)
}

fn detect_virtual_parent(driver: io_registry_entry_t) -> bool {
    let Ok(plane) = CString::new(IO_SERVICE_PLANE) else {
        return false;
    };
    let mut parent: io_registry_entry_t = 0;
    let kr = unsafe { IORegistryEntryGetParentEntry(driver, plane.as_ptr(), &mut parent) };
    if kr != 0 {
        return false;
    }
    let Some(parent_guard) = OwnedIOObject::from_raw(parent) else {
        return false;
    };

    let mut name_buf = [0 as c_char; 128];
    if unsafe { IORegistryEntryGetName(parent_guard.raw(), name_buf.as_mut_ptr()) } == 0 {
        let pname = unsafe { CStr::from_ptr(name_buf.as_ptr()) }
            .to_string_lossy();
        if pname.contains("DiskImage") || pname.contains("Virtual") {
            return true;
        }
    }

    let mut props: core_foundation_sys::dictionary::CFMutableDictionaryRef = std::ptr::null_mut();
    let kr = unsafe {
        IORegistryEntryCreateCFProperties(parent_guard.raw(), &mut props, kCFAllocatorDefault, 0)
    };
    if kr == 0 && !props.is_null() {
        if let Some(props_guard) = unsafe { OwnedCF::from_raw(props as CFTypeRef) } {
            if let Some(proto) = unsafe {
                cf_dict_get_dict(
                    props_guard.as_ptr() as CFDictionaryRef,
                    "Protocol Characteristics",
                )
            } {
                if let Some(interconnect) =
                    unsafe { cf_dict_get_string(proto, "Physical Interconnect") }
                {
                    if interconnect.contains("Virtual") || interconnect.contains("Disk Image") {
                        return true;
                    }
                }
            }
        }
    }

    false
}

fn find_child_bsd_name(driver: io_registry_entry_t) -> Option<String> {
    let plane = CString::new(IO_SERVICE_PLANE).ok()?;
    let mut child_iter: io_iterator_t = 0;
    let kr = unsafe { IORegistryEntryGetChildIterator(driver, plane.as_ptr(), &mut child_iter) };
    if kr != 0 {
        return None;
    }
    let iter_guard = OwnedIOObject::from_raw(child_iter)?;
    loop {
        let child = unsafe { IOIteratorNext(iter_guard.raw()) };
        let Some(child_guard) = OwnedIOObject::from_raw(child) else {
            break;
        };
        let mut props: core_foundation_sys::dictionary::CFMutableDictionaryRef =
            std::ptr::null_mut();
        let kr = unsafe {
            IORegistryEntryCreateCFProperties(child_guard.raw(), &mut props, kCFAllocatorDefault, 0)
        };
        if kr == 0 && !props.is_null() {
            if let Some(props_guard) = unsafe { OwnedCF::from_raw(props as CFTypeRef) } {
                if let Some(bsd) = unsafe {
                    cf_dict_get_string(props_guard.as_ptr() as CFDictionaryRef, "BSD Name")
                } {
                    if !bsd.is_empty() {
                        return Some(bsd);
                    }
                }
            }
        }
        let mut name_buf = [0 as c_char; 128];
        if unsafe { IORegistryEntryGetName(child_guard.raw(), name_buf.as_mut_ptr()) } == 0 {
            let s = unsafe { CStr::from_ptr(name_buf.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

fn read_mounted_volumes() -> Vec<VolumeStats> {
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    if count <= 0 {
        return Vec::new();
    }
    let cap = (count as usize) + 8;
    let mut list: Vec<libc::statfs> = vec![unsafe { std::mem::zeroed() }; cap];
    let buf_size = (cap * std::mem::size_of::<libc::statfs>()) as libc::c_int;
    let actual = unsafe { libc::getfsstat(list.as_mut_ptr(), buf_size, libc::MNT_NOWAIT) };
    if actual <= 0 {
        return Vec::new();
    }
    list.truncate(actual as usize);

    let mut raw_vols = Vec::new();
    for fs in &list {
        let mount = unsafe { CStr::from_ptr(fs.f_mntonname.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        let dev = unsafe { CStr::from_ptr(fs.f_mntfromname.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        let fstype = unsafe { CStr::from_ptr(fs.f_fstypename.as_ptr()) }
            .to_string_lossy()
            .into_owned();

        if should_skip_mount(&mount, &fstype) {
            continue;
        }

        let bsize = fs.f_bsize as u64;
        let total = fs.f_blocks.saturating_mul(bsize);
        if total == 0 {
            continue;
        }
        // Use f_bfree for used space (excludes reserved blocks from used) and f_bavail for non-root available space
        let free_total = fs.f_bfree.saturating_mul(bsize);
        let avail = fs.f_bavail.saturating_mul(bsize);
        let used = total.saturating_sub(free_total);

        raw_vols.push(VolumeStats {
            mount_point: mount,
            device_name: dev,
            fs_type: fstype.clone(),
            total_bytes: total,
            available_bytes: avail,
            used_bytes: used,
            apfs_container_shared: fstype == "apfs",
        });
    }

    deduplicate_apfs_root(raw_vols)
}

fn should_skip_mount(mount: &str, fstype: &str) -> bool {
    if matches!(fstype, "devfs" | "autofs" | "volfs" | "nullfs" | "fdesc") {
        return true;
    }
    if mount.starts_with("/System/Volumes/") && mount != "/System/Volumes/Data" {
        return true;
    }
    if mount.starts_with("/private/var/") || mount.starts_with("/dev") {
        return true;
    }
    false
}

/// Extracts APFS container prefix (e.g. `/dev/disk3` from `/dev/disk3s1s1` or `/dev/disk3s5`).
fn apfs_container_base(dev: &str) -> Option<&str> {
    let rest = dev.strip_prefix("/dev/disk")?;
    let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_len == 0 {
        return None;
    }
    Some(&dev[..("/dev/disk".len() + digits_len)])
}

/// On macOS Catalina+, `/` (sealed system snapshot) and `/System/Volumes/Data` share the same APFS container.
/// Merge only when both are APFS and verified to belong to the same `/dev/diskN` container,
/// preserving the Data volume's device identifier alongside its capacity metrics.
fn deduplicate_apfs_root(vols: Vec<VolumeStats>) -> Vec<VolumeStats> {
    let root_vol = vols.iter().find(|v| v.mount_point == "/");
    let data_vol = vols.iter().find(|v| v.mount_point == "/System/Volumes/Data");

    let merge_pair = match (root_vol, data_vol) {
        (Some(r), Some(d))
            if r.fs_type == "apfs"
                && d.fs_type == "apfs"
                && apfs_container_base(&r.device_name).is_some()
                && apfs_container_base(&r.device_name) == apfs_container_base(&d.device_name) =>
        {
            Some(d.clone())
        }
        _ => None,
    };

    let mut out = Vec::new();
    let mut seen_mounts = HashSet::new();

    for mut v in vols {
        if merge_pair.is_some() && v.mount_point == "/System/Volumes/Data" {
            continue;
        }
        if v.mount_point == "/" {
            if let Some(ref dv) = merge_pair {
                v.device_name = dv.device_name.clone();
                v.total_bytes = dv.total_bytes;
                v.available_bytes = dv.available_bytes;
                v.used_bytes = dv.used_bytes;
                v.apfs_container_shared = true;
            }
        }
        if seen_mounts.insert(v.mount_point.clone()) {
            out.push(v);
        }
    }

    out.sort_by(|a, b| {
        let a_root = (a.mount_point == "/") as u8;
        let b_root = (b.mount_point == "/") as u8;
        b_root
            .cmp(&a_root)
            .then_with(|| a.mount_point.cmp(&b.mount_point))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apfs_root_and_data_dedup_checks_same_container() {
        let vols = vec![
            VolumeStats {
                mount_point: "/".into(),
                device_name: "/dev/disk3s1s1".into(),
                fs_type: "apfs".into(),
                total_bytes: 500,
                available_bytes: 200,
                used_bytes: 300,
                apfs_container_shared: true,
            },
            VolumeStats {
                mount_point: "/System/Volumes/Data".into(),
                device_name: "/dev/disk3s5".into(),
                fs_type: "apfs".into(),
                total_bytes: 500,
                available_bytes: 180,
                used_bytes: 310,
                apfs_container_shared: true,
            },
            VolumeStats {
                mount_point: "/Volumes/External".into(),
                device_name: "/dev/disk4s1".into(),
                fs_type: "apfs".into(),
                total_bytes: 1000,
                available_bytes: 600,
                used_bytes: 400,
                apfs_container_shared: true,
            },
        ];
        let dedup = deduplicate_apfs_root(vols);
        assert_eq!(dedup.len(), 2);
        assert_eq!(dedup[0].mount_point, "/");
        assert_eq!(dedup[0].device_name, "/dev/disk3s5");
        assert_eq!(dedup[0].used_bytes, 310);
        assert_eq!(dedup[1].mount_point, "/Volumes/External");
    }

    #[test]
    fn apfs_dedup_does_not_merge_different_containers() {
        let vols = vec![
            VolumeStats {
                mount_point: "/".into(),
                device_name: "/dev/disk1s1".into(),
                fs_type: "apfs".into(),
                total_bytes: 500,
                available_bytes: 200,
                used_bytes: 300,
                apfs_container_shared: true,
            },
            VolumeStats {
                mount_point: "/System/Volumes/Data".into(),
                device_name: "/dev/disk2s5".into(),
                fs_type: "apfs".into(),
                total_bytes: 1000,
                available_bytes: 400,
                used_bytes: 600,
                apfs_container_shared: true,
            },
        ];
        let dedup = deduplicate_apfs_root(vols);
        assert_eq!(dedup.len(), 2);
    }
}
