use crate::collect::spike::run_spike_report;
use crate::config::AppConfig;
use crate::model::{
    FanStatus, FullSnapshot, PowerDomainState, PowerSnapshot, PowerSourceKind, SpikeReport,
};
use crate::sampler::collect_once;
use crate::tui::{BenchReport, run_bench};
use crate::tui::widgets::{format_bytes, format_bytes_u128, format_rate, format_reading_state};
use clap::Parser;
use std::io::{self, Write};
use std::time::Duration;

#[derive(Debug, Parser)]
#[command(
    name = "istat",
    version,
    about = "macOS terminal TUI system monitor (Apple Silicon & Intel)"
)]
pub struct CliArgs {
    /// Sampling interval in milliseconds for TUI / bench mode (overrides config; default 1000, min 250)
    #[arg(short = 'i', long = "interval")]
    pub interval_ms: Option<u64>,

    /// Capture one measured snapshot (two-sample window) and exit
    #[arg(long, conflicts_with_all = ["dump_sensors", "bench_seconds"])]
    pub once: bool,

    /// Output machine-readable JSON (requires --once, --dump-sensors, or --bench)
    #[arg(long)]
    pub json: bool,

    /// Measurement window in milliseconds for --once rate calculations (default 500)
    #[arg(long, requires = "once", conflicts_with_all = ["dump_sensors", "bench_seconds"])]
    pub window_ms: Option<u64>,

    /// Include process list in --once output
    #[arg(long, requires = "once", conflicts_with_all = ["dump_sensors", "bench_seconds"])]
    pub with_processes: bool,

    /// Probe AppleSMC, IOHID, IOReport, and NVMe/Storage SMART capabilities and raw keys
    #[arg(long, conflicts_with_all = ["once", "bench_seconds"])]
    pub dump_sensors: bool,

    /// Run headless sampler + TUI render performance budget benchmark for N seconds
    #[arg(long = "bench", value_name = "SECONDS", conflicts_with_all = ["once", "dump_sensors"])]
    pub bench_seconds: Option<u64>,
}

impl CliArgs {
    pub fn validate(&self) -> Result<(), String> {
        if self.json && !self.once && !self.dump_sensors && self.bench_seconds.is_none() {
            return Err("--json requires --once, --dump-sensors, or --bench".into());
        }
        Ok(())
    }
}

/// Runs a stdout writer closure, treating `BrokenPipe` as a clean exit (`Ok(())`).
fn with_stdout<F>(f: F) -> Result<(), String>
where
    F: FnOnce(&mut io::StdoutLock<'_>) -> io::Result<()>,
{
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    match f(&mut handle).and_then(|()| handle.flush()) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(e) => Err(format!("stdout write error: {e}")),
    }
}

pub fn run_once_cli(window_ms: u64, include_processes: bool, as_json: bool) -> Result<(), String> {
    let window = Duration::from_millis(window_ms.clamp(100, 10_000));
    let snap = collect_once(window, include_processes);
    if as_json {
        let out = serde_json::to_string_pretty(&snap).map_err(|e| e.to_string())?;
        with_stdout(|w| writeln!(w, "{out}"))
    } else {
        with_stdout(|w| write_once_text(w, &snap))
    }
}

pub fn run_dump_sensors_cli(as_json: bool) -> Result<(), String> {
    let report = run_spike_report();
    if as_json {
        let out = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
        with_stdout(|w| writeln!(w, "{out}"))
    } else {
        with_stdout(|w| write_spike_text(w, &report))
    }
}

pub fn run_bench_cli(seconds: u64, config: &AppConfig, as_json: bool) -> Result<(), String> {
    let interval = Duration::from_millis(config.interval_ms.clamp(250, 10_000));
    let report = run_bench(seconds.clamp(1, 300), interval, config).map_err(|e| e.to_string())?;
    if as_json {
        let out = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
        with_stdout(|w| writeln!(w, "{out}"))
    } else {
        with_stdout(|w| write_bench_text(w, &report))
    }
}

fn write_bench_text(w: &mut impl Write, r: &BenchReport) -> io::Result<()> {
    writeln!(w, "=== istat Performance Budget Benchmark ===")?;
    writeln!(w, "Host:        {} · {}", r.host_arch, r.os_version)?;
    writeln!(w, "Interval:    {} ms", r.interval_ms)?;
    writeln!(w, "Duration:    {:.2} s ({} frames)", r.duration_secs, r.frames_rendered)?;
    writeln!(w, "Avg CPU:     {:.2}% (single-logical-core basis)", r.avg_cpu_pct)?;
    writeln!(w, "Max RSS:     {:.1} MiB (process lifetime peak)", r.max_rss_mib)?;
    writeln!(
        w,
        "Frame Time:  p50={} µs  p95={} µs  max={} µs",
        r.frame_p50_us, r.frame_p95_us, r.frame_max_us
    )?;
    Ok(())
}

