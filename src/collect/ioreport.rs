use crate::collect::cf_util::{
    OwnedCF, OwnedIOObject, cf_dict_get_data, cf_string_from_str, cf_string_to_rust,
};
use crate::collect::{MAX_VALID_DELTA_WINDOW, SleepDetector};
use crate::model::hardware::{IoReportDeltaEntry, IoReportProbe};
use crate::model::{
    ClusterPerfReading, PowerDomainReading, PowerDomainState, Reading, Sample,
    SocTelemetrySnapshot, UnavailableReason,
};
use core_foundation_sys::array::{
    CFArrayGetCount, CFArrayGetTypeID, CFArrayGetValueAtIndex, CFArrayRef,
};
use core_foundation_sys::base::{CFGetTypeID, CFTypeRef, kCFAllocatorDefault};
use core_foundation_sys::dictionary::{
    CFDictionaryGetTypeID, CFDictionaryRef, CFMutableDictionaryRef,
};
use core_foundation_sys::string::{CFStringGetTypeID, CFStringRef};
use io_kit_sys::{
    IORegistryEntryCreateCFProperties, IOServiceGetMatchingService, IOServiceNameMatching,
    kIOMasterPortDefault,
};
use libloading::Library;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::{CString, c_void};
use std::time::{Duration, Instant};

// ============================================================================
// Private libIOReport.dylib symbols loaded dynamically via libloading
// ============================================================================

const K_IOREPORT_FORMAT_SIMPLE: u8 = 1;
const K_IOREPORT_FORMAT_STATE: u8 = 2;

type IOReportCopyChannelsInGroupFn = unsafe extern "C" fn(
    group: CFStringRef,
    subgroup: CFStringRef,
    a: u64,
    b: u64,
    c: u64,
) -> CFMutableDictionaryRef;
/// Returns `IOReportIterationResult` (0 on success, non-zero on error).
type IOReportMergeChannelsFn =
    unsafe extern "C" fn(a: CFMutableDictionaryRef, b: CFDictionaryRef, nil: CFTypeRef) -> i32;
type IOReportCreateSubscriptionFn = unsafe extern "C" fn(
    a: *const c_void,
    desired_channels: CFMutableDictionaryRef,
    subbed_channels: *mut CFMutableDictionaryRef,
    channel_id: u64,
    b: CFTypeRef,
) -> *mut c_void;
type IOReportCreateSamplesFn = unsafe extern "C" fn(
    sub: *mut c_void,
    subbed_channels: CFMutableDictionaryRef,
    a: CFTypeRef,
) -> CFDictionaryRef;
type IOReportCreateSamplesDeltaFn = unsafe extern "C" fn(
    a: CFDictionaryRef,
    b: CFDictionaryRef,
    c: CFTypeRef,
) -> CFDictionaryRef;
type IOReportChannelGetGroupFn = unsafe extern "C" fn(ch: CFDictionaryRef) -> CFStringRef;
type IOReportChannelGetSubGroupFn = unsafe extern "C" fn(ch: CFDictionaryRef) -> CFStringRef;
type IOReportChannelGetChannelNameFn = unsafe extern "C" fn(ch: CFDictionaryRef) -> CFStringRef;
type IOReportChannelGetUnitLabelFn = unsafe extern "C" fn(ch: CFDictionaryRef) -> CFStringRef;
type IOReportChannelGetFormatFn = unsafe extern "C" fn(ch: CFDictionaryRef) -> u8;
type IOReportSimpleGetIntegerValueFn = unsafe extern "C" fn(ch: CFDictionaryRef, idx: i32) -> i64;
type IOReportStateGetCountFn = unsafe extern "C" fn(ch: CFDictionaryRef) -> i32;
type IOReportStateGetNameForIndexFn =
    unsafe extern "C" fn(ch: CFDictionaryRef, idx: i32) -> CFStringRef;
type IOReportStateGetResidencyFn = unsafe extern "C" fn(ch: CFDictionaryRef, idx: i32) -> i64;

struct IoReportLib {
    _lib: Library,
    copy_channels_in_group: IOReportCopyChannelsInGroupFn,
    merge_channels: IOReportMergeChannelsFn,
    create_subscription: IOReportCreateSubscriptionFn,
    create_samples: IOReportCreateSamplesFn,
    create_samples_delta: IOReportCreateSamplesDeltaFn,
    get_group: IOReportChannelGetGroupFn,
    get_subgroup: IOReportChannelGetSubGroupFn,
    get_channel_name: IOReportChannelGetChannelNameFn,
    get_unit_label: IOReportChannelGetUnitLabelFn,
    get_format: IOReportChannelGetFormatFn,
    simple_get_int: IOReportSimpleGetIntegerValueFn,
    state_get_count: IOReportStateGetCountFn,
    state_get_name: IOReportStateGetNameForIndexFn,
    state_get_residency: IOReportStateGetResidencyFn,
}

impl IoReportLib {
    fn load() -> Result<Self, String> {
        unsafe {
            let lib = Library::new("/usr/lib/libIOReport.dylib")
                .map_err(|e| format!("dlopen /usr/lib/libIOReport.dylib failed: {e}"))?;
            let copy_channels_in_group = *lib
                .get::<IOReportCopyChannelsInGroupFn>(b"IOReportCopyChannelsInGroup\0")
                .map_err(|e| format!("missing IOReportCopyChannelsInGroup: {e}"))?;
            let merge_channels = *lib
                .get::<IOReportMergeChannelsFn>(b"IOReportMergeChannels\0")
                .map_err(|e| format!("missing IOReportMergeChannels: {e}"))?;
            let create_subscription = *lib
                .get::<IOReportCreateSubscriptionFn>(b"IOReportCreateSubscription\0")
                .map_err(|e| format!("missing IOReportCreateSubscription: {e}"))?;
            let create_samples = *lib
                .get::<IOReportCreateSamplesFn>(b"IOReportCreateSamples\0")
                .map_err(|e| format!("missing IOReportCreateSamples: {e}"))?;
            let create_samples_delta = *lib
                .get::<IOReportCreateSamplesDeltaFn>(b"IOReportCreateSamplesDelta\0")
                .map_err(|e| format!("missing IOReportCreateSamplesDelta: {e}"))?;
            let get_group = *lib
                .get::<IOReportChannelGetGroupFn>(b"IOReportChannelGetGroup\0")
                .map_err(|e| format!("missing IOReportChannelGetGroup: {e}"))?;
            let get_subgroup = *lib
                .get::<IOReportChannelGetSubGroupFn>(b"IOReportChannelGetSubGroup\0")
                .map_err(|e| format!("missing IOReportChannelGetSubGroup: {e}"))?;
            let get_channel_name = *lib
                .get::<IOReportChannelGetChannelNameFn>(b"IOReportChannelGetChannelName\0")
                .map_err(|e| format!("missing IOReportChannelGetChannelName: {e}"))?;
            let get_unit_label = *lib
                .get::<IOReportChannelGetUnitLabelFn>(b"IOReportChannelGetUnitLabel\0")
                .map_err(|e| format!("missing IOReportChannelGetUnitLabel: {e}"))?;
            let get_format = *lib
                .get::<IOReportChannelGetFormatFn>(b"IOReportChannelGetFormat\0")
                .map_err(|e| format!("missing IOReportChannelGetFormat: {e}"))?;
            let simple_get_int = *lib
                .get::<IOReportSimpleGetIntegerValueFn>(b"IOReportSimpleGetIntegerValue\0")
                .map_err(|e| format!("missing IOReportSimpleGetIntegerValue: {e}"))?;
            let state_get_count = *lib
                .get::<IOReportStateGetCountFn>(b"IOReportStateGetCount\0")
                .map_err(|e| format!("missing IOReportStateGetCount: {e}"))?;
            let state_get_name = *lib
                .get::<IOReportStateGetNameForIndexFn>(b"IOReportStateGetNameForIndex\0")
                .map_err(|e| format!("missing IOReportStateGetNameForIndex: {e}"))?;
            let state_get_residency = *lib
                .get::<IOReportStateGetResidencyFn>(b"IOReportStateGetResidency\0")
                .map_err(|e| format!("missing IOReportStateGetResidency: {e}"))?;

            Ok(Self {
                _lib: lib,
                copy_channels_in_group,
                merge_channels,
                create_subscription,
                create_samples,
                create_samples_delta,
                get_group,
                get_subgroup,
                get_channel_name,
                get_unit_label,
                get_format,
                simple_get_int,
                state_get_count,
                state_get_name,
                state_get_residency,
            })
        }
    }
}

