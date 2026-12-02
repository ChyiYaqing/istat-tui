use crate::collect::{SleepDetector, compute_rate};
use crate::model::{
    InterfaceKind, InterfaceStats, NetworkSnapshot, Reading, Sample, UnavailableReason,
};
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_void};
use std::mem::{offset_of, size_of};
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct RawInterfaceSample {
    pub index: u16,
    pub name: String,
    pub kind: InterfaceKind,
    pub is_up: bool,
    pub is_running: bool,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct InterfaceKey {
    index: u16,
    name: String,
}

#[derive(Debug, Clone, Copy)]
struct PrevCounters {
    at: Instant,
    rx_bytes: u64,
    tx_bytes: u64,
    rx_packets: u64,
    tx_packets: u64,
}

pub struct SysctlNetworkSampler {
    sleep_detector: SleepDetector,
    prev: HashMap<InterfaceKey, PrevCounters>,
    last_sample_at: Option<Instant>,
    cached_ipv4_map: HashMap<String, String>,
    cached_default_route: Option<(String, u16)>,
    last_route_refresh: Option<Instant>,
}

impl SysctlNetworkSampler {
    pub fn new() -> Self {
        Self {
            sleep_detector: SleepDetector::new(),
            prev: HashMap::new(),
            last_sample_at: None,
            cached_ipv4_map: HashMap::new(),
            cached_default_route: None,
            last_route_refresh: None,
        }
    }

    pub fn sample(&mut self) -> Reading<NetworkSnapshot> {
        if self.sleep_detector.slept_since_last_check() {
            // Clear baseline immediately so even if the first post-wake read fails,
            // no pre-sleep counters can ever survive into a later delta.
            self.prev.clear();
            self.last_sample_at = None;
            self.last_route_refresh = None;
        }
        let now = Instant::now();
        let raw_list = match read_raw_interfaces() {
            Ok(list) => list,
            Err(err) => {
                return Reading::Unavailable {
                    reason: UnavailableReason::ReadFailed(err),
                };
            }
        };

        let window = self.last_sample_at.map(|t| now.saturating_duration_since(t));
        self.last_sample_at = Some(now);

        if self
            .last_route_refresh
            .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(3))
        {
            self.cached_ipv4_map = read_interface_ipv4_map();
            self.cached_default_route = read_default_ipv4_route();
            self.last_route_refresh = Some(now);
        }
        let ipv4_map = &self.cached_ipv4_map;
        let default_route = self.cached_default_route.clone();
        let (tcp_sockets, udp_sockets) = read_socket_counts();

        let mut interfaces = Vec::with_capacity(raw_list.len());
        let mut next_prev = HashMap::with_capacity(raw_list.len());
        let mut phys_rx_sum: Option<f64> = None;
        let mut phys_tx_sum: Option<f64> = None;
        let mut index_to_name: HashMap<u16, String> = HashMap::with_capacity(raw_list.len());

        for raw in raw_list {
            index_to_name.insert(raw.index, raw.name.clone());
            let key = InterfaceKey {
                index: raw.index,
                name: raw.name.clone(),
            };

            let (rx_bps, tx_bps, rx_pps, tx_pps) = if let Some(prev) = self.prev.get(&key) {
                let dt = now.saturating_duration_since(prev.at);
                (
                    compute_rate(prev.rx_bytes, raw.rx_bytes, dt),
                    compute_rate(prev.tx_bytes, raw.tx_bytes, dt),
                    compute_rate(prev.rx_packets, raw.rx_packets, dt),
                    compute_rate(prev.tx_packets, raw.tx_packets, dt),
                )
            } else {
                (None, None, None, None)
            };

            next_prev.insert(
                key,
                PrevCounters {
                    at: now,
                    rx_bytes: raw.rx_bytes,
                    tx_bytes: raw.tx_bytes,
                    rx_packets: raw.rx_packets,
                    tx_packets: raw.tx_packets,
                },
            );

            if raw.kind == InterfaceKind::Physical && raw.is_up && raw.is_running {
                if let Some(rx) = rx_bps {
                    *phys_rx_sum.get_or_insert(0.0) += rx;
                }
                if let Some(tx) = tx_bps {
                    *phys_tx_sum.get_or_insert(0.0) += tx;
                }
            }

            let ipv4 = ipv4_map.get(&raw.name).cloned();
            interfaces.push(InterfaceStats {
                name: raw.name,
                kind: raw.kind,
                is_up: raw.is_up,
                is_running: raw.is_running,
                ipv4,
                rx_bytes_per_sec: rx_bps,
                tx_bytes_per_sec: tx_bps,
                rx_packets_per_sec: rx_pps,
                tx_packets_per_sec: tx_pps,
                total_rx_bytes: raw.rx_bytes,
                total_tx_bytes: raw.tx_bytes,
            });
        }

        self.prev = next_prev;

        interfaces.sort_by(|a, b| {
            let a_active = (a.is_up && a.is_running) as u8;
            let b_active = (b.is_up && b.is_running) as u8;
            b_active
                .cmp(&a_active)
                .then_with(|| a.name.cmp(&b.name))
        });

        let (default_gateway, primary_interface, primary_ipv4) = match default_route {
            Some((gw, if_idx)) => {
                let ifn = index_to_name.get(&if_idx).cloned();
                // Keep primary_ipv4 strictly bound to the default-route interface; never mix interfaces.
                let ip = ifn.as_ref().and_then(|name| ipv4_map.get(name).cloned());
                (Some(gw), ifn, ip)
            }
            None => {
                let fallback = interfaces.iter().find(|i| {
                    i.kind == InterfaceKind::Physical
                        && i.is_up
                        && i.is_running
                        && i.ipv4.is_some()
                });
                (
                    None,
                    fallback.map(|i| i.name.clone()),
                    fallback.and_then(|i| i.ipv4.clone()),
                )
            }
        };

        let snap = NetworkSnapshot {
            physical_rx_bytes_per_sec: phys_rx_sum,
            physical_tx_bytes_per_sec: phys_tx_sum,
            primary_interface,
            primary_ipv4,
            default_gateway,
            tcp_sockets,
            udp_sockets,
            interfaces,
        };

        let valid_window = window.filter(|w| !w.is_zero() && *w <= Duration::from_secs(30));
        Reading::Valid(Sample::now(snap, valid_window, "sysctl:NET_RT_IFLIST2"))
    }
}

