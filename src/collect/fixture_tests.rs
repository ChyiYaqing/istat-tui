use crate::collect::smart::parse_nvme_smart_log;
use crate::collect::spike::decode_smc_value;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct FixtureBundle {
    smc_vectors: Vec<SmcVector>,
    nvme_smart_vectors: Vec<NvmeSmartVector>,
}

#[derive(Debug, Deserialize)]
struct SmcVector {
    host: String,
    key: String,
    data_type: String,
    data_size: u32,
    raw_hex: String,
    expected: f64,
    tol: f64,
}

#[derive(Debug, Deserialize)]
struct NvmeSmartVector {
    host: String,
    critical_warning: u8,
    temp_kelvin: u16,
    available_spare_pct: u8,
    available_spare_threshold_pct: u8,
    percentage_used: u8,
    data_units_read: u128,
    data_units_written: u128,
    power_cycles: u128,
    power_on_hours: u128,
    unsafe_shutdowns: u128,
    media_errors: u128,
    error_log_entries: u128,
}

fn parse_hex_bytes(s: &str) -> Vec<u8> {
    s.split_whitespace()
        .map(|tok| u8::from_str_radix(tok, 16).expect("valid hex byte"))
        .collect()
}

#[test]
fn replay_sanitized_three_machine_smc_fixtures() {
    let raw = include_str!("../../fixtures/real_machines_sanitized.json");
    let bundle: FixtureBundle = serde_json::from_str(raw).expect("valid fixture json");
    assert!(bundle.smc_vectors.len() >= 15);

    for v in &bundle.smc_vectors {
        let bytes = parse_hex_bytes(&v.raw_hex);
        let decoded = decode_smc_value(&v.data_type, v.data_size, &bytes)
            .unwrap_or_else(|| panic!("failed to decode {} {} ({})", v.host, v.key, v.data_type));
        assert!(
            (decoded - v.expected).abs() <= v.tol,
            "{} {}: decoded={} expected={} tol={}",
            v.host,
            v.key,
            decoded,
            v.expected,
            v.tol
        );
    }
}

#[test]
fn replay_sanitized_three_machine_nvme_smart_fixtures() {
    let raw = include_str!("../../fixtures/real_machines_sanitized.json");
    let bundle: FixtureBundle = serde_json::from_str(raw).expect("valid fixture json");
    assert_eq!(bundle.nvme_smart_vectors.len(), 3);

    for v in &bundle.nvme_smart_vectors {
        let mut buf = [0u8; 512];
        buf[0] = v.critical_warning;
        buf[1..3].copy_from_slice(&v.temp_kelvin.to_le_bytes());
        buf[3] = v.available_spare_pct;
        buf[4] = v.available_spare_threshold_pct;
        buf[5] = v.percentage_used;
        buf[32..48].copy_from_slice(&v.data_units_read.to_le_bytes());
        buf[48..64].copy_from_slice(&v.data_units_written.to_le_bytes());
        buf[112..128].copy_from_slice(&v.power_cycles.to_le_bytes());
        buf[128..144].copy_from_slice(&v.power_on_hours.to_le_bytes());
        buf[144..160].copy_from_slice(&v.unsafe_shutdowns.to_le_bytes());
        buf[160..176].copy_from_slice(&v.media_errors.to_le_bytes());
        buf[176..192].copy_from_slice(&v.error_log_entries.to_le_bytes());

        let parsed = parse_nvme_smart_log(&buf);
        assert_eq!(parsed.critical_warning, v.critical_warning, "{}", v.host);
        let expected_c = v.temp_kelvin as f64 - 273.15;
        assert!(
            (parsed.temperature_c.unwrap() - expected_c).abs() < 1e-6,
            "{}",
            v.host
        );
        assert_eq!(parsed.available_spare_pct, v.available_spare_pct);
        assert_eq!(
            parsed.available_spare_threshold_pct,
            v.available_spare_threshold_pct
        );
        assert_eq!(parsed.percentage_used, v.percentage_used);
        assert_eq!(parsed.data_read_bytes, v.data_units_read.checked_mul(512_000));
        assert_eq!(
            parsed.data_written_bytes,
            v.data_units_written.checked_mul(512_000)
        );
        assert_eq!(parsed.power_cycles, v.power_cycles);
        assert_eq!(parsed.power_on_hours, v.power_on_hours);
        assert_eq!(parsed.unsafe_shutdowns, v.unsafe_shutdowns);
        assert_eq!(parsed.media_errors, v.media_errors);
        assert_eq!(parsed.error_log_entries, v.error_log_entries);
    }
}