// ============================================================================
// pmgr DVFS Frequency Tables (preserves firmware slot positions; no silent shifting)
// ============================================================================

#[derive(Debug, Default, Clone)]
pub struct DvfsTable {
    /// Active performance-state frequencies in firmware slot order (`None` marks a gap/invalid slot).
    /// Leading zero/idle sentinel slots (such as GPU slot 0 = 0 Hz) are stripped before indexing,
    /// while interior zeros or invalid values remain `None` so subsequent indices never shift.
    pub active_slots: Vec<Option<f64>>,
}

impl DvfsTable {
    pub fn max_mhz(&self) -> Option<f64> {
        self.active_slots
            .iter()
            .filter_map(|v| *v)
            .reduce(f64::max)
    }

    pub fn valid_count(&self) -> usize {
        self.active_slots.iter().filter(|v| v.is_some()).count()
    }
}

#[derive(Debug, Default, Clone)]
pub struct DvfsTables {
    pub ecpu: DvfsTable,
    pub pcpu: DvfsTable,
    pub gpu: DvfsTable,
}

/// Parses 8-byte `(freq: u32 LE, voltage_mv: u32 LE)` DVFS entries from IORegistry `pmgr`,
/// preserving firmware slot positions (interior zeros/invalid entries stay `None` rather than shifting).
/// Automatically normalizes Hz (`>= 100_000_000`) and kHz (`100_000..100_000_000`, e.g. M4 `-sram`) to MHz.
pub fn parse_dvfs_table(bytes: &[u8]) -> DvfsTable {
    let mut raw_slots: Vec<Option<f64>> = Vec::new();
    for chunk in bytes.chunks_exact(8) {
        let raw = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let mhz = if raw == 0 {
            None
        } else if raw >= 100_000_000 {
            let v = raw as f64 / 1_000_000.0;
            (50.0..=10_000.0).contains(&v).then_some(v)
        } else if raw >= 100_000 {
            let v = raw as f64 / 1_000.0;
            (50.0..=10_000.0).contains(&v).then_some(v)
        } else {
            None
        };
        raw_slots.push(mhz);
    }

    // Strip only leading zero/OFF sentinel entries (e.g. GPU slot 0 = 0 Hz) and trailing zeros;
    // keep any interior `None` slots intact so indices never silently shift.
    let first_valid = raw_slots.iter().position(|s| s.is_some());
    let last_valid = raw_slots.iter().rposition(|s| s.is_some());
    let active_slots = match (first_valid, last_valid) {
        (Some(start), Some(end)) => raw_slots[start..=end].to_vec(),
        _ => Vec::new(),
    };

    DvfsTable { active_slots }
}

fn read_pmgr_dvfs_tables() -> DvfsTables {
    let Ok(name) = CString::new("pmgr") else {
        return DvfsTables::default();
    };
    let matching = unsafe { IOServiceNameMatching(name.as_ptr()) };
    if matching.is_null() {
        return DvfsTables::default();
    }
    let service = unsafe { IOServiceGetMatchingService(kIOMasterPortDefault, matching) };
    let Some(svc_guard) = OwnedIOObject::from_raw(service) else {
        return DvfsTables::default();
    };

    let mut props: CFMutableDictionaryRef = std::ptr::null_mut();
    if unsafe {
        IORegistryEntryCreateCFProperties(svc_guard.raw(), &mut props, kCFAllocatorDefault, 0)
    } != 0
        || props.is_null()
    {
        return DvfsTables::default();
    }
    let Some(props_guard) = (unsafe { OwnedCF::from_raw(props as CFTypeRef) }) else {
        return DvfsTables::default();
    };
    let dict = props_guard.as_ptr() as CFDictionaryRef;

    let read_first = |keys: &[&str]| -> DvfsTable {
        for &k in keys {
            if let Some(bytes) = unsafe { cf_dict_get_data(dict, k) } {
                let parsed = parse_dvfs_table(&bytes);
                if parsed.valid_count() > 0 {
                    return parsed;
                }
            }
        }
        DvfsTable::default()
    };

    DvfsTables {
        ecpu: read_first(&["voltage-states1-sram", "voltage-states1"]),
        pcpu: read_first(&["voltage-states5-sram", "voltage-states5"]),
        gpu: read_first(&["voltage-states9-sram", "voltage-states9"]),
    }
}

// ============================================================================
// Pure conversion, state identity mapping & energy helpers (unit-testable)
// ============================================================================