fn read_raw_interfaces() -> Result<Vec<RawInterfaceSample>, String> {
    let mut mib: [libc::c_int; 6] = [
        libc::CTL_NET,
        libc::PF_ROUTE,
        0,
        0,
        libc::NET_RT_IFLIST2,
        0,
    ];

    let mut len: libc::size_t = 0;
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return Err(format!(
            "sysctl NET_RT_IFLIST2 size query failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    if len == 0 {
        return Ok(Vec::new());
    }

    let mut buf = vec![0u8; len + 4096];
    let mut actual_len = buf.len();
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
            buf.as_mut_ptr() as *mut c_void,
            &mut actual_len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return Err(format!(
            "sysctl NET_RT_IFLIST2 read failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    buf.truncate(actual_len);
    Ok(parse_iflist2_buffer(&buf))
}

/// Pure parser for `NET_RT_IFLIST2` routing message buffer.
/// Uses the common 4-byte routing header prefix `(msglen: u16, version: u8, type: u8)` to advance,
/// validates `RTM_VERSION`, `RTA_IFP`, and `sdl_len` bounds without assuming full `sockaddr_dl` padding.
pub fn parse_iflist2_buffer(buf: &[u8]) -> Vec<RawInterfaceSample> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    let hdr2_size = size_of::<libc::if_msghdr2>();
    let sdl_data_offset = offset_of!(libc::sockaddr_dl, sdl_data);

    while offset + 4 <= buf.len() {
        let msg_len = u16::from_ne_bytes([buf[offset], buf[offset + 1]]) as usize;
        let version = buf[offset + 2] as i32;
        let msg_type = buf[offset + 3] as i32;

        if msg_len < 4 || offset + msg_len > buf.len() {
            break;
        }

        if version == libc::RTM_VERSION
            && msg_type == libc::RTM_IFINFO2
            && msg_len >= hdr2_size + sdl_data_offset
        {
            let hdr2 = unsafe {
                std::ptr::read_unaligned(buf.as_ptr().add(offset) as *const libc::if_msghdr2)
            };
            if (hdr2.ifm_addrs & libc::RTA_IFP) != 0 {
                let msg_end = offset + msg_len;
                // Walk routing socket address bitmap in bit order to locate RTA_IFP accurately
                if let Some((sdl_start, sdl_len)) =
                    locate_rta_ifp(buf, offset + hdr2_size, msg_end, hdr2.ifm_addrs)
                {
                    let nlen_offset = offset_of!(libc::sockaddr_dl, sdl_nlen);
                    if sdl_len >= sdl_data_offset && sdl_start + sdl_len <= msg_end {
                        let sdl_family = buf[sdl_start + 1] as i32;
                        let nlen = buf[sdl_start + nlen_offset] as usize;
                        if sdl_family == libc::AF_LINK
                            && nlen > 0
                            && sdl_data_offset + nlen <= sdl_len
                        {
                            let name_start = sdl_start + sdl_data_offset;
                            let name = String::from_utf8_lossy(&buf[name_start..name_start + nlen])
                                .trim_end_matches('\0')
                                .to_string();
                            if !name.is_empty() {
                                let flags = hdr2.ifm_flags;
                                let is_up = (flags & libc::IFF_UP) != 0;
                                let is_running = (flags & libc::IFF_RUNNING) != 0;
                                let is_loopback = (flags & libc::IFF_LOOPBACK) != 0;
                                let kind = InterfaceKind::classify(&name, is_loopback);
                                out.push(RawInterfaceSample {
                                    index: hdr2.ifm_index,
                                    name,
                                    kind,
                                    is_up,
                                    is_running,
                                    rx_bytes: hdr2.ifm_data.ifi_ibytes,
                                    tx_bytes: hdr2.ifm_data.ifi_obytes,
                                    rx_packets: hdr2.ifm_data.ifi_ipackets,
                                    tx_packets: hdr2.ifm_data.ifi_opackets,
                                });
                            }
                        }
                    }
                }
            }
        }

        offset += msg_len;
    }

    out
}

/// Walks the `ifm_addrs` bitmask in Darwin routing-socket order to locate the `RTA_IFP` sockaddr.
/// Rejects zero or out-of-bounds `sa_len` on the target `RTA_IFP` entry.
fn locate_rta_ifp(buf: &[u8], mut cursor: usize, msg_end: usize, addrs: i32) -> Option<(usize, usize)> {
    // Lower RTA bits preceding RTA_IFP in <net/route.h>: DST(1), GATEWAY(2), NETMASK(4), GENMASK(8), IFP(16)
    let mut bit = 1i32;
    while bit <= libc::RTA_IFP {
        if (addrs & bit) != 0 {
            if cursor + 2 > msg_end {
                return None;
            }
            let sa_len = buf[cursor] as usize;
            if bit == libc::RTA_IFP {
                if sa_len == 0 || cursor + sa_len > msg_end {
                    return None;
                }
                return Some((cursor, sa_len));
            }
            // Darwin routing socket sockaddr alignment: 4-byte rounded up (0 advances by 4)
            let step = if sa_len == 0 {
                4
            } else {
                (sa_len + 3) & !3
            };
            cursor = cursor.checked_add(step)?;
            if cursor > msg_end {
                return None;
            }
        }
        bit <<= 1;
    }
    None
}

struct IfAddrsGuard(*mut libc::ifaddrs);

impl Drop for IfAddrsGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { libc::freeifaddrs(self.0) };
        }
    }
}

