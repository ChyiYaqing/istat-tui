#[cfg(feature = "wifi")]
use crate::model::Sample;
use crate::model::{Reading, UnavailableReason, WifiLinkInfo};

pub struct CoreWlanWifiSampler;

impl CoreWlanWifiSampler {
    pub fn new() -> Self {
        Self
    }

    pub fn sample(&self) -> Reading<WifiLinkInfo> {
        #[cfg(feature = "wifi")]
        {
            sample_corewlan()
        }
        #[cfg(not(feature = "wifi"))]
        {
            Reading::Unavailable {
                reason: UnavailableReason::Unsupported("built without wifi feature".into()),
            }
        }
    }
}

#[cfg(feature = "wifi")]
fn sample_corewlan() -> Reading<WifiLinkInfo> {
    objc2::rc::autoreleasepool(|_| sample_corewlan_inner())
}

#[cfg(feature = "wifi")]
fn sample_corewlan_inner() -> Reading<WifiLinkInfo> {
    use objc2_core_wlan::{CWChannelBand, CWChannelWidth, CWPHYMode, CWWiFiClient};

    let client = unsafe { CWWiFiClient::sharedWiFiClient() };
    let iface = unsafe { client.interface() };
    let Some(iface) = iface else {
        return Reading::Unavailable {
            reason: UnavailableReason::HardwareMissing,
        };
    };

    let interface_name = unsafe { iface.interfaceName() }
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "en0".to_string());

    let power_on = unsafe { iface.powerOn() };
    let raw_rssi = unsafe { iface.rssiValue() } as i64;
    let raw_noise = unsafe { iface.noiseMeasurement() } as i64;
    let raw_tx_rate = unsafe { iface.transmitRate() };
    let wlan_ch = unsafe { iface.wlanChannel() };

    let associated = power_on && (raw_rssi != 0 || raw_tx_rate > 0.0 || wlan_ch.is_some());

    let rssi_dbm = if associated && (-120..=-5).contains(&raw_rssi) {
        Some(raw_rssi)
    } else {
        None
    };
    let noise_dbm = if associated && (-130..=-20).contains(&raw_noise) {
        Some(raw_noise)
    } else {
        None
    };
    let snr_db = match (rssi_dbm, noise_dbm) {
        (Some(r), Some(n)) => Some(r - n),
        _ => None,
    };
    let tx_rate_mbps = if associated && raw_tx_rate.is_finite() && raw_tx_rate > 0.0 {
        Some(raw_tx_rate)
    } else {
        None
    };

    let (channel_number, band, channel_width_mhz) = if let Some(ch) = wlan_ch {
        let num = unsafe { ch.channelNumber() } as i64;
        let b = match unsafe { ch.channelBand() } {
            CWChannelBand::Band2GHz => Some("2.4 GHz".to_string()),
            CWChannelBand::Band5GHz => Some("5 GHz".to_string()),
            CWChannelBand::Band6GHz => Some("6 GHz".to_string()),
            _ => None,
        };
        let w = match unsafe { ch.channelWidth() } {
            CWChannelWidth::Width20MHz => Some(20),
            CWChannelWidth::Width40MHz => Some(40),
            CWChannelWidth::Width80MHz => Some(80),
            CWChannelWidth::Width160MHz => Some(160),
            _ => None,
        };
        ((num > 0).then_some(num), b, w)
    } else {
        (None, None, None)
    };

    let phy_mode = if associated {
        match unsafe { iface.activePHYMode() } {
            CWPHYMode::Mode11a => Some("802.11a".into()),
            CWPHYMode::Mode11b => Some("802.11b".into()),
            CWPHYMode::Mode11g => Some("802.11g".into()),
            CWPHYMode::Mode11n => Some("802.11n".into()),
            CWPHYMode::Mode11ac => Some("802.11ac".into()),
            CWPHYMode::Mode11ax => Some("802.11ax".into()),
            other => {
                // CWPHYMode::Mode11be = 7 on newer macOS SDKs
                if other.0 == 7 {
                    Some("802.11be".into())
                } else {
                    None
                }
            }
        }
    } else {
        None
    };

    // Never request Location Services authorization; only read SSID if OS already exposes it
    let ssid = if associated {
        unsafe { iface.ssid() }
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
    } else {
        None
    };

    Reading::Valid(Sample::now(
        WifiLinkInfo {
            interface_name,
            power_on,
            associated,
            rssi_dbm,
            noise_dbm,
            snr_db,
            tx_rate_mbps,
            channel_number,
            band,
            channel_width_mhz,
            phy_mode,
            ssid,
        },
        None,
        "corewlan:CWInterface",
    ))
}
