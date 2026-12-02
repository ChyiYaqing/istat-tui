use crate::collect::cf_util::{
    OwnedCF, OwnedIOObject, cf_create_i32_matching_dict, cf_string_from_str, cf_string_to_rust,
};
use crate::collect::gpu::read_gpu_devices;
use crate::collect::ioreport::probe_ioreport_live;
use crate::collect::smart::query_nvme_smart_all;
use crate::collect::{SleepDetector, host_arch, os_version, read_sysctl_string};
use crate::model::hardware::{IohidProbe, SmcRawProbe};
use crate::model::{
    CapabilityEntry, CapabilityStatus, FanReading, FanStatus, HardwareSnapshot, Reading, Sample,
    SensorReading, SpikeReport, ThermalGroup,
};
use core_foundation_sys::array::{
    CFArrayGetCount, CFArrayGetTypeID, CFArrayGetValueAtIndex, CFArrayRef,
};
use core_foundation_sys::base::{CFGetTypeID, CFTypeID, CFTypeRef, kCFAllocatorDefault};
use core_foundation_sys::dictionary::CFDictionaryRef;
use core_foundation_sys::string::{CFStringGetTypeID, CFStringRef};
use io_kit_sys::types::io_connect_t;
use io_kit_sys::{
    IOConnectCallStructMethod, IOServiceClose, IOServiceGetMatchingService, IOServiceMatching,
    IOServiceOpen, kIOMasterPortDefault,
};
use libloading::Library;
use mach2::kern_return::KERN_SUCCESS;
use mach2::traps::mach_task_self;
use std::ffi::{CString, c_void};
use std::mem::offset_of;
use std::time::{Duration, Instant};

// ============================================================================
// AppleSMC ABI (exact 80-byte layout shared by Intel and Apple Silicon)
// ============================================================================

const KERNEL_INDEX_SMC: u32 = 2;
const SMC_CMD_READ_BYTES: u8 = 5;
const SMC_CMD_READ_KEYINFO: u8 = 9;

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
struct SmcKeyDataVers {
    major: u8,
    minor: u8,
    build: u8,
    reserved: [u8; 1],
    release: u16,
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
struct SmcKeyDataPLimitData {
    version: u16,
    length: u16,
    cpu_p_limit: u32,
    gpu_p_limit: u32,
    mem_p_limit: u32,
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
struct SmcKeyDataKeyInfo {
    data_size: u32,
    data_type: u32,
    data_attributes: u8,
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
struct SmcKeyData {
    key: u32,
    vers: SmcKeyDataVers,
    p_limit_data: SmcKeyDataPLimitData,
    key_info: SmcKeyDataKeyInfo,
    result: u8,
    status: u8,
    data8: u8,
    data32: u32,
    bytes: [u8; 32],
}

pub fn fourcc_from_str(key: &str) -> Option<u32> {
    let b = key.as_bytes();
    if b.len() != 4 {
        return None;
    }
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

pub fn fourcc_to_string(v: u32) -> String {
    let bytes = v.to_be_bytes();
    bytes
        .iter()
        .map(|&b| {
            if b.is_ascii_graphic() || b == b' ' {
                b as char
            } else {
                '?'
            }
        })
        .collect()
}

/// Pure SMC value decoder with strict type & length validation.
pub fn decode_smc_value(data_type: &str, data_size: u32, bytes: &[u8]) -> Option<f64> {
    let n = data_size as usize;
    if n == 0 || n > bytes.len() {
        return None;
    }
    match data_type {
        "ui8 " if n >= 1 => Some(bytes[0] as f64),
        "ui16" if n >= 2 => Some(u16::from_be_bytes([bytes[0], bytes[1]]) as f64),
        "ui32" if n >= 4 => {
            Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64)
        }
        "flag" if n >= 1 => Some(if bytes[0] != 0 { 1.0 } else { 0.0 }),
        "sp78" if n >= 2 => {
            let raw = i16::from_be_bytes([bytes[0], bytes[1]]);
            Some(raw as f64 / 256.0)
        }
        "sp87" if n >= 2 => {
            let raw = i16::from_be_bytes([bytes[0], bytes[1]]);
            Some(raw as f64 / 128.0)
        }
        "fpe2" if n >= 2 => {
            let raw = u16::from_be_bytes([bytes[0], bytes[1]]);
            Some(raw as f64 / 4.0)
        }
        "flt " if n >= 4 => {
            let v = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64;
            if v.is_finite() { Some(v) } else { None }
        }
        _ => None,
    }
}

pub struct SmcConnection {
    conn: io_connect_t,
}

impl SmcConnection {
    pub fn open() -> Result<Self, String> {
        let name = CString::new("AppleSMC").unwrap();
        let matching = unsafe { IOServiceMatching(name.as_ptr()) };
        if matching.is_null() {
            return Err("IOServiceMatching(AppleSMC) returned null".into());
        }
        let service = unsafe { IOServiceGetMatchingService(kIOMasterPortDefault, matching) };
        let Some(service_guard) = OwnedIOObject::from_raw(service) else {
            return Err("AppleSMC service not found".into());
        };

        let mut conn: io_connect_t = 0;
        let kr = unsafe { IOServiceOpen(service_guard.raw(), mach_task_self(), 0, &mut conn) };
        if kr != KERN_SUCCESS || conn == 0 {
            return Err(format!("IOServiceOpen(AppleSMC) failed: {kr}"));
        }
        Ok(Self { conn })
    }