fn read_interface_ipv4_map() -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut head) } != 0 || head.is_null() {
        return map;
    }
    let _guard = IfAddrsGuard(head);
    let mut cur = head;
    while !cur.is_null() {
        let ifa = unsafe { &*cur };
        if !ifa.ifa_name.is_null() && !ifa.ifa_addr.is_null() {
            let sa = unsafe { &*ifa.ifa_addr };
            if sa.sa_family as i32 == libc::AF_INET {
                let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                let name = unsafe { CStr::from_ptr(ifa.ifa_name) }
                    .to_string_lossy()
                    .into_owned();
                map.entry(name).or_insert_with(|| ip.to_string());
            }
        }
        cur = ifa.ifa_next;
    }
    map
}

fn read_default_ipv4_route() -> Option<(String, u16)> {
    let mut mib: [libc::c_int; 6] = [
        libc::CTL_NET,
        libc::PF_ROUTE,
        0,
        libc::AF_INET,
        libc::NET_RT_DUMP,
        0,
    ];
    let mut len: libc::size_t = 0;
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    } != 0
        || len == 0
    {
        return None;
    }
    let mut buf = vec![0u8; len + 4096];
    let mut actual_len = buf.len();
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
            buf.as_mut_ptr() as *mut c_void,
            &mut actual_len,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return None;
    }
    buf.truncate(actual_len);
    parse_default_ipv4_route(&buf)
}