/// Matches only per-core energy channels (e.g. `ECPU0`, `PCPU3`, `EACC0`, `PACC1`),
/// strictly rejecting SRAM, DTL (`PCPUDTL*`), and cluster-level rollups to prevent double-counting.
pub fn is_per_core_energy_channel(name: &str) -> bool {
    for prefix in ["ECPU", "PCPU", "EACC", "PACC"] {
        if let Some(rest) = name.strip_prefix(prefix) {
            if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
                return true;
            }
        }
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnergyGranularity {
    /// Sub-millijoule counters (`nJ`, `uJ`) that update continuously at fine cadence
    Fine,
    /// Coarse counters (`mJ`, `J`) that may flush in multi-second coalesced buckets (e.g. macOS 27)
    Coarse,
}

fn energy_unit_granularity(unit: &str) -> Option<EnergyGranularity> {
    match unit.trim() {
        "nJ" | "uJ" | "µJ" | "μJ" => Some(EnergyGranularity::Fine),
        "mJ" | "J" => Some(EnergyGranularity::Coarse),
        _ => None,
    }
}

/// Converts raw energy delta in reported unit label to Joules.
pub fn energy_delta_to_joules(raw: i64, unit: &str) -> Option<f64> {
    if raw < 0 {
        return None;
    }
    let joules = match unit.trim() {
        "nJ" => raw as f64 * 1e-9,
        "uJ" | "µJ" | "μJ" => raw as f64 * 1e-6,
        "mJ" => raw as f64 * 1e-3,
        "J" => raw as f64,
        _ => return None,
    };
    if joules.is_finite() && joules >= 0.0 {
        Some(joules)
    } else {
        None
    }
}

/// Converts energy delta in reported unit label to Watts over `dt_secs`.
pub fn energy_delta_to_watts(raw: i64, unit: &str, dt_secs: f64) -> Option<f64> {
    if !dt_secs.is_finite() || dt_secs <= 0.0 {
        return None;
    }
    let joules = energy_delta_to_joules(raw, unit)?;
    let watts = joules / dt_secs;
    if watts.is_finite() && watts >= 0.0 && watts < 1000.0 {
        Some(watts)
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StateScheme {
    /// 1-based `P1`, `P2`, ... (used by Apple Silicon GPU `GPUPH` Performance States)
    PState,
    /// 0-based `V0`, `V1`, ... or `V0P7`, `V1P6`, ... (used by Apple Silicon CPU Complex Performance States)
    VState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClassifiedState {
    Idle,
    Active { scheme: StateScheme, zero_based_idx: usize },
    Unknown,
}

fn classify_perf_state_name(name: &str) -> ClassifiedState {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return ClassifiedState::Unknown;
    }
    let upper = trimmed.to_ascii_uppercase();
    if upper == "IDLE"
        || upper == "DOWN"
        || upper == "OFF"
        || upper.ends_with("_IDLE")
        || upper.ends_with("_DOWN")
        || upper.ends_with("_OFF")
    {
        return ClassifiedState::Idle;
    }

    // 1-based P-states: P1 -> index 0, P2 -> index 1, ... (reject P0 as ambiguous/non-active)
    if let Some(rest) = upper.strip_prefix('P') {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(num) = rest.parse::<usize>() {
                if num >= 1 {
                    return ClassifiedState::Active {
                        scheme: StateScheme::PState,
                        zero_based_idx: num - 1,
                    };
                }
            }
        }
    }

    // 0-based V-states: `V0`, `V1`, ... OR Apple Silicon composite `V0P7`, `V1P6`, `V0P19` (voltage index before `P`)
    if let Some(rest) = upper.strip_prefix('V') {
        let v_part = if let Some((v_str, p_str)) = rest.split_once('P') {
            if !p_str.is_empty() && p_str.bytes().all(|b| b.is_ascii_digit()) {
                v_str
            } else {
                ""
            }
        } else {
            rest
        };
        if !v_part.is_empty() && v_part.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(num) = v_part.parse::<usize>() {
                return ClassifiedState::Active {
                    scheme: StateScheme::VState,
                    zero_based_idx: num,
                };
            }
        }
    }

    ClassifiedState::Unknown
}

/// Computes `(active_pct, weighted_active_mhz)` from IOReport performance state residencies.
///
/// Strict validation rules:
/// - Negative residencies or zero total residency -> `None`.
/// - Any non-zero residency on an **unknown** state name -> `None` (cannot classify active ratio reliably).
/// - Frequency mapping uses the explicit parsed state number (`P{k}` -> `k-1`, `V{k}` -> `k`) against
///   preserved DVFS slots, rejecting mixed schemes, duplicate indices, or non-zero residency on unmapped/gap slots.
pub fn compute_state_perf(states: &[(String, i64)], dvfs: &DvfsTable) -> Option<(f64, Option<f64>)> {
    let mut total_res: f64 = 0.0;
    let mut active_res: f64 = 0.0;
    let mut seen_scheme: Option<StateScheme> = None;
    let mut seen_indices: HashSet<usize> = HashSet::new();
    let mut mapping_valid = !dvfs.active_slots.is_empty();
    let mut weighted_freq_sum: f64 = 0.0;

    for (name, res) in states {
        if *res < 0 {
            return None;
        }
        let r = *res as f64;
        total_res += r;

        match classify_perf_state_name(name) {
            ClassifiedState::Idle => {}
            ClassifiedState::Unknown => {
                // Unknown state with non-zero residency makes active % itself untrustworthy
                if *res > 0 {
                    return None;
                }
            }
            ClassifiedState::Active {
                scheme,
                zero_based_idx,
            } => {
                active_res += r;

                if let Some(prev) = seen_scheme {
                    if prev != scheme {
                        mapping_valid = false;
                    }
                } else {
                    seen_scheme = Some(scheme);
                }

                if !seen_indices.insert(zero_based_idx) {
                    // Duplicate active state index makes mapping ambiguous
                    mapping_valid = false;
                }

                if mapping_valid && *res > 0 {
                    match dvfs.active_slots.get(zero_based_idx).copied().flatten() {
                        Some(mhz) => weighted_freq_sum += r * mhz,
                        None => {
                            // Non-zero residency on a gap or out-of-range DVFS slot -> omit MHz
                            mapping_valid = false;
                        }
                    }
                }
            }
        }
    }

    if total_res <= 0.0 {
        return None;
    }

    let active_pct = ((active_res / total_res) * 100.0).clamp(0.0, 100.0);
    let active_freq_mhz = if mapping_valid && active_res > 0.0 {
        Some(weighted_freq_sum / active_res)
    } else {
        None
    };

    Some((active_pct, active_freq_mhz))
}

#[derive(Debug, Clone)]
enum ParsedChannelValue {
    Simple(i64),
    States(Vec<(String, i64)>),
}

#[derive(Debug, Clone)]
struct ParsedChannel {
    group: String,
    subgroup: String,
    channel: String,
    unit: String,
    value: ParsedChannelValue,
}

// ============================================================================
// Stateful Apple Silicon IoReportSampler
// ============================================================================

struct ActiveSubscription {
    // Drop CF handles BEFORE `_lib` (Rust drops fields in declaration order)
    prev_sample: Option<(Instant, OwnedCF)>,
    subbed_channels: OwnedCF,
    subscription: OwnedCF,
    channel_count: usize,
    _lib: IoReportLib,
}

impl ActiveSubscription {
    fn open() -> Result<Self, String> {
        let lib = IoReportLib::load()?;

        let groups = ["Energy Model", "CPU Stats", "GPU Stats"];
        let mut merged: Option<OwnedCF> = None;

        for grp in groups {
            let Some(cf_grp) = cf_string_from_str(grp) else {
                continue;
            };
            let raw = unsafe {
                (lib.copy_channels_in_group)(
                    cf_grp.as_ptr() as CFStringRef,
                    std::ptr::null(),
                    0,
                    0,
                    0,
                )
            };
            let Some(dict) = (unsafe { OwnedCF::from_raw(raw as CFTypeRef) }) else {
                continue;
            };
            if unsafe { CFGetTypeID(dict.as_ptr()) != CFDictionaryGetTypeID() } {
                continue;
            }
            if let Some(ref existing) = merged {
                let rc = unsafe {
                    (lib.merge_channels)(
                        existing.as_ptr() as CFMutableDictionaryRef,
                        dict.as_ptr() as CFDictionaryRef,
                        std::ptr::null(),
                    )
                };
                if rc != 0 {
                    return Err(format!("IOReportMergeChannels({grp}) failed with code {rc}"));
                }
            } else {
                merged = Some(dict);
            }
        }

        let Some(desired) = merged else {
            return Err("no IOReport channels available (expected on Intel Mac)".into());
        };

        let mut subbed_raw: CFMutableDictionaryRef = std::ptr::null_mut();
        let sub_ptr = unsafe {
            (lib.create_subscription)(
                std::ptr::null(),
                desired.as_ptr() as CFMutableDictionaryRef,
                &mut subbed_raw,
                0,
                std::ptr::null(),
            )
        };

        // Take ownership of BOTH outputs immediately so neither can leak if the other is null or wrong type
        let sub_opt = unsafe { OwnedCF::from_raw(sub_ptr as CFTypeRef) };
        let subbed_opt = unsafe { OwnedCF::from_raw(subbed_raw as CFTypeRef) };

        let Some(subscription) = sub_opt else {
            return Err("IOReportCreateSubscription returned null".into());
        };
        let Some(subbed_channels) = subbed_opt else {
            return Err("IOReportCreateSubscription yielded null subbed_channels".into());
        };
        if unsafe { CFGetTypeID(subbed_channels.as_ptr()) != CFDictionaryGetTypeID() } {
            return Err("IOReportCreateSubscription subbed_channels is not CFDictionary".into());
        }

        let channel_count = count_channels(subbed_channels.as_ptr() as CFDictionaryRef);
        if channel_count == 0 {
            return Err("IOReport subscription has 0 channels (expected on Intel Mac)".into());
        }

        Ok(Self {
            prev_sample: None,
            subbed_channels,
            subscription,
            channel_count,
            _lib: lib,
        })
    }

    fn take_raw_sample(&self) -> Result<OwnedCF, String> {
        let raw = unsafe {
            (self._lib.create_samples)(
                self.subscription.as_ptr() as *mut c_void,
                self.subbed_channels.as_ptr() as CFMutableDictionaryRef,
                std::ptr::null(),
            )
        };
        let owned = unsafe { OwnedCF::from_raw(raw as CFTypeRef) }
            .ok_or_else(|| "IOReportCreateSamples returned null".to_string())?;
        if unsafe { CFGetTypeID(owned.as_ptr()) != CFDictionaryGetTypeID() } {
            return Err("IOReportCreateSamples did not return CFDictionary".into());
        }
        Ok(owned)
    }

    fn parse_delta(&self, prev: &OwnedCF, curr: &OwnedCF) -> Result<Vec<ParsedChannel>, String> {
        let raw_delta = unsafe {
            (self._lib.create_samples_delta)(
                prev.as_ptr() as CFDictionaryRef,
                curr.as_ptr() as CFDictionaryRef,
                std::ptr::null(),
            )
        };
        let delta = unsafe { OwnedCF::from_raw(raw_delta as CFTypeRef) }
            .ok_or_else(|| "IOReportCreateSamplesDelta returned null".to_string())?;
        if unsafe { CFGetTypeID(delta.as_ptr()) != CFDictionaryGetTypeID() } {
            return Err("IOReportCreateSamplesDelta did not return CFDictionary".into());
        }

        let Some(arr_ref) = (unsafe {
            crate::collect::cf_util::cf_dict_get_raw(
                delta.as_ptr() as CFDictionaryRef,
                "IOReportChannels",
            )
        }) else {
            return Ok(Vec::new());
        };
        if unsafe { CFGetTypeID(arr_ref) != CFArrayGetTypeID() } {
            return Err("IOReportChannels in delta is not CFArray".into());
        }

        let count = unsafe { CFArrayGetCount(arr_ref as CFArrayRef) };
        let mut parsed = Vec::with_capacity(count.max(0) as usize);

        let safe_str = |ptr: CFStringRef| -> String {
            if ptr.is_null() {
                return String::new();
            }
            if unsafe { CFGetTypeID(ptr as CFTypeRef) == CFStringGetTypeID() } {
                unsafe { cf_string_to_rust(ptr) }.unwrap_or_default()
            } else {
                String::new()
            }
        };

        for i in 0..count {
            let item = unsafe { CFArrayGetValueAtIndex(arr_ref as CFArrayRef, i) as CFTypeRef };
            if item.is_null() || unsafe { CFGetTypeID(item) != CFDictionaryGetTypeID() } {
                continue;
            }
            let ch = item as CFDictionaryRef;
            let group = safe_str(unsafe { (self._lib.get_group)(ch) });
            let subgroup = safe_str(unsafe { (self._lib.get_subgroup)(ch) });
            let channel = safe_str(unsafe { (self._lib.get_channel_name)(ch) });
            let unit = safe_str(unsafe { (self._lib.get_unit_label)(ch) });
            let fmt = unsafe { (self._lib.get_format)(ch) };

            let value = match fmt {
                K_IOREPORT_FORMAT_SIMPLE => {
                    let v = unsafe { (self._lib.simple_get_int)(ch, 0) };
                    ParsedChannelValue::Simple(v)
                }
                K_IOREPORT_FORMAT_STATE => {
                    let sc = unsafe { (self._lib.state_get_count)(ch) };
                    let mut states = Vec::with_capacity(sc.max(0) as usize);
                    for sidx in 0..sc {
                        let sname = safe_str(unsafe { (self._lib.state_get_name)(ch, sidx) });
                        let res = unsafe { (self._lib.state_get_residency)(ch, sidx) };
                        states.push((sname, res));
                    }
                    ParsedChannelValue::States(states)
                }
                _ => continue,
            };

            parsed.push(ParsedChannel {
                group,
                subgroup,
                channel,
                unit,
                value,
            });
        }

        Ok(parsed)
    }
}

fn count_channels(dict: CFDictionaryRef) -> usize {
    let Some(arr_ref) =
        (unsafe { crate::collect::cf_util::cf_dict_get_raw(dict, "IOReportChannels") })
    else {
        return 0;
    };
    if unsafe { CFGetTypeID(arr_ref) != CFArrayGetTypeID() } {
        return 0;
    }
    unsafe { CFArrayGetCount(arr_ref as CFArrayRef) }.max(0) as usize
}

/// Stable per-domain energy integrator bound to a single channel source identity.
///
/// Semantics:
/// - Tracks `source_id` so switching channels resets the baseline cleanly.
/// - On coarse (`mJ`/`J`) buckets, the first positive delta aligns the bucket boundary
///   (`Calibrating`) rather than exposing an uncalibrated cross-baseline burst.
/// - On fine (`nJ`/`uJ`) counters, the first positive delta is directly calibrated.
/// - Freeze detection counts ONLY **continuous active** zero-delta duration (`active_zero_elapsed`),
///   resetting immediately when the cluster goes idle or produces energy.
#[derive(Debug, Clone)]
struct DomainEnergyTracker {
    source_id: String,
    granularity: EnergyGranularity,
    last_update_at: Instant,
    calibrated: bool,
    last_watts: Option<f64>,
    zero_elapsed: Duration,
    active_zero_elapsed: Duration,
}

impl DomainEnergyTracker {
    fn new(source_id: String, granularity: EnergyGranularity, baseline_at: Instant) -> Self {
        Self {
            source_id,
            granularity,
            last_update_at: baseline_at,
            calibrated: granularity == EnergyGranularity::Fine,
            last_watts: None,
            zero_elapsed: Duration::ZERO,
            active_zero_elapsed: Duration::ZERO,
        }
    }

    fn update(
        &mut self,
        now: Instant,
        dt: Duration,
        joules: f64,
        definitely_active: bool,
    ) -> (Option<f64>, PowerDomainState) {
        if joules > 0.0 {
            let eff_dt = now.saturating_duration_since(self.last_update_at);
            self.last_update_at = now;
            self.zero_elapsed = Duration::ZERO;
            self.active_zero_elapsed = Duration::ZERO;

            if !self.calibrated {
                // Coarse energy bucket: use first positive delta purely to align bucket boundary
                self.calibrated = true;
                return (None, PowerDomainState::Calibrating);
            }

            let eff_secs = eff_dt.as_secs_f64();
            if eff_secs > 0.0 {
                let w = joules / eff_secs;
                if w.is_finite() && (0.0..1000.0).contains(&w) {
                    self.last_watts = Some(w);
                    return (Some(w), PowerDomainState::Valid);
                }
            }
            self.last_watts = None;
            return (None, PowerDomainState::Unavailable);
        }

        // Zero-delta frame
        self.zero_elapsed = self.zero_elapsed.saturating_add(dt);
        if definitely_active {
            self.active_zero_elapsed = self.active_zero_elapsed.saturating_add(dt);
        } else {
            // Reset continuous active-zero timer when cluster is idle so waking from idle never false-freezes
            self.active_zero_elapsed = Duration::ZERO;
        }

        if self.active_zero_elapsed >= Duration::from_secs(10) {
            self.last_watts = None;
            return (None, PowerDomainState::Frozen);
        }

        if !self.calibrated {
            return (None, PowerDomainState::Calibrating);
        }

        if let Some(prev_w) = self.last_watts {
            if self.zero_elapsed <= Duration::from_secs(8) {
                return (Some(prev_w), PowerDomainState::Held);
            }
        }

        (Some(0.0), PowerDomainState::Valid)
    }
}

struct SelectedEnergySample {
    source_id: String,
    granularity: EnergyGranularity,
    joules: f64,
}

pub struct IoReportSampler {
    sleep_detector: SleepDetector,
    sub: Result<ActiveSubscription, String>,
    dvfs: DvfsTables,
    energy_trackers: BTreeMap<String, DomainEnergyTracker>,
    discovered_domains: BTreeSet<String>,
}

impl IoReportSampler {
    pub fn new() -> Self {
        let sub = ActiveSubscription::open();
        let dvfs = if sub.is_ok() {
            read_pmgr_dvfs_tables()
        } else {
            DvfsTables::default()
        };
        Self {
            sleep_detector: SleepDetector::new(),
            sub,
            dvfs,
            energy_trackers: BTreeMap::new(),
            discovered_domains: BTreeSet::new(),
        }
    }

    pub fn capability_detail(&self) -> (bool, String) {
        match &self.sub {
            Ok(s) => (
                true,
                format!(
                    "{} channels subscribed (DVFS E={} P={} GPU={})",
                    s.channel_count,
                    self.dvfs.ecpu.valid_count(),
                    self.dvfs.pcpu.valid_count(),
                    self.dvfs.gpu.valid_count()
                ),
            ),
            Err(e) => (false, e.clone()),
        }
    }

    pub fn sample(&mut self) -> Reading<SocTelemetrySnapshot> {
        let slept = self.sleep_detector.slept_since_last_check();
        let sub = match &mut self.sub {
            Ok(s) => s,
            Err(err) => {
                return Reading::Unavailable {
                    reason: UnavailableReason::Unsupported(err.clone()),
                };
            }
        };

        if slept {
            sub.prev_sample = None;
            self.energy_trackers.clear();
        }

        let now = Instant::now();
        let curr = match sub.take_raw_sample() {
            Ok(s) => s,
            Err(err) => {
                sub.prev_sample = None;
                self.energy_trackers.clear();
                return Reading::Unavailable {
                    reason: UnavailableReason::ReadFailed(err),
                };
            }
        };

        let Some((prev_at, prev_cf)) = sub.prev_sample.take() else {
            sub.prev_sample = Some((now, curr));
            return Reading::WarmingUp;
        };

        let dt = now.saturating_duration_since(prev_at);
        if dt.is_zero() || dt > MAX_VALID_DELTA_WINDOW {
            sub.prev_sample = Some((now, curr));
            self.energy_trackers.clear();
            return Reading::WarmingUp;
        }

        let channels = match sub.parse_delta(&prev_cf, &curr) {
            Ok(c) => c,
            Err(err) => {
                // Reset all energy trackers on delta parse failure so the next frame never divides across a gap
                sub.prev_sample = Some((now, curr));
                self.energy_trackers.clear();
                return Reading::Unavailable {
                    reason: UnavailableReason::ReadFailed(err),
                };
            }
        };
        sub.prev_sample = Some((now, curr));

        let snap = aggregate_soc_telemetry(
            &channels,
            &self.dvfs,
            prev_at,
            now,
            dt,
            &mut self.energy_trackers,
            &mut self.discovered_domains,
        );
        Reading::Valid(Sample::now(snap, Some(dt), "ioreport:Energy+CPU+GPU"))
    }
}

fn aggregate_soc_telemetry(
    channels: &[ParsedChannel],
    dvfs: &DvfsTables,
    prev_at: Instant,
    now: Instant,
    dt: Duration,
    trackers: &mut BTreeMap<String, DomainEnergyTracker>,
    discovered_domains: &mut BTreeSet<String>,
) -> SocTelemetrySnapshot {
    // Fixed-priority channel candidates per domain (order-independent; distinct source_ids per alias)
    let mut cpu_agg: Option<(bool, Option<(f64, EnergyGranularity)>)> = None;
    let mut cpu_cores_seen = false;
    let mut cpu_cores_valid = true;
    let mut cpu_cores_j = 0.0;
    let mut cpu_cores_gran: Option<EnergyGranularity> = None;

    let mut gpu_primary: Option<Option<(f64, EnergyGranularity)>> = None;  // `GPU Energy`
    let mut gpu_legacy: Option<Option<(f64, EnergyGranularity)>> = None;   // `GPU`
    let mut ane_primary: Option<Option<(f64, EnergyGranularity)>> = None;  // `ANE Energy`
    let mut ane_legacy: Option<Option<(f64, EnergyGranularity)>> = None;   // `ANE`
    let mut dram_primary: Option<Option<(f64, EnergyGranularity)>> = None; // `DRAM Energy`
    let mut dram_legacy: Option<Option<(f64, EnergyGranularity)>> = None;  // `DRAM`

    let mut clusters: Vec<ClusterPerfReading> = Vec::new();
    let mut gpu_active_pct = None;
    let mut gpu_active_freq_mhz = None;

    for ch in channels {
        if ch.group == "Energy Model" {
            let ParsedChannelValue::Simple(raw) = ch.value else {
                continue;
            };
            let parsed_energy = energy_delta_to_joules(raw, &ch.unit)
                .and_then(|j| energy_unit_granularity(&ch.unit).map(|g| (j, g)));
            let name = ch.channel.trim();

            if name == "CPU Energy" {
                cpu_agg = Some((true, parsed_energy));
            } else if is_per_core_energy_channel(name) {
                cpu_cores_seen = true;
                match parsed_energy {
                    Some((j, g)) => {
                        cpu_cores_j += j;
                        cpu_cores_gran = Some(match cpu_cores_gran {
                            Some(EnergyGranularity::Coarse) => EnergyGranularity::Coarse,
                            _ => g,
                        });
                    }
                    None => cpu_cores_valid = false,
                }
            } else if name == "GPU Energy" {
                gpu_primary = Some(parsed_energy);
            } else if name == "GPU" {
                gpu_legacy = Some(parsed_energy);
            } else if name == "ANE Energy" {
                ane_primary = Some(parsed_energy);
            } else if name == "ANE" {
                ane_legacy = Some(parsed_energy);
            } else if name == "DRAM Energy" {
                dram_primary = Some(parsed_energy);
            } else if name == "DRAM" {
                dram_legacy = Some(parsed_energy);
            }
        } else if ch.group == "CPU Stats" && ch.subgroup.contains("CPU Complex Performance States") {
            if let ParsedChannelValue::States(ref states) = ch.value {
                let cname = ch.channel.trim();
                let is_e = cname.starts_with("ECPU");
                let is_p = cname.starts_with("PCPU");
                if is_e || is_p {
                    let table = if is_e { &dvfs.ecpu } else { &dvfs.pcpu };
                    if let Some((active_pct, active_freq_mhz)) = compute_state_perf(states, table) {
                        clusters.push(ClusterPerfReading {
                            name: cname.to_string(),
                            active_pct,
                            active_freq_mhz,
                            max_freq_mhz: table.max_mhz(),
                        });
                    }
                }
            }
        } else if ch.group == "GPU Stats" && ch.subgroup.contains("GPU Performance States") {
            if let ParsedChannelValue::States(ref states) = ch.value {
                if ch.channel.trim() == "GPUPH" {
                    if let Some((active_pct, active_freq_mhz)) =
                        compute_state_perf(states, &dvfs.gpu)
                    {
                        gpu_active_pct = Some(active_pct);
                        gpu_active_freq_mhz = active_freq_mhz;
                    }
                }
            }
        }
    }

    let select_pair = |primary: Option<Option<(f64, EnergyGranularity)>>,
                       primary_id: &str,
                       legacy: Option<Option<(f64, EnergyGranularity)>>,
                       legacy_id: &str|
     -> Option<Result<SelectedEnergySample, String>> {
        if let Some(val) = primary {
            Some(match val {
                Some((j, g)) => Ok(SelectedEnergySample {
                    source_id: primary_id.into(),
                    granularity: g,
                    joules: j,
                }),
                None => Err(primary_id.into()),
            })
        } else if let Some(val) = legacy {
            Some(match val {
                Some((j, g)) => Ok(SelectedEnergySample {
                    source_id: legacy_id.into(),
                    granularity: g,
                    joules: j,
                }),
                None => Err(legacy_id.into()),
            })
        } else {
            None
        }
    };

    // Resolve each domain deterministically by channel priority (never order-dependent, never switching on zero)
    let cpu_selected: Option<Result<SelectedEnergySample, String>> = if let Some((_, val)) = cpu_agg {
        Some(match val {
            Some((j, g)) => Ok(SelectedEnergySample {
                source_id: "ioreport:CPU Energy".into(),
                granularity: g,
                joules: j,
            }),
            None => Err("ioreport:CPU Energy".into()),
        })
    } else if cpu_cores_seen {
        Some(match (cpu_cores_valid, cpu_cores_gran) {
            (true, Some(g)) => Ok(SelectedEnergySample {
                source_id: "ioreport:CPU per-core sum".into(),
                granularity: g,
                joules: cpu_cores_j,
            }),
            _ => Err("ioreport:CPU per-core sum".into()),
        })
    } else {
        None
    };

    let gpu_selected = select_pair(gpu_primary, "ioreport:GPU Energy", gpu_legacy, "ioreport:GPU");
    let ane_selected = select_pair(ane_primary, "ioreport:ANE Energy", ane_legacy, "ioreport:ANE");
    let dram_selected = select_pair(
        dram_primary,
        "ioreport:DRAM Energy",
        dram_legacy,
        "ioreport:DRAM",
    );

    let cpu_peak_active = clusters
        .iter()
        .map(|c| c.active_pct)
        .fold(0.0_f64, f64::max);
    let cpu_definitely_active = cpu_peak_active >= 5.0;
    let gpu_definitely_active = gpu_active_pct.unwrap_or(0.0) >= 5.0;

    let mut power_domains = Vec::new();
    for (name, selected, active) in [
        ("CPU", cpu_selected, cpu_definitely_active),
        ("GPU", gpu_selected, gpu_definitely_active),
        ("ANE", ane_selected, false),
        ("DRAM", dram_selected, false),
    ] {
        match selected {
            None => {
                // Domain missing in this frame -> drop tracker so future recovery starts fresh
                trackers.remove(name);
            }
            Some(Err(src)) => {
                discovered_domains.insert(name.to_string());
                trackers.remove(name);
                power_domains.push(PowerDomainReading {
                    name: name.to_string(),
                    watts: None,
                    state: PowerDomainState::Unavailable,
                    source: src,
                });
            }
            Some(Ok(sample)) => {
                discovered_domains.insert(name.to_string());
                let needs_reset = trackers
                    .get(name)
                    .map(|t| t.source_id != sample.source_id || t.granularity != sample.granularity)
                    .unwrap_or(true);
                if needs_reset {
                    trackers.insert(
                        name.to_string(),
                        DomainEnergyTracker::new(
                            sample.source_id.clone(),
                            sample.granularity,
                            prev_at,
                        ),
                    );
                }
                let tracker = trackers.get_mut(name).unwrap();
                let (watts, state) = tracker.update(now, dt, sample.joules, active);
                power_domains.push(PowerDomainReading {
                    name: name.to_string(),
                    watts,
                    state,
                    source: sample.source_id,
                });
            }
        }
    }

    // Only emit `total_soc_power_w` when EVERY previously discovered domain is present in this frame
    // and has a Valid or Held wattage (never emit a partial sum when a discovered domain drops out).
    let all_discovered_complete = !discovered_domains.is_empty()
        && discovered_domains.iter().all(|dom| {
            power_domains.iter().any(|pd| {
                pd.name == *dom
                    && pd.watts.is_some()
                    && matches!(pd.state, PowerDomainState::Valid | PowerDomainState::Held)
            })
        });
    let total_soc_power_w = if all_discovered_complete {
        Some(power_domains.iter().filter_map(|pd| pd.watts).sum())
    } else {
        None
    };

    clusters.sort_by(|a, b| a.name.cmp(&b.name));

    SocTelemetrySnapshot {
        clusters,
        gpu_active_pct,
        gpu_active_freq_mhz,
        gpu_max_freq_mhz: dvfs.gpu.max_mhz(),
        power_domains,
        total_soc_power_w,
        source: "ioreport+pmgr".into(),
    }
}

/// Live two-sample probe for `--dump-sensors`: reveals real Energy/CPU/GPU deltas on this exact macOS build.
pub fn probe_ioreport_live(window: Duration) -> IoReportProbe {
    let sub = match ActiveSubscription::open() {
        Ok(s) => s,
        Err(e) => {
            return IoReportProbe {
                available: false,
                detail: e,
                channels_found: 0,
                sample_channels: Vec::new(),
                live_deltas: Vec::new(),
            };
        }
    };

    let first = match sub.take_raw_sample() {
        Ok(s) => s,
        Err(e) => {
            return IoReportProbe {
                available: false,
                detail: e,
                channels_found: sub.channel_count,
                sample_channels: Vec::new(),
                live_deltas: Vec::new(),
            };
        }
    };
    let t0 = Instant::now();
    std::thread::sleep(window);
    let second = match sub.take_raw_sample() {
        Ok(s) => s,
        Err(e) => {
            return IoReportProbe {
                available: false,
                detail: e,
                channels_found: sub.channel_count,
                sample_channels: Vec::new(),
                live_deltas: Vec::new(),
            };
        }
    };
    let dt = t0.elapsed();

    let parsed = match sub.parse_delta(&first, &second) {
        Ok(p) => p,
        Err(e) => {
            return IoReportProbe {
                available: false,
                detail: e,
                channels_found: sub.channel_count,
                sample_channels: Vec::new(),
                live_deltas: Vec::new(),
            };
        }
    };

    let dvfs = read_pmgr_dvfs_tables();
    let sample_channels: Vec<String> = parsed
        .iter()
        .take(18)
        .map(|c| format!("{}/{}/{} [{}]", c.group, c.subgroup, c.channel, c.unit))
        .collect();

    let mut live_deltas = Vec::new();
    for ch in &parsed {
        let interesting = (ch.group == "Energy Model"
            && (ch.channel.contains("CPU")
                || ch.channel.contains("GPU")
                || ch.channel.contains("ANE")
                || ch.channel.contains("DRAM")))
            || (ch.group == "CPU Stats" && ch.subgroup.contains("CPU Complex Performance States"))
            || (ch.group == "GPU Stats" && ch.subgroup.contains("GPU Performance States"));
        if !interesting {
            continue;
        }
        let summary = match &ch.value {
            ParsedChannelValue::Simple(v) => {
                if let Some(w) = energy_delta_to_watts(*v, &ch.unit, dt.as_secs_f64()) {
                    format!("raw={v} {} ({w:.3} W)", ch.unit)
                } else {
                    format!("raw={v} {}", ch.unit)
                }
            }
            ParsedChannelValue::States(states) => {
                let empty = DvfsTable::default();
                let table = if ch.channel.starts_with("ECPU") {
                    &dvfs.ecpu
                } else if ch.channel.starts_with("PCPU") {
                    &dvfs.pcpu
                } else if ch.channel == "GPUPH" {
                    &dvfs.gpu
                } else {
                    &empty
                };
                if let Some((act, freq)) = compute_state_perf(states, table) {
                    let fs = freq.map(|f| format!("{f:.0} MHz")).unwrap_or("--".into());
                    format!(
                        "active={act:.1}% freq={fs} (states={}, dvfs={})",
                        states.len(),
                        table.valid_count()
                    )
                } else {
                    let names: Vec<&str> = states.iter().take(6).map(|(n, _)| n.as_str()).collect();
                    format!(
                        "states={} (unclassified or zero residency; sample_names={names:?})",
                        states.len()
                    )
                }
            }
        };
        live_deltas.push(IoReportDeltaEntry {
            group: ch.group.clone(),
            subgroup: ch.subgroup.clone(),
            channel: ch.channel.clone(),
            unit: ch.unit.clone(),
            value_summary: summary,
        });
    }

    let detail = format!(
        "subscribed {} channels; parsed {} deltas over {}ms (DVFS E={} P={} GPU={})",
        sub.channel_count,
        parsed.len(),
        dt.as_millis(),
        dvfs.ecpu.valid_count(),
        dvfs.pcpu.valid_count(),
        dvfs.gpu.valid_count()
    );

    IoReportProbe {
        available: true,
        detail,
        channels_found: sub.channel_count,
        sample_channels,
        live_deltas,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dvfs_parser_preserves_interior_gaps_and_normalizes_khz_and_hz() {
        // Real M4 voltage-states1-sram entries (kHz) with an interior zero slot that must NOT shift later indices
        let m4_ecpu = [
            0xa0, 0xbb, 0x0d, 0x00, 0x16, 0x03, 0x00, 0x00, // 900 MHz
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // interior gap -> None
            0xe0, 0x20, 0x2c, 0x00, 0xed, 0x03, 0x00, 0x00, // 2892 MHz (stays at index 2!)
        ];
        let parsed_e = parse_dvfs_table(&m4_ecpu);
        assert_eq!(parsed_e.active_slots, vec![Some(900.0), None, Some(2892.0)]);

        // Real M4 voltage-states9-sram entries (Hz) with leading zero sentinel stripped
        let m4_gpu = [
            0x00, 0x00, 0x00, 0x00, 0x0c, 0x03, 0x00, 0x00, // leading OFF -> stripped
            0x80, 0x78, 0x25, 0x14, 0x0c, 0x03, 0x00, 0x00, // 338 MHz
            0x80, 0x5e, 0x0e, 0x5e, 0x1f, 0x04, 0x00, 0x00, // 1578 MHz
        ];
        let parsed_g = parse_dvfs_table(&m4_gpu);
        assert_eq!(parsed_g.active_slots, vec![Some(338.0), Some(1578.0)]);
    }

    #[test]
    fn energy_unit_conversion_handles_nj_uj_mj_j_and_rejects_unknown() {
        assert!((energy_delta_to_watts(500, "mJ", 0.5).unwrap() - 1.0).abs() < 1e-6);
        assert!((energy_delta_to_watts(2_000_000, "uJ", 1.0).unwrap() - 2.0).abs() < 1e-6);
        assert!((energy_delta_to_watts(1_000_000_000, "nJ", 1.0).unwrap() - 1.0).abs() < 1e-6);
        assert_eq!(energy_delta_to_watts(100, "events", 1.0), None);
        assert_eq!(energy_delta_to_watts(-5, "mJ", 1.0), None);
    }

    #[test]
    fn state_perf_validates_state_ids_gaps_duplicates_and_unknowns() {
        let dvfs = DvfsTable {
            active_slots: vec![Some(1000.0), Some(3000.0)],
        };
        // Valid 1-based P-states + trailing unused slots
        let padded = vec![
            ("OFF".into(), 500),
            ("P1".into(), 250),
            ("P2".into(), 250),
            ("P3".into(), 0),
        ];
        let (act, freq) = compute_state_perf(&padded, &dvfs).unwrap();
        assert!((act - 50.0).abs() < 1e-6);
        assert!((freq.unwrap() - 2000.0).abs() < 1e-6);

        // Non-zero residency in unmapped P3 -> active% valid, freq omitted
        let unmapped = vec![("OFF".into(), 500), ("P1".into(), 250), ("P3".into(), 250)];
        let (act2, freq2) = compute_state_perf(&unmapped, &dvfs).unwrap();
        assert!((act2 - 50.0).abs() < 1e-6);
        assert!(freq2.is_none());

        // Unknown state with non-zero residency -> whole reading unavailable (`None`)
        let unknown = vec![("IDLE".into(), 500), ("MYSTERY_STATE".into(), 500)];
        assert!(compute_state_perf(&unknown, &dvfs).is_none());

        // Real Apple Silicon composite V<idx>P<rev> names (e.g. M4 ECPU: IDLE, V0P7, V1P6)
        let vp_states = vec![
            ("IDLE".into(), 500),
            ("V0P7".into(), 250),
            ("V1P6".into(), 250),
        ];
        let (act_vp, freq_vp) = compute_state_perf(&vp_states, &dvfs).unwrap();
        assert!((act_vp - 50.0).abs() < 1e-6);
        assert!((freq_vp.unwrap() - 2000.0).abs() < 1e-6);

        // Duplicate state index -> freq omitted
        let dup = vec![("IDLE".into(), 500), ("P1".into(), 250), ("P1".into(), 250)];
        let (_, freq_dup) = compute_state_perf(&dup, &dvfs).unwrap();
        assert!(freq_dup.is_none());
    }

    #[test]
    fn per_core_energy_filter_excludes_dtl_sram_and_rollups() {
        assert!(is_per_core_energy_channel("ECPU0"));
        assert!(is_per_core_energy_channel("PCPU3"));
        assert!(!is_per_core_energy_channel("ECPU"));
        assert!(!is_per_core_energy_channel("ECPU0_SRAM"));
        assert!(!is_per_core_energy_channel("PCPUDTL1c"));
    }

    #[test]
    fn coarse_tracker_calibrates_on_first_burst_and_freezes_only_after_continuous_active_zero() {
        let t0 = Instant::now();
        let mut tracker = DomainEnergyTracker::new(
            "ioreport:CPU Energy".into(),
            EnergyGranularity::Coarse,
            t0,
        );

        // First active zero frame MUST stay Calibrating (not false-frozen!)
        let (w0, st0) = tracker.update(t0 + Duration::from_secs(1), Duration::from_secs(1), 0.0, true);
        assert_eq!(w0, None);
        assert_eq!(st0, PowerDomainState::Calibrating);

        // First positive burst aligns bucket boundary (Calibrating, does not emit uncalibrated spike)
        let (w1, st1) = tracker.update(t0 + Duration::from_secs(2), Duration::from_secs(1), 25.0, true);
        assert_eq!(w1, None);
        assert_eq!(st1, PowerDomainState::Calibrating);

        // Quiet frames hold nothing yet, then next coalesced 4s bucket of 16 J -> exact 4.0 W
        let (w2, st2) = tracker.update(t0 + Duration::from_secs(4), Duration::from_secs(2), 0.0, false);
        assert_eq!(w2, Some(0.0));
        assert_eq!(st2, PowerDomainState::Valid);

        let (w3, st3) = tracker.update(t0 + Duration::from_secs(6), Duration::from_secs(2), 16.0, true);
        assert_eq!(st3, PowerDomainState::Valid);
        assert!((w3.unwrap() - 4.0).abs() < 1e-6);

        // Long idle (20s) followed by 1 active zero frame must NOT immediately freeze
        let _ = tracker.update(t0 + Duration::from_secs(26), Duration::from_secs(20), 0.0, false);
        let (_, st_wake) = tracker.update(t0 + Duration::from_secs(28), Duration::from_secs(2), 0.0, true);
        assert_ne!(st_wake, PowerDomainState::Frozen);

        // Continuous active zero for >=10s triggers Frozen
        let (wf, stf) = tracker.update(t0 + Duration::from_secs(38), Duration::from_secs(10), 0.0, true);
        assert_eq!(wf, None);
        assert_eq!(stf, PowerDomainState::Frozen);
    }

    #[test]
    fn fine_1nj_delta_is_treated_as_positive_and_missing_discovered_domain_omits_total() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(1);
        let t2 = t0 + Duration::from_secs(2);
        let dvfs = DvfsTables::default();
        let mut trackers = BTreeMap::new();
        let mut discovered = BTreeSet::new();

        // Frame 1: both GPU Energy (1 nJ positive) and ANE Energy (1 nJ positive) present -> total populated
        let frame1 = vec![
            ParsedChannel {
                group: "Energy Model".into(),
                subgroup: String::new(),
                channel: "GPU Energy".into(),
                unit: "nJ".into(),
                value: ParsedChannelValue::Simple(1),
            },
            ParsedChannel {
                group: "Energy Model".into(),
                subgroup: String::new(),
                channel: "ANE Energy".into(),
                unit: "nJ".into(),
                value: ParsedChannelValue::Simple(1),
            },
        ];
        let snap1 = aggregate_soc_telemetry(
            &frame1,
            &dvfs,
            t0,
            t1,
            Duration::from_secs(1),
            &mut trackers,
            &mut discovered,
        );
        assert_eq!(snap1.power_domains.len(), 2);
        assert_eq!(snap1.power_domains[0].state, PowerDomainState::Valid);
        assert!(snap1.power_domains[0].watts.unwrap() > 0.0);
        assert!(snap1.total_soc_power_w.is_some());

        // Frame 2: ANE drops out -> total_soc_power_w MUST be None (never a partial sum)
        let frame2 = vec![ParsedChannel {
            group: "Energy Model".into(),
            subgroup: String::new(),
            channel: "GPU Energy".into(),
            unit: "nJ".into(),
            value: ParsedChannelValue::Simple(1_000_000_000),
        }];
        let snap2 = aggregate_soc_telemetry(
            &frame2,
            &dvfs,
            t1,
            t2,
            Duration::from_secs(1),
            &mut trackers,
            &mut discovered,
        );
        assert_eq!(snap2.power_domains.len(), 1);
        assert_eq!(snap2.total_soc_power_w, None);
    }
}