    fn call(&self, input: &SmcKeyData, min_out_size: usize) -> Result<SmcKeyData, String> {
        let mut output = SmcKeyData::default();
        let mut out_size = std::mem::size_of::<SmcKeyData>();
        let kr = unsafe {
            IOConnectCallStructMethod(
                self.conn,
                KERNEL_INDEX_SMC,
                input as *const SmcKeyData as *const c_void,
                std::mem::size_of::<SmcKeyData>(),
                &mut output as *mut SmcKeyData as *mut c_void,
                &mut out_size,
            )
        };
        if kr != KERN_SUCCESS {
            return Err(format!("IOConnectCallStructMethod failed: {kr}"));
        }
        if out_size < min_out_size {
            return Err(format!(
                "short SMC response: got {out_size} bytes, expected >= {min_out_size}"
            ));
        }
        if output.result != 0 {
            return Err(format!("SMC result code {}", output.result));
        }
        Ok(output)
    }

    pub fn read_key_probe(&self, key: &str) -> SmcRawProbe {
        let Some(key_code) = fourcc_from_str(key) else {
            return SmcRawProbe {
                key: key.to_string(),
                data_type: String::new(),
                data_size: 0,
                raw_hex: String::new(),
                decoded: None,
                status: "invalid_key".into(),
            };
        };

        let mut info_in = SmcKeyData::default();
        info_in.key = key_code;
        info_in.data8 = SMC_CMD_READ_KEYINFO;

        let min_keyinfo_len = offset_of!(SmcKeyData, status) + 1;
        let info_out = match self.call(&info_in, min_keyinfo_len) {
            Ok(out) => out,
            Err(e) => {
                return SmcRawProbe {
                    key: key.to_string(),
                    data_type: String::new(),
                    data_size: 0,
                    raw_hex: String::new(),
                    decoded: None,
                    status: e,
                };
            }
        };

        let data_size = info_out.key_info.data_size;
        let data_type = fourcc_to_string(info_out.key_info.data_type);
        if data_size == 0 || data_size > 32 {
            return SmcRawProbe {
                key: key.to_string(),
                data_type,
                data_size,
                raw_hex: String::new(),
                decoded: None,
                status: "invalid_data_size".into(),
            };
        }

        let mut read_in = SmcKeyData::default();
        read_in.key = key_code;
        read_in.key_info.data_size = data_size;
        read_in.data8 = SMC_CMD_READ_BYTES;

        let min_read_len = offset_of!(SmcKeyData, bytes) + data_size as usize;
        match self.call(&read_in, min_read_len) {
            Ok(read_out) => {
                let slice = &read_out.bytes[..(data_size as usize)];
                let raw_hex = slice
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                let decoded = decode_smc_value(&data_type, data_size, slice);
                SmcRawProbe {
                    key: key.to_string(),
                    data_type,
                    data_size,
                    raw_hex,
                    decoded,
                    status: "ok".into(),
                }
            }
            Err(e) => SmcRawProbe {
                key: key.to_string(),
                data_type,
                data_size,
                raw_hex: String::new(),
                decoded: None,
                status: e,
            },
        }
    }
}

impl Drop for SmcConnection {
    fn drop(&mut self) {
        if self.conn != 0 {
            unsafe {
                let _ = IOServiceClose(self.conn);
            }
        }
    }
}

// ============================================================================
// Thermal classification & fanless model recognition
// ============================================================================

pub fn classify_iohid_sensor(label: &str) -> ThermalGroup {
    let l = label.to_ascii_lowercase();
    if l.contains("nand") || l.contains("ssd") {
        ThermalGroup::Storage
    } else if l.contains("gpu") || l.contains("g die") || l.contains("tg") {
        ThermalGroup::Gpu
    } else if l.contains("tdie") || l.contains("cpu") || l.contains("soc") || l.contains("pacc") || l.contains("eacc") {
        ThermalGroup::Cpu
    } else if l.contains("batt") || l.contains("gas gauge") {
        ThermalGroup::Battery
    } else if l.contains("dram") || l.contains("mem") {
        ThermalGroup::Memory
    } else if l.contains("pmu") || l.contains("airflow") || l.contains("palm") || l.contains("skin") {
        ThermalGroup::System
    } else {
        ThermalGroup::Other
    }
}

/// Validates an SMC `FNum` decoded value as an exact non-negative integer in `0..=8`.
fn parse_valid_fan_count(val: f64) -> Option<u32> {
    if val.is_finite() && (0.0..=8.0).contains(&val) && val.fract() == 0.0 {
        Some(val as u32)
    } else {
        None
    }
}

/// Known fanless Apple Silicon MacBook Air model identifiers (where SMC omits `FNum` instead of returning 0).
fn is_known_fanless_model(model: &str) -> bool {
    matches!(
        model,
        "MacBookAir10,1" // M1 Air
            | "Mac14,2"   // M2 Air 13"
            | "Mac14,15"  // M2 Air 15"
            | "Mac15,12"  // M3 Air 13"
            | "Mac15,13"  // M3 Air 15"
            | "Mac16,12"  // M4 Air 13"
            | "Mac16,13"  // M4 Air 15"
    )
}

// ============================================================================
// Private IOHIDEventSystem temperature client via libloading (reuses client & services)
// ============================================================================

type IOHIDEventSystemClientCreateFn = unsafe extern "C" fn(allocator: CFTypeRef) -> CFTypeRef;
type IOHIDEventSystemClientSetMatchingFn =
    unsafe extern "C" fn(client: CFTypeRef, matching: CFDictionaryRef);
type IOHIDEventSystemClientCopyServicesFn = unsafe extern "C" fn(client: CFTypeRef) -> CFArrayRef;
type IOHIDServiceClientCopyPropertyFn =
    unsafe extern "C" fn(service: CFTypeRef, key: CFStringRef) -> CFTypeRef;
type IOHIDServiceClientCopyEventFn =
    unsafe extern "C" fn(service: CFTypeRef, event_type: i64, matching: i32, options: i64) -> CFTypeRef;
type IOHIDEventGetFloatValueFn = unsafe extern "C" fn(event: CFTypeRef, field: u32) -> f64;
type IOHIDGetTypeIDFn = unsafe extern "C" fn() -> CFTypeID;

const K_IOHID_EVENT_TYPE_TEMPERATURE: i64 = 15;
const K_IOHID_EVENT_FIELD_TEMPERATURE_LEVEL: u32 = 15 << 16;

struct IohidLib {
    _lib: Library,
    create: IOHIDEventSystemClientCreateFn,
    set_matching: IOHIDEventSystemClientSetMatchingFn,
    copy_services: IOHIDEventSystemClientCopyServicesFn,
    copy_property: IOHIDServiceClientCopyPropertyFn,
    copy_event: IOHIDServiceClientCopyEventFn,
    get_float_value: IOHIDEventGetFloatValueFn,
    service_get_type_id: IOHIDGetTypeIDFn,
    event_get_type_id: IOHIDGetTypeIDFn,
}

impl IohidLib {
    fn load() -> Result<Self, String> {
        unsafe {
            let lib = Library::new("/System/Library/Frameworks/IOKit.framework/IOKit")
                .map_err(|e| format!("dlopen IOKit failed: {e}"))?;
            let create = *lib
                .get::<IOHIDEventSystemClientCreateFn>(b"IOHIDEventSystemClientCreate\0")
                .map_err(|e| format!("missing IOHIDEventSystemClientCreate: {e}"))?;
            let set_matching = *lib
                .get::<IOHIDEventSystemClientSetMatchingFn>(b"IOHIDEventSystemClientSetMatching\0")
                .map_err(|e| format!("missing IOHIDEventSystemClientSetMatching: {e}"))?;
            let copy_services = *lib
                .get::<IOHIDEventSystemClientCopyServicesFn>(b"IOHIDEventSystemClientCopyServices\0")
                .map_err(|e| format!("missing IOHIDEventSystemClientCopyServices: {e}"))?;
            let copy_property = *lib
                .get::<IOHIDServiceClientCopyPropertyFn>(b"IOHIDServiceClientCopyProperty\0")
                .map_err(|e| format!("missing IOHIDServiceClientCopyProperty: {e}"))?;
            let copy_event = *lib
                .get::<IOHIDServiceClientCopyEventFn>(b"IOHIDServiceClientCopyEvent\0")
                .map_err(|e| format!("missing IOHIDServiceClientCopyEvent: {e}"))?;
            let get_float_value = *lib
                .get::<IOHIDEventGetFloatValueFn>(b"IOHIDEventGetFloatValue\0")
                .map_err(|e| format!("missing IOHIDEventGetFloatValue: {e}"))?;
            let service_get_type_id = *lib
                .get::<IOHIDGetTypeIDFn>(b"IOHIDServiceClientGetTypeID\0")
                .map_err(|e| format!("missing IOHIDServiceClientGetTypeID: {e}"))?;
            let event_get_type_id = *lib
                .get::<IOHIDGetTypeIDFn>(b"IOHIDEventGetTypeID\0")
                .map_err(|e| format!("missing IOHIDEventGetTypeID: {e}"))?;
            Ok(Self {
                _lib: lib,
                create,
                set_matching,
                copy_services,
                copy_property,
                copy_event,
                get_float_value,
                service_get_type_id,
                event_get_type_id,
            })
        }
    }
}

struct IohidClient {
    services: Option<OwnedCF>,
    labels: Vec<String>,
    client: Option<OwnedCF>,
    lib: IohidLib,
}

impl IohidClient {
    fn new() -> Result<Self, String> {
        let lib = IohidLib::load()?;
        let mut this = Self {
            services: None,
            labels: Vec::new(),
            client: None,
            lib,
        };
        this.refresh_services()?;
        Ok(this)
    }