/// From Darwin `<net/route.h>`: `#define RTF_IFSCOPE 0x1000000`
const DARWIN_RTF_IFSCOPE: i32 = 0x1000000;

/// Pure parser for Darwin `NET_RT_DUMP` (`AF_INET`) routing messages.
/// Returns `(gateway_ipv4, interface_index)` for the active default route (`0.0.0.0/0` with `RTF_UP | RTF_GATEWAY`),
/// preferring the global (non-`RTF_IFSCOPE`) default route over interface-scoped routes.
pub fn parse_default_ipv4_route(buf: &[u8]) -> Option<(String, u16)> {
    let mut offset = 0usize;
    let hdr_size = size_of::<libc::rt_msghdr>();
    let mut scoped_fallback: Option<(String, u16)> = None;

    while offset + 4 <= buf.len() {
        let msg_len = u16::from_ne_bytes([buf[offset], buf[offset + 1]]) as usize;
        let version = buf[offset + 2] as i32;
        let msg_type = buf[offset + 3] as i32;
        if msg_len < 4 || offset + msg_len > buf.len() {
            break;
        }
        if version == libc::RTM_VERSION && msg_type == libc::RTM_GET && msg_len >= hdr_size {
            let hdr = unsafe {
                std::ptr::read_unaligned(buf.as_ptr().add(offset) as *const libc::rt_msghdr)
            };
            let required_flags = libc::RTF_UP | libc::RTF_GATEWAY;
            let required_addrs = libc::RTA_DST | libc::RTA_GATEWAY | libc::RTA_NETMASK;
            if (hdr.rtm_flags & required_flags) == required_flags
                && (hdr.rtm_addrs & required_addrs) == required_addrs
            {
                let msg_end = offset + msg_len;
                let mut cursor = offset + hdr_size;
                let mut dst_is_default = false;
                let mut netmask_is_default = false;
                let mut gateway_ip: Option<Ipv4Addr> = None;

                let mut bit = 1i32;
                while bit <= libc::RTA_NETMASK {
                    if (hdr.rtm_addrs & bit) != 0 {
                        if cursor >= msg_end {
                            break;
                        }
                        let sa_len = buf[cursor] as usize;
                        let step = if sa_len == 0 { 4 } else { (sa_len + 3) & !3 };
                        if cursor + step > msg_end {
                            break;
                        }
                        if bit == libc::RTA_DST {
                            if sa_len >= 8 && buf[cursor + 1] as i32 == libc::AF_INET {
                                let ip = Ipv4Addr::new(
                                    buf[cursor + 4],
                                    buf[cursor + 5],
                                    buf[cursor + 6],
                                    buf[cursor + 7],
                                );
                                dst_is_default = ip.is_unspecified();
                            }
                        } else if bit == libc::RTA_GATEWAY {
                            if sa_len >= 8 && buf[cursor + 1] as i32 == libc::AF_INET {
                                gateway_ip = Some(Ipv4Addr::new(
                                    buf[cursor + 4],
                                    buf[cursor + 5],
                                    buf[cursor + 6],
                                    buf[cursor + 7],
                                ));
                            }
                        } else if bit == libc::RTA_NETMASK {
                            // BSD routing socket encodes 0.0.0.0/0 netmask as sa_len == 0 or all-zero AF_INET mask
                            if sa_len == 0 || sa_len <= 4 {
                                netmask_is_default = true;
                            } else {
                                let end = (cursor + sa_len).min(cursor + 8);
                                netmask_is_default = buf[cursor + 4..end].iter().all(|&b| b == 0);
                            }
                        }
                        cursor += step;
                    }
                    bit <<= 1;
                }

                if dst_is_default && netmask_is_default {
                    if let Some(gw) = gateway_ip {
                        let candidate = (gw.to_string(), hdr.rtm_index);
                        if (hdr.rtm_flags & DARWIN_RTF_IFSCOPE) == 0 {
                            return Some(candidate);
                        }
                        if scoped_fallback.is_none() {
                            scoped_fallback = Some(candidate);
                        }
                    }
                }
            }
        }
        offset += msg_len;
    }
    scoped_fallback
}

