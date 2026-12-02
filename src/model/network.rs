use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InterfaceKind {
    Physical,
    VpnTunnel,
    Bridge,
    Loopback,
    Other,
}

impl InterfaceKind {
    pub fn classify(name: &str, is_loopback: bool) -> Self {
        if is_loopback || name.starts_with("lo") {
            InterfaceKind::Loopback
        } else if name.starts_with("utun")
            || name.starts_with("tun")
            || name.starts_with("tap")
            || name.starts_with("ipsec")
            || name.starts_with("ppp")
            || name.starts_with("wg")
        {
            InterfaceKind::VpnTunnel
        } else if name.starts_with("bridge") || name.starts_with("vmenet") {
            InterfaceKind::Bridge
        } else if name.starts_with("en") {
            InterfaceKind::Physical
        } else {
            InterfaceKind::Other
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            InterfaceKind::Physical => "Physical",
            InterfaceKind::VpnTunnel => "Tunnel",
            InterfaceKind::Bridge => "Bridge",
            InterfaceKind::Loopback => "Loopback",
            InterfaceKind::Other => "Other",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct InterfaceStats {
    pub name: String,
    pub kind: InterfaceKind,
    pub is_up: bool,
    pub is_running: bool,
    pub ipv4: Option<String>,
    pub rx_bytes_per_sec: Option<f64>,
    pub tx_bytes_per_sec: Option<f64>,
    pub rx_packets_per_sec: Option<f64>,
    pub tx_packets_per_sec: Option<f64>,
    pub total_rx_bytes: u64,
    pub total_tx_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct WifiLinkInfo {
    pub interface_name: String,
    pub power_on: bool,
    pub associated: bool,
    pub rssi_dbm: Option<i64>,
    pub noise_dbm: Option<i64>,
    pub snr_db: Option<i64>,
    /// Transmit link rate in Mbps (distinct from interface throughput in B/s)
    pub tx_rate_mbps: Option<f64>,
    pub channel_number: Option<i64>,
    pub band: Option<String>,
    pub channel_width_mhz: Option<u32>,
    pub phy_mode: Option<String>,
    /// Optional SSID for local interactive TUI only if OS returns it without requesting location authorization.
    /// Omitted from all serialized JSON outputs (`--once --json`, `--dump-sensors --json`) for privacy.
    #[serde(skip_serializing)]
    pub ssid: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NetworkSnapshot {
    /// Sum across active Physical (`en*`) interfaces only, excluding tunnels/bridges/loopback to prevent double-counting.
    pub physical_rx_bytes_per_sec: Option<f64>,
    pub physical_tx_bytes_per_sec: Option<f64>,
    pub primary_interface: Option<String>,
    pub primary_ipv4: Option<String>,
    pub default_gateway: Option<String>,
    pub tcp_sockets: Option<u64>,
    pub udp_sockets: Option<u64>,
    pub interfaces: Vec<InterfaceStats>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wifi_link_info_json_omits_ssid() {
        let info = WifiLinkInfo {
            interface_name: "en0".into(),
            power_on: true,
            associated: true,
            rssi_dbm: Some(-45),
            noise_dbm: Some(-90),
            snr_db: Some(45),
            tx_rate_mbps: Some(866.0),
            channel_number: Some(149),
            band: Some("5 GHz".into()),
            channel_width_mhz: Some(80),
            phy_mode: Some("802.11ac".into()),
            ssid: Some("SensitiveNetworkName".into()),
        };
        let json = serde_json::to_string(&info).unwrap();
        assert!(!json.contains("SensitiveNetworkName"));
        assert!(!json.contains("\"ssid\""));
    }
}