    fn refresh_services(&mut self) -> Result<(), String> {
        self.services = None;
        self.labels.clear();
        self.client = None;

        let client = unsafe { OwnedCF::from_raw((self.lib.create)(kCFAllocatorDefault)) }
            .ok_or_else(|| "IOHIDEventSystemClientCreate returned null".to_string())?;
        let matching = cf_create_i32_matching_dict(&[
            ("PrimaryUsagePage", 0xff00),
            ("PrimaryUsage", 5),
        ])
        .ok_or_else(|| "failed to build IOHID matching dict".to_string())?;

        unsafe {
            (self.lib.set_matching)(client.as_ptr(), matching.as_ptr() as CFDictionaryRef);
        }

        let services_raw = unsafe { (self.lib.copy_services)(client.as_ptr()) as CFTypeRef };
        let services = if services_raw.is_null() {
            None
        } else {
            let owned = unsafe { OwnedCF::from_raw(services_raw) };
            if let Some(ref s) = owned {
                if unsafe { CFGetTypeID(s.as_ptr()) != CFArrayGetTypeID() } {
                    return Err("IOHIDEventSystemClientCopyServices did not return CFArray".into());
                }
            }
            owned
        };

        let mut labels = Vec::new();
        if let Some(ref arr) = services {
            let product_key = cf_string_from_str("Product");
            let svc_type_id = unsafe { (self.lib.service_get_type_id)() };
            let count = unsafe { CFArrayGetCount(arr.as_ptr() as CFArrayRef) };
            labels.reserve(count.max(0) as usize);
            for i in 0..count {
                let svc =
                    unsafe { CFArrayGetValueAtIndex(arr.as_ptr() as CFArrayRef, i) as CFTypeRef };
                let label = if !svc.is_null() && unsafe { CFGetTypeID(svc) == svc_type_id } {
                    product_key.as_ref().and_then(|pk| unsafe {
                        OwnedCF::from_raw((self.lib.copy_property)(
                            svc,
                            pk.as_ptr() as CFStringRef,
                        ))
                        .and_then(|cf| {
                            if CFGetTypeID(cf.as_ptr()) == CFStringGetTypeID() {
                                cf_string_to_rust(cf.as_ptr() as CFStringRef)
                            } else {
                                None
                            }
                        })
                    })
                } else {
                    None
                }
                .unwrap_or_else(|| format!("IOHID Sensor {i}"));
                labels.push(label);
            }
        }

        self.client = Some(client);
        self.services = services;
        self.labels = labels;
        Ok(())
    }

