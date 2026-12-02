use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerSourceKind {
    AcPower,
    Battery,
    Ups,
    Unknown,
}

impl PowerSourceKind {
    pub fn label(&self) -> &'static str {
        match self {
            PowerSourceKind::AcPower => "AC Power",
            PowerSourceKind::Battery => "Battery",
            PowerSourceKind::Ups => "UPS",
            PowerSourceKind::Unknown => "Unknown",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PowerSnapshot {
    pub has_internal_battery: bool,
    pub power_source: PowerSourceKind,
    pub charge_pct: Option<f64>,
    pub is_charging: Option<bool>,
    pub is_charged: Option<bool>,
    pub time_remaining_mins: Option<i64>,
    pub voltage_v: Option<f64>,
    pub amperage_a: Option<f64>,
    /// Positive = charging net power into battery, Negative = discharging net power out of battery
    pub battery_net_power_w: Option<f64>,
    pub cycle_count: Option<u32>,
    /// Only computed when raw max capacity and design capacity share the same mAh basis
    pub health_pct: Option<f64>,
    pub battery_temp_c: Option<f64>,
    pub adapter_rated_watts: Option<f64>,
    /// Real-time wall/system input power from `PowerTelemetryData.SystemPowerIn` (distinct from adapter rating & battery net power)
    pub system_input_power_w: Option<f64>,
    /// Real-time system load from `PowerTelemetryData.SystemLoad`
    pub system_load_power_w: Option<f64>,
    pub system_input_voltage_v: Option<f64>,
    pub system_input_current_a: Option<f64>,
}