fn format_opt_swap(used: Option<u64>, total: Option<u64>) -> String {
    match (used, total) {
        (Some(u), Some(t)) => format!("{}/{}", format_bytes(u), format_bytes(t)),
        _ => "--".to_string(),
    }
}

fn battery_state_short(p: &PowerSnapshot) -> &'static str {
    if p.is_charging == Some(true) {
        "charging"
    } else if p.is_charged == Some(true) {
        "charged"
    } else if p.power_source == PowerSourceKind::AcPower && p.is_charging == Some(false) {
        "on AC"
    } else if p.power_source == PowerSourceKind::Battery
        || p.battery_net_power_w.is_some_and(|w| w < -0.05)
    {
        "discharging"
    } else {
        "unknown"
    }
}

fn write_once_text(w: &mut impl Write, snap: &FullSnapshot) -> io::Result<()> {
    writeln!(w, "istat snapshot ({} · {})", snap.host_arch, snap.os_version)?;

    match snap.core.cpu.value() {
        Some(c) => writeln!(
            w,
            "CPU:     {:5.1}% (usr {:4.1}% sys {:4.1}% idle {:4.1}%)  load {:.2} {:.2} {:.2}  [{}P/{}L {}]",
            c.total_pct,
            c.user_pct,
            c.system_pct,
            c.idle_pct,
            c.load_avg[0],
            c.load_avg[1],
            c.load_avg[2],
            c.topology.physical_cores,
            c.topology.logical_cores,
            c.topology.brand
        )?,
        None => writeln!(w, "CPU:     {}", format_reading_state(&snap.core.cpu))?,
    }

    match snap.core.memory.value() {
        Some(m) => writeln!(
            w,
            "Memory:  {} / {} ({:.1}%)  app={} wired={} comp={} cached={} swap={} pressure={}",
            format_bytes(m.used_bytes),
            format_bytes(m.total_bytes),
            m.used_pct(),
            format_bytes(m.app_bytes),
            format_bytes(m.wired_bytes),
            format_bytes(m.compressed_bytes),
            format_bytes(m.cached_files_bytes),
            format_opt_swap(m.swap_used_bytes, m.swap_total_bytes),
            m.pressure.map(|p| p.label()).unwrap_or("--")
        )?,
        None => writeln!(w, "Memory:  {}", format_reading_state(&snap.core.memory))?,
    }

    match snap.core.network.value() {
        Some(n) => {
            let route = match (&n.primary_interface, &n.primary_ipv4, &n.default_gateway) {
                (Some(ifn), Some(ip), Some(gw)) => format!("  {ifn}={ip} gw={gw}"),
                (_, Some(ip), Some(gw)) => format!("  ip={ip} gw={gw}"),
                _ => String::new(),
            };
            let socks = match (n.tcp_sockets, n.udp_sockets) {
                (Some(t), Some(u)) => format!("  tcp={t} udp={u}"),
                _ => String::new(),
            };
            writeln!(
                w,
                "Network: ↓ {}  ↑ {}  (en* physical; {} total interfaces){}{}",
                format_rate(n.physical_rx_bytes_per_sec),
                format_rate(n.physical_tx_bytes_per_sec),
                n.interfaces.len(),
                route,
                socks
            )?;
        }
        None => writeln!(w, "Network: {}", format_reading_state(&snap.core.network))?,
    }

    match snap.hardware.wifi.value() {
        Some(wifi) if wifi.associated => {
            let rssi = wifi.rssi_dbm.map(|v| format!("{v}dBm")).unwrap_or("--".into());
            let noise = wifi.noise_dbm.map(|v| format!("{v}dBm")).unwrap_or("--".into());
            let rate = wifi
                .tx_rate_mbps
                .map(|r| format!("{r:.0}Mbps"))
                .unwrap_or("--".into());
            let band = wifi.band.as_deref().unwrap_or("--");
            let ch = wifi.channel_number.map(|c| format!("ch{c}")).unwrap_or("--".into());
            let phy = wifi.phy_mode.as_deref().unwrap_or("--");
            writeln!(
                w,
                "Wi-Fi:   {}  rate={}  RSSI={}  noise={}  {}/{}  {}",
                wifi.interface_name, rate, rssi, noise, ch, band, phy
            )?;
        }
        Some(wifi) => writeln!(
            w,
            "Wi-Fi:   {} ({})",
            wifi.interface_name,
            if wifi.power_on { "not associated" } else { "off" }
        )?,
        None => writeln!(w, "Wi-Fi:   {}", format_reading_state(&snap.hardware.wifi))?,
    }

    match snap.core.disks.value() {
        Some(d) => {
            let phys = d.devices.iter().filter(|dev| !dev.is_virtual).count();
            let virt = d.devices.len().saturating_sub(phys);
            writeln!(
                w,
                "Disk IO: R {}  W {}  ({phys} physical, {virt} virtual, {} volumes)",
                format_rate(d.total_read_bytes_per_sec),
                format_rate(d.total_write_bytes_per_sec),
                d.volumes.len()
            )?;
        }
        None => writeln!(w, "Disk IO: {}", format_reading_state(&snap.core.disks))?,
    }

    match snap.hardware.power.value() {
        Some(p) => {
            let sys_in = p
                .system_input_power_w
                .map(|w| format!("  sys_in={w:.2}W"))
                .unwrap_or_default();
            if p.has_internal_battery {
                writeln!(
                    w,
                    "Power:   {}  battery={} ({})  net={}  temp={}  health={}  cycles={}{}",
                    p.power_source.label(),
                    p.charge_pct.map(|v| format!("{v:.0}%")).unwrap_or("--".into()),
                    battery_state_short(p),
                    p.battery_net_power_w.map(|w| format!("{w:+.2}W")).unwrap_or("--".into()),
                    p.battery_temp_c.map(|t| format!("{t:.1}C")).unwrap_or("--".into()),
                    p.health_pct.map(|h| format!("{h:.1}%")).unwrap_or("--".into()),
                    p.cycle_count.map(|c| c.to_string()).unwrap_or("--".into()),
                    sys_in
                )?;
            } else {
                writeln!(w, "Power:   {} (no internal battery){}", p.power_source.label(), sys_in)?;
            }
        }
        None => writeln!(w, "Power:   {}", format_reading_state(&snap.hardware.power))?,
    }

    match snap.hardware.gpu.value() {
        Some(g) => {
            for dev in &g.devices {
                let util = dev
                    .device_util_pct
                    .map(|u| format!("{u:.0}%"))
                    .unwrap_or("--".into());
                let mem = match dev.kind {
                    crate::model::GpuKind::Discrete => {
                        if let Some(vtot) = dev.vram_total_bytes {
                            let vused = dev.vram_used_bytes.map(format_bytes).unwrap_or("--".into());
                            format!("VRAM {vused}/{}", format_bytes(vtot))
                        } else {
                            "VRAM --".into()
                        }
                    }
                    crate::model::GpuKind::Integrated => {
                        let s_use = dev
                            .shared_mem_in_use_bytes
                            .map(format_bytes)
                            .unwrap_or("--".into());
                        if let Some(vmax) = dev.vram_total_bytes {
                            format!("Shared {s_use} (max {})", format_bytes(vmax))
                        } else {
                            format!("Shared {s_use}")
                        }
                    }
                    _ => {
                        if let Some(sys) = dev.shared_mem_in_use_bytes {
                            format!("Shared {}", format_bytes(sys))
                        } else {
                            "Mem --".into()
                        }
                    }
                };
                writeln!(
                    w,
                    "GPU:     {} [{}]  util={}  {}",
                    dev.name,
                    dev.kind.label(),
                    util,
                    mem
                )?;
            }
        }
        None => writeln!(w, "GPU:     {}", format_reading_state(&snap.hardware.gpu))?,
    }

    match snap.hardware.soc.value() {
        Some(soc) => {
            let cl_s = soc
                .clusters
                .iter()
                .map(|c| {
                    let f = c
                        .active_freq_mhz
                        .map(|m| format!("{m:.0}MHz"))
                        .unwrap_or("--".into());
                    format!("{}:{:.0}%@{f}", c.name, c.active_pct)
                })
                .collect::<Vec<_>>()
                .join(" ");
            let pwr_s = soc
                .power_domains
                .iter()
                .map(|d| match (d.state, d.watts) {
                    (PowerDomainState::Valid, Some(watts)) => format!("{}:{watts:.2}W", d.name),
                    (PowerDomainState::Held, Some(watts)) => format!("{}:~{watts:.2}W", d.name),
                    (PowerDomainState::Calibrating, _) => format!("{}:calibrating", d.name),
                    (PowerDomainState::Frozen, _) => format!("{}:frozen", d.name),
                    _ => format!("{}:--", d.name),
                })
                .collect::<Vec<_>>()
                .join(" ");
            let gpu_f = soc
                .gpu_active_freq_mhz
                .map(|m| format!("{m:.0}MHz"))
                .unwrap_or("--".into());
            writeln!(w, "SoC:     {cl_s}  GPU:{gpu_f}  Power=[{pwr_s}]")?;
        }
        None => writeln!(w, "SoC:     {}", format_reading_state(&snap.hardware.soc))?,
    }

    if let Some(h) = snap.hardware.hardware.value() {
        let fan_desc = match &h.fan_status {
            FanStatus::Fans { fans } => format!("{} fan(s)", fans.len()),
            FanStatus::Fanless { verified_by } => format!("fanless ({verified_by})"),
            FanStatus::Unavailable { reason } => format!("unavailable ({reason})"),
        };
        writeln!(
            w,
            "Thermal: fans={}  temp_sensors={}  power_sensors={}",
            fan_desc,
            h.temperatures.len(),
            h.power_sensors.len()
        )?;
    }

    if let Some(bt) = snap.hardware.bluetooth.value() {
        if !bt.devices.is_empty() {
            let summary = bt
                .devices
                .iter()
                .map(|d| format!("{}={}", d.name, d.format_battery_summary()))
                .collect::<Vec<_>>()
                .join(", ");
            writeln!(w, "BT:      {summary}")?;
        }
    }

    if let Some(ref proc_reading) = snap.processes {
        if let Some(ps) = proc_reading.value() {
            writeln!(w, "Top Processes ({} total):", ps.total_count)?;
            for p in ps.processes.iter().take(5) {
                writeln!(
                    w,
                    "  PID {:>6}  CPU {:>6}  RSS {:>9}  {}",
                    p.pid,
                    p.cpu_pct.map(|c| format!("{c:.1}%")).unwrap_or("--".into()),
                    format_bytes(p.rss_bytes),
                    p.name
                )?;
            }
        }
    }
    Ok(())
}