    fn read_temperatures(
        &mut self,
        force_refresh: bool,
        min_valid_c: f64,
    ) -> Result<Vec<SensorReading>, String> {
        if force_refresh || self.client.is_none() {
            self.refresh_services()?;
        }

        let Some(ref arr) = self.services else {
            return Ok(Vec::new());
        };
        let svc_type_id = unsafe { (self.lib.service_get_type_id)() };
        let event_type_id = unsafe { (self.lib.event_get_type_id)() };
        let count = unsafe { CFArrayGetCount(arr.as_ptr() as CFArrayRef) };
        let mut out = Vec::new();
        for i in 0..count {
            let svc = unsafe { CFArrayGetValueAtIndex(arr.as_ptr() as CFArrayRef, i) as CFTypeRef };
            if svc.is_null() || unsafe { CFGetTypeID(svc) != svc_type_id } {
                continue;
            }
            let Some(event) = (unsafe {
                OwnedCF::from_raw((self.lib.copy_event)(
                    svc,
                    K_IOHID_EVENT_TYPE_TEMPERATURE,
                    0,
                    0,
                ))
            }) else {
                continue;
            };
            if unsafe { CFGetTypeID(event.as_ptr()) != event_type_id } {
                continue;
            }
            let temp = unsafe {
                (self.lib.get_float_value)(event.as_ptr(), K_IOHID_EVENT_FIELD_TEMPERATURE_LEVEL)
            };
            if temp.is_finite() && temp >= min_valid_c && temp < 140.0 {
                let label = self
                    .labels
                    .get(i as usize)
                    .cloned()
                    .unwrap_or_else(|| format!("IOHID Sensor {i}"));
                let group = classify_iohid_sensor(&label);
                out.push(SensorReading {
                    key: label.clone(),
                    label,
                    group,
                    value: temp,
                    unit: "C".into(),
                    source: "iohid:temperature".into(),
                });
            }
        }
        out.sort_by(|a, b| a.group.cmp(&b.group).then_with(|| a.label.cmp(&b.label)));
        Ok(out)
    }
}

// ============================================================================
// Curated SMC candidate keys (grouped for Overview + Hardware detail)
// ============================================================================

const SMC_TEMP_CANDIDATES: &[(&str, &str, ThermalGroup)] = &[
    ("TC0P", "CPU Proximity", ThermalGroup::Cpu),
    ("TC0D", "CPU Die", ThermalGroup::Cpu),
    ("TC0E", "CPU Core E", ThermalGroup::Cpu),
    ("TC0F", "CPU Core F", ThermalGroup::Cpu),
    ("TG0P", "GPU Proximity", ThermalGroup::Gpu),
    ("TG0D", "GPU Die", ThermalGroup::Gpu),
    ("Tm0P", "Memory Proximity", ThermalGroup::Memory),
    ("TB0T", "Battery Thermal", ThermalGroup::Battery),
    ("Ts0P", "Palm Rest", ThermalGroup::System),
    ("Tp01", "SoC Die 1", ThermalGroup::Cpu),
    ("Tp05", "SoC Die 2", ThermalGroup::Cpu),
    ("Tp09", "SoC Die 3", ThermalGroup::Cpu),
    ("Tg05", "GPU Thermal", ThermalGroup::Gpu),
    ("TaLP", "Airflow Left", ThermalGroup::System),
    ("TaRF", "Airflow Right", ThermalGroup::System),
];

const SMC_POWER_CANDIDATES: &[(&str, &str, ThermalGroup)] = &[
    ("PSTR", "System Total Power", ThermalGroup::System),
    ("PDTR", "DC In Power", ThermalGroup::System),
    ("PCPC", "CPU Package Power", ThermalGroup::Cpu),
    ("PCPG", "GPU Package Power", ThermalGroup::Gpu),
    ("PC0R", "CPU Rail Power", ThermalGroup::Cpu),
];

pub fn run_spike_report() -> SpikeReport {
    let smc_start = Instant::now();
    let (smc_available, smc_detail, smc_probes) = match SmcConnection::open() {
        Ok(conn) => {
            let mut probes = Vec::new();
            let fnum = conn.read_key_probe("FNum");
            let fan_count = fnum.decoded.and_then(parse_valid_fan_count).unwrap_or(0);
            probes.push(fnum);

            for i in 0..fan_count {
                for suffix in ["Ac", "Mn", "Mx"] {
                    probes.push(conn.read_key_probe(&format!("F{i}{suffix}")));
                }
            }
            for (k, _, _) in SMC_TEMP_CANDIDATES {
                probes.push(conn.read_key_probe(k));
            }
            for (k, _, _) in SMC_POWER_CANDIDATES {
                probes.push(conn.read_key_probe(k));
            }
            let ok_count = probes.iter().filter(|p| p.status == "ok").count();
            (
                true,
                format!(
                    "AppleSMC opened; {ok_count}/{} curated keys readable",
                    probes.len()
                ),
                probes,
            )
        }
        Err(e) => (false, e, Vec::new()),
    };
    let smc_elapsed_ms = smc_start.elapsed().as_millis() as u64;

    // Diagnostic dump preserves raw negative/uncalibrated sensors (-20..140 C) for inspection
    let iohid = match IohidClient::new() {
        Ok(mut client) => match client.read_temperatures(false, -20.0) {
            Ok(sensors) => IohidProbe {
                available: !sensors.is_empty(),
                detail: if sensors.is_empty() {
                    "IOHID symbols loaded, 0 temperature services (expected on Intel Mac)".into()
                } else {
                    format!("IOHID loaded {} temperature sensors", sensors.len())
                },
                sensors,
            },
            Err(e) => IohidProbe {
                available: false,
                detail: e,
                sensors: Vec::new(),
            },
        },
        Err(e) => IohidProbe {
            available: false,
            detail: e,
            sensors: Vec::new(),
        },
    };

    let ioreport = probe_ioreport_live(Duration::from_millis(250));
    let gpu_devices = read_gpu_devices().unwrap_or_default();
    let smart_probes = query_nvme_smart_all().devices;

    SpikeReport {
        arch: host_arch(),
        os_version: os_version(),
        smc_available,
        smc_detail,
        smc_elapsed_ms,
        smc_probes,
        iohid,
        ioreport,
        gpu_devices,
        smart_probes,
    }
}

// ============================================================================
// Runtime HardwareSampler (independent SMC throttle & persistent IOHID client)
// ============================================================================

struct CachedFanMeta {
    index: u32,
    min_rpm: Option<f64>,
    max_rpm: Option<f64>,
}

pub struct HardwareSampler {
    sleep_detector: SleepDetector,
    hw_model: String,
    smc: Option<SmcConnection>,
    smc_error: Option<String>,
    fan_count: Option<u32>,
    fan_meta: Vec<CachedFanMeta>,
    active_temp_keys: Vec<(&'static str, &'static str, ThermalGroup)>,
    active_power_keys: Vec<(&'static str, &'static str, ThermalGroup)>,
    cached_fans: Vec<FanReading>,
    cached_smc_temps: Vec<SensorReading>,
    cached_smc_power: Vec<SensorReading>,
    last_smc_poll: Option<Instant>,
    smc_min_interval: Duration,
    iohid: Option<IohidClient>,
    iohid_detail: String,
    ioreport_status: (bool, String),
    last_sample: Option<Sample<HardwareSnapshot>>,
}

impl HardwareSampler {
    pub fn new(ioreport_status: (bool, String)) -> Self {
        let hw_model = read_sysctl_string("hw.model").unwrap_or_default();
        let (smc, smc_error) = match SmcConnection::open() {
            Ok(c) => (Some(c), None),
            Err(e) => (None, Some(e)),
        };

        let mut fan_count = None;
        let mut fan_meta = Vec::new();
        let mut active_temp_keys = Vec::new();
        let mut active_power_keys = Vec::new();

        if let Some(ref conn) = smc {
            let fnum = conn.read_key_probe("FNum");
            if fnum.status == "ok" {
                if let Some(count) = fnum.decoded.and_then(parse_valid_fan_count) {
                    fan_count = Some(count);
                    for i in 0..count {
                        let min_rpm = conn.read_key_probe(&format!("F{i}Mn")).decoded;
                        let max_rpm = conn.read_key_probe(&format!("F{i}Mx")).decoded;
                        fan_meta.push(CachedFanMeta {
                            index: i,
                            min_rpm,
                            max_rpm,
                        });
                    }
                }
            }

            for &(k, label, grp) in SMC_TEMP_CANDIDATES {
                let p = conn.read_key_probe(k);
                if p.status == "ok" {
                    if let Some(v) = p.decoded {
                        if v >= 0.0 && v < 140.0 {
                            active_temp_keys.push((k, label, grp));
                        }
                    }
                }
            }
            for &(k, label, grp) in SMC_POWER_CANDIDATES {
                let p = conn.read_key_probe(k);
                if p.status == "ok" {
                    if let Some(v) = p.decoded {
                        if v >= 0.0 && v < 500.0 {
                            active_power_keys.push((k, label, grp));
                        }
                    }
                }
            }
        }

        let (iohid, iohid_detail) = match IohidClient::new() {
            Ok(client) => (Some(client), "IOHID client initialized".to_string()),
            Err(e) => (None, e),
        };

        Self {
            sleep_detector: SleepDetector::new(),
            hw_model,
            smc,
            smc_error,
            fan_count,
            fan_meta,
            active_temp_keys,
            active_power_keys,
            cached_fans: Vec::new(),
            cached_smc_temps: Vec::new(),
            cached_smc_power: Vec::new(),
            last_smc_poll: None,
            smc_min_interval: Duration::from_secs(4),
            iohid,
            iohid_detail,
            ioreport_status,
            last_sample: None,
        }
    }