fn read_sysctl_u32_or_u64(name: &str) -> Option<u64> {
    let cname = CString::new(name).ok()?;
    let mut buf = [0u8; 8];
    let mut len = buf.len();
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            buf.as_mut_ptr() as *mut c_void,
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc == 0 {
        if len == 8 {
            return Some(u64::from_ne_bytes(buf));
        } else if len == 4 {
            return Some(u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as u64);
        }
    }
    None
}

fn read_socket_counts() -> (Option<u64>, Option<u64>) {
    (
        read_sysctl_u32_or_u64("net.inet.tcp.pcbcount"),
        read_sysctl_u32_or_u64("net.inet.udp.pcbcount"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interface_classification_separates_physical_and_vpn() {
        assert_eq!(InterfaceKind::classify("en0", false), InterfaceKind::Physical);
        assert_eq!(InterfaceKind::classify("utun3", false), InterfaceKind::VpnTunnel);
        assert_eq!(InterfaceKind::classify("bridge100", false), InterfaceKind::Bridge);
        assert_eq!(InterfaceKind::classify("lo0", true), InterfaceKind::Loopback);
    }

    #[test]
    fn parse_empty_or_truncated_buffer_is_safe() {
        assert!(parse_iflist2_buffer(&[]).is_empty());
        assert!(parse_iflist2_buffer(&[0u8; 4]).is_empty());
        assert!(parse_iflist2_buffer(&[1, 0, 5, 18]).is_empty());
        assert!(parse_default_ipv4_route(&[]).is_none());
        assert!(parse_default_ipv4_route(&[0u8; 8]).is_none());
    }

    fn make_default_route_msg(gw: [u8; 4], if_index: u16, extra_flags: i32) -> Vec<u8> {
        let hdr_size = size_of::<libc::rt_msghdr>();
        let mut msg = vec![0u8; hdr_size + 16 + 16 + 4];
        let mut hdr: libc::rt_msghdr = unsafe { std::mem::zeroed() };
        hdr.rtm_msglen = msg.len() as u16;
        hdr.rtm_version = libc::RTM_VERSION as u8;
        hdr.rtm_type = libc::RTM_GET as u8;
        hdr.rtm_index = if_index;
        hdr.rtm_flags = libc::RTF_UP | libc::RTF_GATEWAY | extra_flags;
        hdr.rtm_addrs = libc::RTA_DST | libc::RTA_GATEWAY | libc::RTA_NETMASK;
        unsafe {
            std::ptr::write_unaligned(msg.as_mut_ptr() as *mut libc::rt_msghdr, hdr);
        }
        let dst_off = hdr_size;
        msg[dst_off] = 16;
        msg[dst_off + 1] = libc::AF_INET as u8;
        let gw_off = dst_off + 16;
        msg[gw_off] = 16;
        msg[gw_off + 1] = libc::AF_INET as u8;
        msg[gw_off + 4..gw_off + 8].copy_from_slice(&gw);
        let nm_off = gw_off + 16;
        msg[nm_off] = 0;
        msg
    }

    #[test]
    fn parse_default_ipv4_route_prefers_global_over_scoped() {
        let scoped = make_default_route_msg([192, 168, 50, 1], 7, DARWIN_RTF_IFSCOPE);
        let global = make_default_route_msg([10, 1, 7, 254], 4, 0);

        // When scoped route appears first, global default route must still be selected
        let mut combined = scoped.clone();
        combined.extend_from_slice(&global);
        assert_eq!(
            parse_default_ipv4_route(&combined),
            Some(("10.1.7.254".to_string(), 4))
        );

        // When only a scoped route exists, fall back cleanly to it
        assert_eq!(
            parse_default_ipv4_route(&scoped),
            Some(("192.168.50.1".to_string(), 7))
        );
    }
}