fn write_spike_text(w: &mut impl Write, r: &SpikeReport) -> io::Result<()> {
    writeln!(w, "=== istat Hardware & Sensor Diagnostic Report ===")?;
    writeln!(w, "Host: {} · {}", r.arch, r.os_version)?;
    writeln!(w)?;

    writeln!(
        w,
        "[1] AppleSMC: available={} ({} ms) — {}",
        r.smc_available, r.smc_elapsed_ms, r.smc_detail
    )?;
    for p in &r.smc_probes {
        if p.status == "ok" {
            writeln!(
                w,
                "  key={} type='{}' size={} hex=[{}] decoded={:?}",
                p.key, p.data_type, p.data_size, p.raw_hex, p.decoded
            )?;
        }
    }
    writeln!(w)?;

    writeln!(
        w,
        "[2] IOHID Temperature: available={} — {}",
        r.iohid.available, r.iohid.detail
    )?;
    for s in r.iohid.sensors.iter().take(12) {
        writeln!(w, "  {} = {:.1} °C", s.label, s.value)?;
    }
    writeln!(w)?;

    writeln!(
        w,
        "[3] IOReport: available={} channels={} — {}",
        r.ioreport.available, r.ioreport.channels_found, r.ioreport.detail
    )?;
    for d in &r.ioreport.live_deltas {
        writeln!(w, "  [delta] {}/{}/{} => {}", d.group, d.subgroup, d.channel, d.value_summary)?;
    }
    writeln!(w)?;

    writeln!(w, "[4] IOAccelerator GPUs ({} devices):", r.gpu_devices.len())?;
    for g in &r.gpu_devices {
        writeln!(
            w,
            "  {} ({}, class={}) util={:?}% renderer={:?}% tiler={:?}% vram_total={:?} shared_in_use={:?}",
            g.name,
            g.kind.label(),
            g.io_class,
            g.device_util_pct,
            g.renderer_util_pct,
            g.tiler_util_pct,
            g.vram_total_bytes.map(format_bytes),
            g.shared_mem_in_use_bytes.map(format_bytes)
        )?;
    }
    writeln!(w)?;

    writeln!(
        w,
        "[5] NVMe / Storage SMART ({} devices):",
        r.smart_probes.len()
    )?;
    for s in &r.smart_probes {
        let model = s.model.as_deref().unwrap_or(&s.device_name);
        let bus = s.interconnect.as_deref().unwrap_or("unknown");
        writeln!(
            w,
            "  {} [{}] ({} ms): found={} opened={} log={} — {}",
            model, bus, s.elapsed_ms, s.service_found, s.interface_opened, s.log_readable, s.detail
        )?;
        if let Some(ref h) = s.health {
            let temp = h
                .temperature_c
                .map(|t| format!("{t:.1}°C"))
                .unwrap_or_else(|| "--".into());
            let read_s = h
                .data_read_bytes
                .map(format_bytes_u128)
                .unwrap_or_else(|| "--".into());
            let written_s = h
                .data_written_bytes
                .map(format_bytes_u128)
                .unwrap_or_else(|| "--".into());
            writeln!(
                w,
                "    warn=0x{:02x} temp={} spare={}% (thr {}%) wear={}% read={} written={} hours={} cycles={} unsafe={} media_err={}",
                h.critical_warning,
                temp,
                h.available_spare_pct,
                h.available_spare_threshold_pct,
                h.percentage_used,
                read_s,
                written_s,
                h.power_on_hours,
                h.power_cycles,
                h.unsafe_shutdowns,
                h.media_errors
            )?;
        }
    }
    Ok(())
}