    pub fn sample(&mut self) -> Reading<HardwareSnapshot> {
        let slept = self.sleep_detector.slept_since_last_check();
        let now = Instant::now();
        let mut updated = false;

        let should_poll_smc = slept
            || self
                .last_smc_poll
                .map(|t| now.saturating_duration_since(t) >= self.smc_min_interval)
                .unwrap_or(true);

        if should_poll_smc {
            if let Some(ref conn) = self.smc {
                self.last_smc_poll = Some(now);
                updated = true;

                self.cached_fans.clear();
                for fm in &self.fan_meta {
                    let cur = conn
                        .read_key_probe(&format!("F{}Ac", fm.index))
                        .decoded
                        .filter(|v| v.is_finite() && *v >= 0.0);
                    self.cached_fans.push(FanReading {
                        index: fm.index,
                        current_rpm: cur,
                        min_rpm: fm.min_rpm,
                        max_rpm: fm.max_rpm,
                    });
                }

                self.cached_smc_temps.clear();
                for &(k, label, grp) in &self.active_temp_keys {
                    let p = conn.read_key_probe(k);
                    if p.status == "ok" {
                        if let Some(v) = p.decoded {
                            if v >= 0.0 && v < 140.0 {
                                self.cached_smc_temps.push(SensorReading {
                                    key: k.to_string(),
                                    label: label.to_string(),
                                    group: grp,
                                    value: v,
                                    unit: "C".into(),
                                    source: "smc".into(),
                                });
                            }
                        }
                    }
                }

                self.cached_smc_power.clear();
                for &(k, label, grp) in &self.active_power_keys {
                    let p = conn.read_key_probe(k);
                    if p.status == "ok" {
                        if let Some(v) = p.decoded {
                            if v >= 0.0 && v < 500.0 {
                                self.cached_smc_power.push(SensorReading {
                                    key: k.to_string(),
                                    label: label.to_string(),
                                    group: grp,
                                    value: v,
                                    unit: "W".into(),
                                    source: "smc".into(),
                                });
                            }
                        }
                    }
                }
            }
        }

        // Runtime TUI filters out negative/uncalibrated IOHID channels (<0C, e.g. MBA M2 `PMU tdev1 = -1.6C`)
        let mut iohid_temps = Vec::new();
        if let Some(ref mut client) = self.iohid {
            match client.read_temperatures(slept, 0.0) {
                Ok(temps) => {
                    if !temps.is_empty() {
                        updated = true;
                        iohid_temps = temps;
                    }
                }
                Err(_) => {
                    if let Ok(temps) = client.read_temperatures(true, 0.0) {
                        if !temps.is_empty() {
                            updated = true;
                            iohid_temps = temps;
                        }
                    }
                }
            }
        }

        if !updated {
            if let Some(ref prev) = self.last_sample {
                return Reading::Valid(prev.clone());
            }
        }

        let fan_status = match self.fan_count {
            Some(0) => FanStatus::Fanless {
                verified_by: "SMC FNum=0".into(),
            },
            Some(_) => FanStatus::Fans {
                fans: self.cached_fans.clone(),
            },
            None if self.smc.is_some() && is_known_fanless_model(&self.hw_model) => {
                FanStatus::Fanless {
                    verified_by: format!("inferred: {} (SMC FNum absent)", self.hw_model),
                }
            }
            None => FanStatus::Unavailable {
                reason: self
                    .smc_error
                    .clone()
                    .unwrap_or_else(|| "SMC FNum unreadable or absent".into()),
            },
        };

        let iohid_count = iohid_temps.len();
        let mut temperatures = self.cached_smc_temps.clone();
        temperatures.extend(iohid_temps);
        temperatures.sort_by(|a, b| a.group.cmp(&b.group).then_with(|| a.label.cmp(&b.label)));

        let capabilities = vec![
            CapabilityEntry {
                domain: "AppleSMC".into(),
                status: if self.smc.is_some() {
                    CapabilityStatus::Available
                } else {
                    CapabilityStatus::Unavailable
                },
                source: "iokit:AppleSMC".into(),
                detail: self.smc_error.clone().unwrap_or_else(|| {
                    format!(
                        "fans={:?}, temp_keys={}, power_keys={}",
                        self.fan_count,
                        self.active_temp_keys.len(),
                        self.active_power_keys.len()
                    )
                }),
            },
            CapabilityEntry {
                domain: "IOHID Temperature".into(),
                status: if iohid_count > 0 {
                    CapabilityStatus::Available
                } else if self.iohid.is_some() {
                    CapabilityStatus::Degraded
                } else {
                    CapabilityStatus::Unavailable
                },
                source: "dlopen:IOKit/IOHIDEventSystem".into(),
                detail: if iohid_count > 0 {
                    format!("{iohid_count} sensors active (filtered >=0C)")
                } else {
                    format!("{} (0 sensors on this host)", self.iohid_detail)
                },
            },
            CapabilityEntry {
                domain: "IOReport SoC".into(),
                status: if self.ioreport_status.0 {
                    CapabilityStatus::Available
                } else {
                    CapabilityStatus::Unavailable
                },
                source: "dlopen:libIOReport.dylib".into(),
                detail: self.ioreport_status.1.clone(),
            },
        ];

        let snap = HardwareSnapshot {
            fan_status,
            temperatures,
            power_sensors: self.cached_smc_power.clone(),
            capabilities,
        };
        let sample = Sample::now(snap, None, "hardware:smc+iohid");
        self.last_sample = Some(sample.clone());
        Reading::Valid(sample)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smc_key_data_abi_layout_is_exact() {
        assert_eq!(std::mem::size_of::<SmcKeyData>(), 80);
        assert_eq!(offset_of!(SmcKeyData, key), 0);
        assert_eq!(offset_of!(SmcKeyData, vers), 4);
        assert_eq!(offset_of!(SmcKeyData, p_limit_data), 12);
        assert_eq!(offset_of!(SmcKeyData, key_info), 28);
        assert_eq!(offset_of!(SmcKeyData, result), 40);
        assert_eq!(offset_of!(SmcKeyData, status), 41);
        assert_eq!(offset_of!(SmcKeyData, data8), 42);
        assert_eq!(offset_of!(SmcKeyData, data32), 44);
        assert_eq!(offset_of!(SmcKeyData, bytes), 48);
    }

    #[test]
    fn smc_decoders_handle_sp78_sp87_fpe2_flt_and_ui() {
        assert_eq!(decode_smc_value("sp78", 2, &[0x2d, 0x80]), Some(45.5));
        assert_eq!(decode_smc_value("sp78", 2, &[0xff, 0x00]), Some(-1.0));
        assert_eq!(
            decode_smc_value("sp87", 2, &[0x16, 0xe7]),
            Some(5863.0 / 128.0)
        );
        assert_eq!(decode_smc_value("fpe2", 2, &[0x1f, 0x40]), Some(2000.0));
        let b = 12.5f32.to_le_bytes();
        assert_eq!(decode_smc_value("flt ", 4, &b), Some(12.5));
        assert_eq!(decode_smc_value("ui8 ", 1, &[2]), Some(2.0));
        assert_eq!(decode_smc_value("sp78", 1, &[0x2d]), None);
    }

    #[test]
    fn thermal_sensor_classifier_and_fanless_models() {
        assert_eq!(classify_iohid_sensor("NAND CH0 temp"), ThermalGroup::Storage);
        assert_eq!(classify_iohid_sensor("PMU tdie1"), ThermalGroup::Cpu);
        assert_eq!(classify_iohid_sensor("PMU tdev2"), ThermalGroup::System);
        assert!(is_known_fanless_model("Mac14,2"));
        assert!(!is_known_fanless_model("Mac16,10"));
        assert_eq!(parse_valid_fan_count(0.0), Some(0));
        assert_eq!(parse_valid_fan_count(2.0), Some(2));
        assert_eq!(parse_valid_fan_count(-1.0), None);
        assert_eq!(parse_valid_fan_count(1.0000005), None);
    }
}
