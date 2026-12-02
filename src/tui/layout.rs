use crate::collect::process::build_process_tree;
use crate::config::{AppConfig, TempUnit, ThemePreset};
use crate::model::{
    CapabilityStatus, CoreDomainSnapshot, FanStatus, HardwareDomainSnapshot, PowerDomainState,
    PowerSnapshot, PowerSourceKind, ProcessSnapshot, Reading, SmartSnapshot, ThermalGroup,
};
use crate::sampler::HistorySeries;
use crate::tui::widgets::{
    braille_chart_lines, format_bytes, format_bytes_u128, format_rate, format_reading_state,
    kv_line, pct_bar, pct_color, reading_badge_span, sparkline_string,
};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Clear, Paragraph, Row, Table};
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Overview = 0,
    CpuMem = 1,
    Disks = 2,
    Network = 3,
    Hardware = 4,
    Processes = 5,
}

impl Tab {
    pub const ALL: [Tab; 6] = [
        Tab::Overview,
        Tab::CpuMem,
        Tab::Disks,
        Tab::Network,
        Tab::Hardware,
        Tab::Processes,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Tab::Overview => "1:Overview",
            Tab::CpuMem => "2:CPU/Mem",
            Tab::Disks => "3:Disks",
            Tab::Network => "4:Network",
            Tab::Hardware => "5:Hardware",
            Tab::Processes => "6:Processes",
        }
    }

    pub fn next(self) -> Self {
        let idx = (self as usize + 1) % Self::ALL.len();
        Self::ALL[idx]
    }

    pub fn prev(self) -> Self {
        let idx = (self as usize + Self::ALL.len() - 1) % Self::ALL.len();
        Self::ALL[idx]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessSort {
    Cpu,
    Memory,
    Pid,
}

impl ProcessSort {
    pub fn label(self) -> &'static str {
        match self {
            ProcessSort::Cpu => "CPU%",
            ProcessSort::Memory => "RSS",
            ProcessSort::Pid => "PID",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PendingKill {
    pub pid: i32,
    pub start_time_sec: u64,
    pub start_time_usec: u64,
    pub name: String,
    pub signal: i32,
}

pub struct UiState {
    pub tab: Tab,
    pub scroll: u16,
    pub max_scroll: u16,
    pub proc_sort: ProcessSort,
    pub proc_filter: String,
    pub filter_mode: bool,
    pub proc_tree: bool,
    pub proc_selected_key: Option<(i32, u64, u64)>,
    pub proc_nav_delta: i32,
    pub proc_select_first: bool,
    pub proc_selected_info: Option<(i32, u64, u64, String)>,
    pub pending_kill: Option<PendingKill>,
    pub kill_prompt_visible: bool,
    pub temp_unit: TempUnit,
    pub theme: ThemePreset,
    pub cpu_warn_pct: u8,
    pub mem_warn_pct: u8,
    pub temp_warn_c: u8,
    pub hide_virtual_disks: bool,
    pub hide_inactive_interfaces: bool,
    pub paused: bool,
    pub show_help: bool,
    pub status_msg: Option<(String, Instant)>,
}

impl UiState {
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self::from_config(&AppConfig::default())
    }

    pub fn from_config(cfg: &AppConfig) -> Self {
        Self {
            tab: Tab::Overview,
            scroll: 0,
            max_scroll: 0,
            proc_sort: ProcessSort::Cpu,
            proc_filter: String::new(),
            filter_mode: false,
            proc_tree: false,
            proc_selected_key: None,
            proc_nav_delta: 0,
            proc_select_first: false,
            proc_selected_info: None,
            pending_kill: None,
            kill_prompt_visible: false,
            temp_unit: cfg.temp_unit,
            theme: cfg.theme,
            cpu_warn_pct: cfg.cpu_warn_pct,
            mem_warn_pct: cfg.mem_warn_pct,
            temp_warn_c: cfg.temp_warn_c,
            hide_virtual_disks: cfg.hide_virtual_disks,
            hide_inactive_interfaces: cfg.hide_inactive_interfaces,
            paused: false,
            show_help: false,
            status_msg: None,
        }
    }

    pub fn set_status(&mut self, msg: String) {
        self.status_msg = Some((msg, Instant::now() + Duration::from_secs(3)));
    }

    pub fn expire_status_if_needed(&mut self) -> bool {
        if let Some((_, until)) = &self.status_msg {
            if Instant::now() >= *until {
                self.status_msg = None;
                return true;
            }
        }
        false
    }

    fn clamp_scroll(&mut self, total_items: usize, visible_items: usize) -> u16 {
        let max_s = total_items.saturating_sub(visible_items.max(1));
        self.max_scroll = max_s.min(u16::MAX as usize) as u16;
        self.scroll = self.scroll.min(self.max_scroll);
        self.scroll
    }
}

pub struct RenderContext<'a> {
    pub host_arch: &'a str,
    pub os_version: &'a str,
    pub interval_ms: u64,
    pub core: &'a CoreDomainSnapshot,
    pub hw: &'a HardwareDomainSnapshot,
    pub procs: &'a Reading<ProcessSnapshot>,
    pub smart: Option<&'a Reading<SmartSnapshot>>,
    pub smart_in_flight: bool,
    pub history: &'a HistorySeries,
    pub ui: &'a mut UiState,
}

pub fn render_app(frame: &mut Frame, ctx: &mut RenderContext<'_>) {
    ctx.ui.kill_prompt_visible = false;
    let area = frame.area();
    if area.width < 20 || area.height < 6 {
        ctx.ui.max_scroll = 0;
        ctx.ui.scroll = 0;
        let cancelled = ctx.ui.pending_kill.take().is_some();
        if cancelled {
            ctx.ui
                .set_status("Terminal too small for signal confirmation; cancelled".into());
        }
        let msg = if cancelled {
            "Terminal too small\nSignal cancelled"
        } else {
            "Terminal too small"
        };
        let p = Paragraph::new(msg);
        frame.render_widget(p, area);
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // Fixed tab/header bar
            Constraint::Min(3),    // Main content
            Constraint::Length(1), // Fixed footer key hints
        ])
        .split(area);

    render_header(frame, chunks[0], ctx);
    match ctx.ui.tab {
        Tab::Overview => render_overview(frame, chunks[1], ctx),
        Tab::CpuMem => render_cpu_mem(frame, chunks[1], ctx),
        Tab::Disks => render_disks(frame, chunks[1], ctx),
        Tab::Network => render_network(frame, chunks[1], ctx),
        Tab::Hardware => render_hardware(frame, chunks[1], ctx),
        Tab::Processes => render_processes(frame, chunks[1], ctx),
    }
    let pending_to_draw = if let Some(pk) = ctx.ui.pending_kill.clone() {
        if let Some(prepared) = prepare_kill_overlay(area, &pk) {
            ctx.ui.kill_prompt_visible = true;
            Some(prepared)
        } else {
            ctx.ui.pending_kill = None;
            ctx.ui.kill_prompt_visible = false;
            ctx.ui
                .set_status("Terminal too small for signal confirmation; cancelled".into());
            None
        }
    } else {
        None
    };

    render_footer(frame, chunks[2], ctx);
    if ctx.ui.show_help {
        render_help_overlay(frame, area, ctx);
    }
    if let Some((popup, wrapped_lines)) = pending_to_draw {
        frame.render_widget(Clear, popup);
        let block = Block::default()
            .borders(Borders::ALL)
            .title(Span::styled(
                " Confirm Process Signal ",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ))
            .style(Style::default().bg(Color::Black));
        frame.render_widget(Paragraph::new(wrapped_lines).block(block), popup);
    }
}

fn battery_status_label(p: &PowerSnapshot) -> &'static str {
    if p.is_charging == Some(true) {
        "Charging"
    } else if p.is_charged == Some(true) {
        "Charged"
    } else if p.power_source == PowerSourceKind::AcPower && p.is_charging == Some(false) {
        "On AC (Paused)"
    } else if p.power_source == PowerSourceKind::Battery
        || p.battery_net_power_w.is_some_and(|w| w < -0.05)
    {
        "Discharging"
    } else {
        "Unknown"
    }
}

fn format_opt_swap(used: Option<u64>, total: Option<u64>) -> String {
    match (used, total) {
        (Some(u), Some(t)) => format!("{}/{}", format_bytes(u), format_bytes(t)),
        _ => "--".to_string(),
    }
}

fn render_header(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let mut spans = vec![Span::styled(
        " istat ",
        Style::default()
            .fg(pal.tab_active_fg)
            .bg(pal.tab_active_bg)
            .add_modifier(Modifier::BOLD),
    )];
    spans.push(Span::raw(" "));

    for tab in Tab::ALL {
        let style = if tab == ctx.ui.tab {
            Style::default()
                .fg(Color::Black)
                .bg(Color::White)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Gray)
        };
        spans.push(Span::styled(format!(" {} ", tab.title()), style));
        spans.push(Span::raw(" "));
    }

    if ctx.ui.paused {
        spans.push(Span::styled(
            " [PAUSED] ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::raw(" "));
    }

    if area.width >= 95 {
        spans.push(Span::styled(
            format!(
                "| {} · {} · {}ms · {}",
                ctx.host_arch,
                ctx.os_version,
                ctx.interval_ms,
                ctx.ui.temp_unit.symbol()
            ),
            Style::default().fg(pal.muted),
        ));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_footer(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    if let Some((ref msg, _)) = ctx.ui.status_msg {
        frame.render_widget(
            Paragraph::new(msg.as_str()).style(
                Style::default()
                    .fg(pal.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            area,
        );
        return;
    }

    let text = if ctx.ui.filter_mode {
        format!(
            "Filter: {}_  (Enter confirm, Esc clear)",
            ctx.ui.proc_filter
        )
    } else if ctx.ui.tab == Tab::Processes {
        format!(
            "c/m/p:Sort({})  T:{}  /:Filter({})  x:TERM  K:KILL  j/k:Select  ?:Help  q:Quit",
            ctx.ui.proc_sort.label(),
            if ctx.ui.proc_tree { "Flat" } else { "Tree" },
            if ctx.ui.proc_filter.is_empty() {
                "none"
            } else {
                ctx.ui.proc_filter.as_str()
            }
        )
    } else if ctx.ui.tab == Tab::Disks {
        format!(
            "1-6/Tab:View  s:NVMe SMART  v:{}  Space:Pause  W:Save  ?:Help  q:Quit",
            if ctx.ui.hide_virtual_disks { "Show Virt" } else { "Hide Virt" }
        )
    } else if ctx.ui.tab == Tab::Network {
        format!(
            "1-6/Tab:View  v:{}  Space:Pause  W:Save  ?:Help  q:Quit",
            if ctx.ui.hide_inactive_interfaces { "Show Down" } else { "Hide Down" }
        )
    } else {
        "1-6/Tab:View  Space:Pause  +/-:Rate  u:°C/°F  t:Theme  W:Save  ?:Help  q:Quit".to_string()
    };

    frame.render_widget(
        Paragraph::new(text).style(Style::default().fg(pal.muted)),
        area,
    );
}

fn render_help_overlay(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let popup_w = area.width.saturating_sub(6).min(68);
    let popup_h = area.height.saturating_sub(4).min(17);
    if popup_w < 24 || popup_h < 8 {
        return;
    }
    let popup = Rect {
        x: area.x + (area.width.saturating_sub(popup_w)) / 2,
        y: area.y + (area.height.saturating_sub(popup_h)) / 2,
        width: popup_w,
        height: popup_h,
    };

    let cfg_path = AppConfig::config_path()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "~/.config/istat/config.toml".into());

    let lines = vec![
        Line::from(Span::styled(
            "Navigation & Views",
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
        )),
        Line::from("  1-6 / Tab / Shift+Tab   Switch dashboard tabs"),
        Line::from("  j/k / Arrows / PgUp/Dn  Scroll detail panels (g: top)"),
        Line::from(""),
        Line::from(Span::styled(
            "Controls & Preferences",
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
        )),
        Line::from("  Space                   Pause / Resume live updates"),
        Line::from("  + / -                   Faster / Slower rate (500ms-5000ms)"),
        Line::from(format!(
            "  u / t                   Temp unit ({}) / Theme ({})",
            ctx.ui.temp_unit.symbol(),
            ctx.ui.theme.as_str()
        )),
        Line::from(format!("  W                       Save config ({})", truncate_str(&cfg_path, 34))),
        Line::from("  s (Disks) / v (Disk/Net) NVMe SMART query / toggle virtual or down"),
        Line::from("  T / x / K (Processes)   Toggle Tree / send SIGTERM / send SIGKILL"),
        Line::from("  c/m/p, / (Processes)    Sort by CPU/RSS/PID, filter by name"),
        Line::from("  ? / Esc / q             Close help (q on main view quits)"),
    ];

    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .title(Span::styled(
            " istat Help (?) ",
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
        ))
        .style(Style::default().bg(Color::Black));
    frame.render_widget(Paragraph::new(lines).block(block), popup);
}

/// Pre-wraps the confirmation dialog with `wrap_lines_to_width` so measured height and rendered
/// lines are 100% identical (no word-wrap mismatch). Returns `None` if the terminal is too small
/// to show the full signal, PID, process name, and confirmation prompt.
fn prepare_kill_overlay(area: Rect, pk: &PendingKill) -> Option<(Rect, Vec<Line<'static>>)> {
    let sig_name = if pk.signal == libc::SIGKILL {
        "SIGKILL (9)"
    } else {
        "SIGTERM (15)"
    };
    let target_line = format!("Send {sig_name} to PID {} ({})?", pk.pid, pk.name);
    let note_line = "Start time re-verified before kill(2) (Darwin PID-reuse race window remains).";
    let confirm_line = "Press 'y' to confirm, any other key to cancel.";

    let popup_w = area.width.saturating_sub(4).min(68);
    if popup_w < 30 {
        return None;
    }
    let inner_w = popup_w.saturating_sub(2);
    let raw_lines = vec![
        Line::from(Span::styled(
            target_line,
            Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        )),
        Line::from(note_line),
        Line::from(""),
        Line::from(Span::styled(
            confirm_line,
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        )),
    ];
    let wrapped = wrap_lines_to_width(raw_lines, inner_w);
    let popup_h = (wrapped.len() + 2) as u16;
    if area.height < popup_h + 2 {
        return None;
    }
    let popup = Rect {
        x: area.x + (area.width.saturating_sub(popup_w)) / 2,
        y: area.y + (area.height.saturating_sub(popup_h)) / 2,
        width: popup_w,
        height: popup_h,
    };
    Some((popup, wrapped))
}

// ============================================================================
// [1] Overview: 120x36 two-col x three-row; 80x24 compact single-column
// ============================================================================

fn render_overview(frame: &mut Frame, area: Rect, ctx: &mut RenderContext<'_>) {
    if area.width >= 100 && area.height >= 24 {
        ctx.ui.max_scroll = 0;
        ctx.ui.scroll = 0;

        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Ratio(1, 3),
                Constraint::Ratio(1, 3),
                Constraint::Ratio(1, 3),
            ])
            .split(area);

        let top = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(rows[0]);
        let mid = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(rows[1]);
        let bot = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(rows[2]);

        render_cpu_card(frame, top[0], ctx);
        render_mem_card(frame, top[1], ctx);
        render_disk_card(frame, mid[0], ctx);
        render_net_card(frame, mid[1], ctx);
        render_thermal_card(frame, bot[0], ctx);
        render_power_card(frame, bot[1], ctx);
    } else {
        let raw_lines = build_compact_overview_lines(ctx);
        // Pre-wrap lines explicitly so rendered line count is 100% identical to scroll bounds
        let wrapped = wrap_lines_to_width(raw_lines, area.width);
        let scroll = ctx.ui.clamp_scroll(wrapped.len(), area.height as usize);
        let p = Paragraph::new(wrapped).scroll((scroll, 0));
        frame.render_widget(p, area);
    }
}

fn build_compact_overview_lines(ctx: &RenderContext<'_>) -> Vec<Line<'static>> {
    let mut lines = Vec::new();

    let (cpu_str, cpu_color) = match ctx.core.cpu.value() {
        Some(c) => {
            let alert = c.total_pct >= ctx.ui.cpu_warn_pct as f64;
            let badge = if alert { " [ALERT]" } else { "" };
            (
                format!(
                    "{:5.1}%{} (usr {:4.1}% sys {:4.1}%)  load {:.2} {:.2} {:.2}",
                    c.total_pct, badge, c.user_pct, c.system_pct, c.load_avg[0], c.load_avg[1], c.load_avg[2]
                ),
                if alert { Color::Red } else { Color::Cyan },
            )
        }
        None => (format_reading_state(&ctx.core.cpu).to_string(), Color::Cyan),
    };
    lines.push(kv_line("CPU", cpu_str, cpu_color));

    let (mem_str, mem_color) = match ctx.core.memory.value() {
        Some(m) => {
            let pct = m.used_pct();
            let alert = pct >= ctx.ui.mem_warn_pct as f64;
            let badge = if alert { " [ALERT]" } else { "" };
            (
                format!(
                    "{} / {} ({:.1}%){}  wired {}  comp {}  press {}",
                    format_bytes(m.used_bytes),
                    format_bytes(m.total_bytes),
                    pct,
                    badge,
                    format_bytes(m.wired_bytes),
                    format_bytes(m.compressed_bytes),
                    m.pressure.map(|p| p.label()).unwrap_or("--")
                ),
                if alert { Color::Red } else { Color::Magenta },
            )
        }
        None => (format_reading_state(&ctx.core.memory).to_string(), Color::Magenta),
    };
    lines.push(kv_line("Memory", mem_str, mem_color));

    let disk_str = match ctx.core.disks.value() {
        Some(d) => {
            let root_vol = d
                .volumes
                .first()
                .map(|v| format!("  {} {:.0}% used", v.mount_point, v.used_pct()))
                .unwrap_or_default();
            format!(
                "R {}  W {}{}",
                format_rate(d.total_read_bytes_per_sec),
                format_rate(d.total_write_bytes_per_sec),
                root_vol
            )
        }
        None => format_reading_state(&ctx.core.disks).to_string(),
    };
    lines.push(kv_line("Disk I/O", disk_str, Color::Yellow));

    let net_str = match ctx.core.network.value() {
        Some(n) => format!(
            "↓ {}  ↑ {}  (en* physical)",
            format_rate(n.physical_rx_bytes_per_sec),
            format_rate(n.physical_tx_bytes_per_sec)
        ),
        None => format_reading_state(&ctx.core.network).to_string(),
    };
    lines.push(kv_line("Network", net_str, Color::Green));

    let (therm_str, therm_color) = match ctx.hw.hardware.value() {
        Some(h) => {
            let fan_s = match &h.fan_status {
                FanStatus::Fanless { .. } => "Fanless".to_string(),
                FanStatus::Fans { fans } => fans
                    .iter()
                    .map(|f| {
                        f.current_rpm
                            .map(|r| format!("F{}:{:.0}rpm", f.index, r))
                            .unwrap_or_else(|| format!("F{}:--", f.index))
                    })
                    .collect::<Vec<_>>()
                    .join(" "),
                FanStatus::Unavailable { .. } => "Fans:--".to_string(),
            };
            let hot = h
                .temperatures
                .iter()
                .any(|t| t.value >= ctx.ui.temp_warn_c as f64);
            let hot_badge = if hot { " [HOT]" } else { "" };
            let cpu_peak = peak_temp_for_group(&h.temperatures, ThermalGroup::Cpu);
            let temp_s = cpu_peak
                .or_else(|| h.temperatures.iter().map(|t| t.value).reduce(f64::max))
                .map(|t| {
                    format!(
                        "Peak {}{} ({} sensors)",
                        ctx.ui.temp_unit.format_temp(t),
                        hot_badge,
                        h.temperatures.len()
                    )
                })
                .unwrap_or_else(|| "Temp:--".to_string());
            (
                format!("{temp_s}  {fan_s}"),
                if hot { Color::Red } else { Color::LightRed },
            )
        }
        None => (format_reading_state(&ctx.hw.hardware).to_string(), Color::LightRed),
    };
    lines.push(kv_line("Thermal", therm_str, therm_color));

    let gpu_prefix = ctx
        .hw
        .gpu
        .value()
        .and_then(|g| g.devices.first())
        .map(|d| {
            let u = d
                .device_util_pct
                .map(|v| format!("{v:.0}%"))
                .unwrap_or("--".into());
            format!("GPU {u}  ")
        })
        .unwrap_or_default();

    let pwr_str = match ctx.hw.power.value() {
        Some(p) => {
            let sys_in = p
                .system_input_power_w
                .map(|w| format!("  in {w:.1}W"))
                .unwrap_or_default();
            if p.has_internal_battery {
                let pct = p.charge_pct.map(|v| format!("{v:.0}%")).unwrap_or("--".into());
                let w = p
                    .battery_net_power_w
                    .map(|w| format!("{w:+.1}W"))
                    .unwrap_or("--".into());
                format!(
                    "{}{} {} ({})  net {}{}",
                    gpu_prefix,
                    p.power_source.label(),
                    pct,
                    battery_status_label(p),
                    w,
                    sys_in
                )
            } else {
                format!("{}{} (no internal battery){}", gpu_prefix, p.power_source.label(), sys_in)
            }
        }
        None => format!("{}{}", gpu_prefix, format_reading_state(&ctx.hw.power)),
    };
    lines.push(kv_line("Power", pwr_str, Color::LightCyan));

    lines
}

fn push_trend_chart(
    lines: &mut Vec<Line<'static>>,
    series: &crate::model::RingBuffer<Option<f64>>,
    inner_width: u16,
    inner_height: u16,
    reserved_rows: usize,
    max_override: Option<f64>,
    color: Color,
) {
    let chart_w = (inner_width as usize).saturating_sub(2);
    if chart_w == 0 {
        return;
    }
    let avail_rows = (inner_height as usize).saturating_sub(reserved_rows);
    if avail_rows >= 2 {
        let rows = avail_rows.min(3);
        for row in braille_chart_lines(series, chart_w, rows, max_override) {
            lines.push(Line::from(Span::styled(row, Style::default().fg(color))));
        }
    } else {
        lines.push(Line::from(Span::styled(
            sparkline_string(series, chart_w, max_override),
            Style::default().fg(color),
        )));
    }
}

fn render_cpu_card(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let cpu_alert = ctx
        .core
        .cpu
        .value()
        .is_some_and(|c| c.total_pct >= ctx.ui.cpu_warn_pct as f64);
    let mut title_spans = vec![
        Span::styled(
            " CPU ",
            Style::default()
                .fg(if cpu_alert { Color::Red } else { pal.cpu })
                .add_modifier(Modifier::BOLD),
        ),
        reading_badge_span(&ctx.core.cpu),
    ];
    if cpu_alert {
        title_spans.push(Span::styled(
            " [ALERT] ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Red)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(if cpu_alert {
            Style::default().fg(Color::Red)
        } else {
            Style::default()
        })
        .title(Line::from(title_spans));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines = Vec::new();
    match ctx.core.cpu.value() {
        Some(c) => {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("{:5.1}% ", c.total_pct),
                    Style::default()
                        .fg(pct_color(c.total_pct))
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!(
                    "usr {:4.1}%  sys {:4.1}%  idle {:4.1}%",
                    c.user_pct, c.system_pct, c.idle_pct
                )),
            ]));
            lines.push(Line::from(format!(
                "Load: {:.2}  {:.2}  {:.2}   Cores: {}P/{}L",
                c.load_avg[0],
                c.load_avg[1],
                c.load_avg[2],
                c.topology.physical_cores,
                c.topology.logical_cores
            )));
            push_trend_chart(
                &mut lines,
                &ctx.history.cpu_pct,
                inner.width,
                inner.height,
                3,
                Some(100.0),
                pal.cpu,
            );
            lines.push(Line::from(Span::styled(
                c.topology.brand.clone(),
                Style::default().fg(pal.muted),
            )));
        }
        None => {
            lines.push(Line::from(format!(
                "Status: {}",
                format_reading_state(&ctx.core.cpu)
            )));
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_mem_card(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let mem_alert = ctx
        .core
        .memory
        .value()
        .is_some_and(|m| m.used_pct() >= ctx.ui.mem_warn_pct as f64);
    let mut title_spans = vec![
        Span::styled(
            " Memory ",
            Style::default()
                .fg(if mem_alert { Color::Red } else { pal.mem })
                .add_modifier(Modifier::BOLD),
        ),
        reading_badge_span(&ctx.core.memory),
    ];
    if mem_alert {
        title_spans.push(Span::styled(
            " [ALERT] ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Red)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(if mem_alert {
            Style::default().fg(Color::Red)
        } else {
            Style::default()
        })
        .title(Line::from(title_spans));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines = Vec::new();
    match ctx.core.memory.value() {
        Some(m) => {
            let pct = m.used_pct();
            lines.push(Line::from(vec![
                Span::styled(
                    format!(
                        "{} / {} ({:.1}%)",
                        format_bytes(m.used_bytes),
                        format_bytes(m.total_bytes),
                        pct
                    ),
                    Style::default()
                        .fg(pct_color(pct))
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!(
                    "  Press: {}",
                    m.pressure.map(|p| p.label()).unwrap_or("--")
                )),
            ]));
            lines.push(Line::from(format!(
                "App {}  Wired {}  Comp {}",
                format_bytes(m.app_bytes),
                format_bytes(m.wired_bytes),
                format_bytes(m.compressed_bytes)
            )));
            lines.push(Line::from(format!(
                "Cached {}  Swap {}",
                format_bytes(m.cached_files_bytes),
                format_opt_swap(m.swap_used_bytes, m.swap_total_bytes)
            )));
            push_trend_chart(
                &mut lines,
                &ctx.history.mem_pct,
                inner.width,
                inner.height,
                3,
                Some(100.0),
                pal.mem,
            );
        }
        None => {
            lines.push(Line::from(format!(
                "Status: {}",
                format_reading_state(&ctx.core.memory)
            )));
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_disk_card(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let title = Line::from(vec![
        Span::styled(
            " Disk I/O (Physical) ",
            Style::default()
                .fg(pal.disk)
                .add_modifier(Modifier::BOLD),
        ),
        reading_badge_span(&ctx.core.disks),
    ]);
    let block = Block::default().borders(Borders::ALL).title(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines = Vec::new();
    match ctx.core.disks.value() {
        Some(d) => {
            lines.push(Line::from(vec![
                Span::styled("Read  ", Style::default().fg(pal.net)),
                Span::raw(format!("{:<12}", format_rate(d.total_read_bytes_per_sec))),
                Span::styled("Write ", Style::default().fg(pal.disk)),
                Span::raw(format_rate(d.total_write_bytes_per_sec)),
            ]));
            push_trend_chart(
                &mut lines,
                &ctx.history.disk_read_bps,
                inner.width,
                inner.height,
                3,
                None,
                pal.disk,
            );
            for v in d.volumes.iter().take(2) {
                lines.push(Line::from(format!(
                    "{:<12} {} / {} ({:.0}%)",
                    truncate_str(&v.mount_point, 12),
                    format_bytes(v.used_bytes),
                    format_bytes(v.total_bytes),
                    v.used_pct()
                )));
            }
        }
        None => {
            lines.push(Line::from(format!(
                "Status: {}",
                format_reading_state(&ctx.core.disks)
            )));
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_net_card(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let title = Line::from(vec![
        Span::styled(
            " Network (en*) ",
            Style::default()
                .fg(pal.net)
                .add_modifier(Modifier::BOLD),
        ),
        reading_badge_span(&ctx.core.network),
    ]);
    let block = Block::default().borders(Borders::ALL).title(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines = Vec::new();
    match ctx.core.network.value() {
        Some(n) => {
            lines.push(Line::from(vec![
                Span::styled("↓ ", Style::default().fg(pal.net)),
                Span::raw(format!(
                    "{:<13}",
                    format_rate(n.physical_rx_bytes_per_sec)
                )),
                Span::styled("↑ ", Style::default().fg(pal.cpu)),
                Span::raw(format_rate(n.physical_tx_bytes_per_sec)),
            ]));
            push_trend_chart(
                &mut lines,
                &ctx.history.net_rx_bps,
                inner.width,
                inner.height,
                3,
                None,
                pal.net,
            );
            let route_line = match (&n.primary_interface, &n.primary_ipv4, &n.default_gateway) {
                (Some(ifn), Some(ip), Some(gw)) => format!("{ifn} {ip}  GW {gw}"),
                (Some(ifn), Some(ip), None) => format!("{ifn} {ip}"),
                (_, Some(ip), Some(gw)) => format!("IP {ip}  GW {gw}"),
                _ => "No active IPv4 route".into(),
            };
            lines.push(Line::from(Span::styled(
                route_line,
                Style::default().fg(pal.muted),
            )));
            if let (Some(tcp), Some(udp)) = (n.tcp_sockets, n.udp_sockets) {
                lines.push(Line::from(Span::styled(
                    format!("Sockets: TCP {tcp}  UDP {udp}"),
                    Style::default().fg(pal.muted),
                )));
            }
        }
        None => {
            lines.push(Line::from(format!(
                "Status: {}",
                format_reading_state(&ctx.core.network)
            )));
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn peak_temp_for_group(sensors: &[crate::model::SensorReading], group: ThermalGroup) -> Option<f64> {
    sensors
        .iter()
        .filter(|s| s.group == group)
        .map(|s| s.value)
        .reduce(f64::max)
}

fn render_thermal_card(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let temp_alert = ctx.hw.hardware.value().is_some_and(|h| {
        h.temperatures
            .iter()
            .any(|t| t.value >= ctx.ui.temp_warn_c as f64)
    });
    let mut title_spans = vec![
        Span::styled(
            " Thermal & Fans ",
            Style::default()
                .fg(if temp_alert { Color::Red } else { pal.thermal })
                .add_modifier(Modifier::BOLD),
        ),
        reading_badge_span(&ctx.hw.hardware),
    ];
    if temp_alert {
        title_spans.push(Span::styled(
            " [HOT] ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Red)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(if temp_alert {
            Style::default().fg(Color::Red)
        } else {
            Style::default()
        })
        .title(Line::from(title_spans));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines = Vec::new();
    match ctx.hw.hardware.value() {
        Some(h) => {
            let fan_line = match &h.fan_status {
                FanStatus::Fanless { verified_by } => format!("Fans: Fanless ({verified_by})"),
                FanStatus::Fans { fans } => fans
                    .iter()
                    .map(|f| {
                        let cur = f
                            .current_rpm
                            .map(|r| format!("{r:.0}"))
                            .unwrap_or("--".into());
                        let max = f.max_rpm.map(|r| format!("/{r:.0}")).unwrap_or_default();
                        format!("F{}: {cur}{max} RPM", f.index)
                    })
                    .collect::<Vec<_>>()
                    .join("   "),
                FanStatus::Unavailable { reason } => format!("Fans: {reason}"),
            };
            lines.push(Line::from(fan_line));

            // Grouped thermal peaks for high readability
            let mut summary_parts = Vec::new();
            for grp in [
                ThermalGroup::Cpu,
                ThermalGroup::Gpu,
                ThermalGroup::Storage,
                ThermalGroup::Battery,
            ] {
                if let Some(peak) = peak_temp_for_group(&h.temperatures, grp) {
                    summary_parts.push(format!("{}:{}", grp.label(), ctx.ui.temp_unit.format_temp(peak)));
                }
            }
            if !summary_parts.is_empty() {
                lines.push(Line::from(Span::styled(
                    summary_parts.join("  "),
                    Style::default().fg(pal.disk),
                )));
            }

            if h.temperatures.is_empty() {
                lines.push(Line::from(Span::styled(
                    "Temperatures: no verified sensors yet",
                    Style::default().fg(pal.muted),
                )));
            } else {
                for t in h.temperatures.iter().take(3) {
                    lines.push(Line::from(format!(
                        "[{}] {:<18} {}",
                        t.group.label(),
                        truncate_str(&t.label, 18),
                        ctx.ui.temp_unit.format_temp(t.value)
                    )));
                }
            }
        }
        None => {
            lines.push(Line::from(format!(
                "Status: {}",
                format_reading_state(&ctx.hw.hardware)
            )));
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_power_card(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let title = Line::from(vec![
        Span::styled(
            " GPU, Power & Battery ",
            Style::default()
                .fg(pal.power)
                .add_modifier(Modifier::BOLD),
        ),
        reading_badge_span(&ctx.hw.power),
    ]);
    let block = Block::default().borders(Borders::ALL).title(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines = Vec::new();

    if let Some(g) = ctx.hw.gpu.value() {
        if let Some(dev) = g.devices.first() {
            let util = dev
                .device_util_pct
                .map(|u| format!("{u:.0}%"))
                .unwrap_or("--".into());
            let freq = ctx
                .hw
                .soc
                .value()
                .and_then(|s| s.gpu_active_freq_mhz)
                .map(|m| format!(" @ {m:.0}MHz"))
                .unwrap_or_default();
            lines.push(Line::from(format!(
                "GPU: {} ({util}{freq})",
                truncate_str(&dev.name, 24)
            )));
        }
    }

    if let Some(soc) = ctx.hw.soc.value() {
        let pwr_str = soc
            .power_domains
            .iter()
            .map(|d| match (d.state, d.watts) {
                (PowerDomainState::Valid, Some(w)) => format!("{}:{w:.1}W", d.name),
                (PowerDomainState::Held, Some(w)) => format!("{}:~{w:.1}W", d.name),
                (PowerDomainState::Calibrating, _) => format!("{}:cal", d.name),
                (PowerDomainState::Frozen, _) => format!("{}:frz", d.name),
                _ => format!("{}:--", d.name),
            })
            .collect::<Vec<_>>()
            .join(" ");
        if !pwr_str.is_empty() {
            lines.push(Line::from(format!("SoC: {pwr_str}")));
        }
    }

    match ctx.hw.power.value() {
        Some(p) => {
            if p.has_internal_battery {
                let pct = p.charge_pct.map(|v| format!("{v:.0}%")).unwrap_or("--".into());
                let net_w = p
                    .battery_net_power_w
                    .map(|w| format!("{w:+.1}W"))
                    .unwrap_or("--".into());
                lines.push(Line::from(format!(
                    "{} {} ({})  net {}",
                    p.power_source.label(),
                    pct,
                    battery_status_label(p),
                    net_w
                )));
                let health = p
                    .health_pct
                    .map(|h| format!("{h:.1}%"))
                    .unwrap_or("--".into());
                let cycles = p
                    .cycle_count
                    .map(|c| c.to_string())
                    .unwrap_or("--".into());
                let sys_in = p
                    .system_input_power_w
                    .map(|w| format!("  SysIn:{w:.1}W"))
                    .unwrap_or_default();
                lines.push(Line::from(format!(
                    "Health:{health}  Cyc:{cycles}{sys_in}"
                )));
            } else {
                let sys_in = p
                    .system_input_power_w
                    .map(|w| format!("  SysIn:{w:.1}W"))
                    .unwrap_or_default();
                lines.push(Line::from(format!(
                    "Source: {} (no battery){}",
                    p.power_source.label(),
                    sys_in
                )));
            }
        }
        None => {
            lines.push(Line::from(format!(
                "Power: {}",
                format_reading_state(&ctx.hw.power)
            )));
        }
    }

    if let Some(bt) = ctx.hw.bluetooth.value() {
        if !bt.devices.is_empty() {
            let bt_s = bt
                .devices
                .iter()
                .take(2)
                .map(|d| format!("{} {}", truncate_str(&d.name, 16), d.format_battery_summary()))
                .collect::<Vec<_>>()
                .join("  ");
            lines.push(Line::from(Span::styled(
                format!("BT: {bt_s}"),
                Style::default().fg(pal.accent),
            )));
        }
    }

    if lines.len() < 4 {
        if let Some(h) = ctx.hw.hardware.value() {
            for ps in h.power_sensors.iter().take(4 - lines.len()) {
                lines.push(Line::from(format!(
                    "{:<18} {:6.2} {} ({})",
                    truncate_str(&ps.label, 18),
                    ps.value,
                    ps.unit,
                    ps.key
                )));
            }
        }
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

// ============================================================================
// [2] CPU & Memory Detail
// ============================================================================

fn render_cpu_mem(frame: &mut Frame, area: Rect, ctx: &mut RenderContext<'_>) {
    let mut lines = Vec::new();
    lines.push(Line::from(Span::styled(
        "CPU Detail",
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    )));

    match ctx.core.cpu.value() {
        Some(c) => {
            lines.push(Line::from(format!(
                "{} ({}) — {} physical / {} logical cores",
                c.topology.brand,
                c.topology.arch,
                c.topology.physical_cores,
                c.topology.logical_cores
            )));
            if !c.topology.perf_levels.is_empty() {
                let lvls = c
                    .topology
                    .perf_levels
                    .iter()
                    .map(|l| format!("{}: {}P/{}L", l.name, l.physical_cores, l.logical_cores))
                    .collect::<Vec<_>>()
                    .join("  |  ");
                lines.push(Line::from(format!("Perf Levels: {lvls}")));
            }
            lines.push(Line::from(format!(
                "Aggregate: {:5.1}%  (user {:4.1}%, sys {:4.1}%, nice {:4.1}%, idle {:4.1}%)  Load: {:.2} {:.2} {:.2}",
                c.total_pct,
                c.user_pct,
                c.system_pct,
                c.nice_pct,
                c.idle_pct,
                c.load_avg[0],
                c.load_avg[1],
                c.load_avg[2]
            )));
            lines.push(Line::from(""));
            let bar_w = (area.width as usize).saturating_sub(36).clamp(10, 40);
            for core in &c.cores {
                lines.push(Line::from(vec![
                    Span::raw(format!("Core {:>2} ", core.core_index)),
                    Span::styled(
                        pct_bar(core.total_pct, bar_w),
                        Style::default().fg(pct_color(core.total_pct)),
                    ),
                    Span::raw(format!(
                        " {:5.1}% (u:{:4.1} s:{:4.1})",
                        core.total_pct, core.user_pct, core.system_pct
                    )),
                ]));
            }
        }
        None => lines.push(Line::from(format!(
            "CPU: {}",
            format_reading_state(&ctx.core.cpu)
        ))),
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "Memory Detail",
        Style::default()
            .fg(Color::Magenta)
            .add_modifier(Modifier::BOLD),
    )));
    match ctx.core.memory.value() {
        Some(m) => {
            lines.push(Line::from(format!(
                "Used: {} / {} ({:.1}%)  [formula: {}]",
                format_bytes(m.used_bytes),
                format_bytes(m.total_bytes),
                m.used_pct(),
                m.used_formula
            )));
            lines.push(Line::from(format!(
                "App: {}   Wired: {}   Compressed: {}   Cached Files: {}",
                format_bytes(m.app_bytes),
                format_bytes(m.wired_bytes),
                format_bytes(m.compressed_bytes),
                format_bytes(m.cached_files_bytes)
            )));
            lines.push(Line::from(format!(
                "Active: {}   Inactive: {}   Free (incl. speculative): {}   Speculative: {}   Purgeable: {}",
                format_bytes(m.active_bytes),
                format_bytes(m.inactive_bytes),
                format_bytes(m.free_bytes),
                format_bytes(m.speculative_bytes),
                format_bytes(m.purgeable_bytes)
            )));
            lines.push(Line::from(format!(
                "Swap: {}   SwapIns: {}   SwapOuts: {}   Pressure: {}",
                format_opt_swap(m.swap_used_bytes, m.swap_total_bytes),
                m.swapins_total,
                m.swapouts_total,
                m.pressure.map(|p| p.label()).unwrap_or("--")
            )));
        }
        None => lines.push(Line::from(format!(
            "Memory: {}",
            format_reading_state(&ctx.core.memory)
        ))),
    }

    let inner_h = area.height.saturating_sub(2) as usize;
    let scroll = ctx.ui.clamp_scroll(lines.len(), inner_h);
    let p = Paragraph::new(lines)
        .block(Block::default().borders(Borders::ALL).title(" CPU & Memory "))
        .scroll((scroll, 0));
    frame.render_widget(p, area);
}

// ============================================================================
// [3] Disks Detail
// ============================================================================

fn render_disks(frame: &mut Frame, area: Rect, ctx: &mut RenderContext<'_>) {
    let mut lines = Vec::new();
    match ctx.core.disks.value() {
        Some(d) => {
            let hidden_virt = if ctx.ui.hide_virtual_disks {
                d.devices.iter().filter(|dev| dev.is_virtual).count()
            } else {
                0
            };
            let header_note = if hidden_virt > 0 {
                format!("Block Devices (hiding {hidden_virt} virtual; press 'v' to toggle)")
            } else {
                "Block Devices (IOBlockStorageDriver; overview totals sum physical only; 'v' hides virtual)".into()
            };
            lines.push(Line::from(Span::styled(
                header_note,
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::from(format!(
                "{:<16} {:<6} {:>12} {:>12} {:>8} {:>8} {:>11} {:>11}",
                "Device", "Type", "Read/s", "Write/s", "R IOPS", "W IOPS", "Total R", "Total W"
            )));
            for dev in d
                .devices
                .iter()
                .filter(|dev| !ctx.ui.hide_virtual_disks || !dev.is_virtual)
            {
                let kind = if dev.is_virtual { "virt" } else { "phys" };
                lines.push(Line::from(format!(
                    "{:<16} {:<6} {:>12} {:>12} {:>8} {:>8} {:>11} {:>11}",
                    truncate_str(&dev.name, 16),
                    kind,
                    format_rate(dev.read_bytes_per_sec),
                    format_rate(dev.write_bytes_per_sec),
                    dev.read_iops
                        .map(|v| format!("{v:.0}"))
                        .unwrap_or("--".into()),
                    dev.write_iops
                        .map(|v| format!("{v:.0}"))
                        .unwrap_or("--".into()),
                    format_bytes(dev.total_read_bytes),
                    format_bytes(dev.total_write_bytes),
                )));
            }

            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "Mounted Volumes (used=total-bfree, avail=bavail; APFS container-checked)",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::from(format!(
                "{:<22} {:<8} {:>11} {:>11} {:>11} {:>7}",
                "Mount", "FS", "Used", "Avail", "Total", "Use%"
            )));
            for v in &d.volumes {
                lines.push(Line::from(format!(
                    "{:<22} {:<8} {:>11} {:>11} {:>11} {:>6.1}%",
                    truncate_str(&v.mount_point, 22),
                    truncate_str(&v.fs_type, 8),
                    format_bytes(v.used_bytes),
                    format_bytes(v.available_bytes),
                    format_bytes(v.total_bytes),
                    v.used_pct()
                )));
            }
        }
        None => lines.push(Line::from(format!(
            "Disks: {}",
            format_reading_state(&ctx.core.disks)
        ))),
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "NVMe SMART Health (on-demand · press 's' to query)",
        Style::default()
            .fg(Color::Green)
            .add_modifier(Modifier::BOLD),
    )));
    if ctx.smart_in_flight {
        lines.push(Line::from(Span::styled(
            "Querying NVMe SMART health logs...",
            Style::default().fg(Color::Yellow),
        )));
    }
    match ctx.smart {
        None => {
            if !ctx.smart_in_flight {
                lines.push(Line::from(Span::styled(
                    "Not queried yet (press 's' to run non-root NVMe SMART check)",
                    Style::default().fg(Color::DarkGray),
                )));
            }
        }
        Some(reading) => match reading.value() {
            Some(snap) if !snap.devices.is_empty() => {
                for dev in &snap.devices {
                    let model = dev.model.as_deref().unwrap_or(&dev.device_name);
                    let bus = dev.interconnect.as_deref().unwrap_or("unknown");
                    if let Some(ref h) = dev.health {
                        let temp = h
                            .temperature_c
                            .map(|t| ctx.ui.temp_unit.format_temp(t))
                            .unwrap_or("--".into());
                        lines.push(Line::from(format!(
                            "{} [{}] ({} ms) — Temp:{}  Used:{}%  Spare:{}%  CritWarn:0x{:02x}",
                            model,
                            bus,
                            dev.elapsed_ms,
                            temp,
                            h.percentage_used,
                            h.available_spare_pct,
                            h.critical_warning
                        )));
                        let read_s = h
                            .data_read_bytes
                            .map(format_bytes_u128)
                            .unwrap_or_else(|| "--".into());
                        let written_s = h
                            .data_written_bytes
                            .map(format_bytes_u128)
                            .unwrap_or_else(|| "--".into());
                        lines.push(Line::from(format!(
                            "  Read:{}  Written:{}  Hours:{}  Cycles:{}  UnsafeShut:{}  MediaErr:{}",
                            read_s,
                            written_s,
                            h.power_on_hours,
                            h.power_cycles,
                            h.unsafe_shutdowns,
                            h.media_errors
                        )));
                    } else {
                        lines.push(Line::from(format!(
                            "{} [{}] ({} ms) — {}",
                            model, bus, dev.elapsed_ms, dev.detail
                        )));
                    }
                }
            }
            Some(_) => lines.push(Line::from("No non-virtual storage devices found")),
            None => lines.push(Line::from(format!(
                "SMART: {}",
                format_reading_state(reading)
            ))),
        },
    }

    let inner_h = area.height.saturating_sub(2) as usize;
    let scroll = ctx.ui.clamp_scroll(lines.len(), inner_h);
    let p = Paragraph::new(lines)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Disks & Volumes "),
        )
        .scroll((scroll, 0));
    frame.render_widget(p, area);
}

// ============================================================================
// [4] Network Detail
// ============================================================================

fn render_network(frame: &mut Frame, area: Rect, ctx: &mut RenderContext<'_>) {
    let mut lines = Vec::new();

    lines.push(Line::from(Span::styled(
        "Wi-Fi Link (CoreWLAN · link rate in Mbps, never requests Location permission)",
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    )));
    match ctx.hw.wifi.value() {
        Some(w) if w.associated => {
            let rssi = w.rssi_dbm.map(|v| format!("{v} dBm")).unwrap_or("--".into());
            let noise = w.noise_dbm.map(|v| format!("{v} dBm")).unwrap_or("--".into());
            let snr = w.snr_db.map(|v| format!("{v} dB")).unwrap_or("--".into());
            let rate = w
                .tx_rate_mbps
                .map(|r| format!("{r:.0} Mbps"))
                .unwrap_or("--".into());
            let ch = w
                .channel_number
                .map(|c| format!("ch {c}"))
                .unwrap_or("--".into());
            let band = w.band.as_deref().unwrap_or("--");
            let width = w
                .channel_width_mhz
                .map(|m| format!("{m}MHz"))
                .unwrap_or("--".into());
            let phy = w.phy_mode.as_deref().unwrap_or("--");
            let ssid = w.ssid.as_deref().unwrap_or("<redacted>");
            lines.push(Line::from(format!(
                "{}  SSID:{}  Link:{} ({})  {} / {} / {}",
                w.interface_name, ssid, rate, phy, ch, band, width
            )));
            lines.push(Line::from(format!(
                "Signal RSSI:{}   Noise:{}   SNR:{}",
                rssi, noise, snr
            )));
        }
        Some(w) => {
            let state = if w.power_on { "not associated" } else { "powered off" };
            lines.push(Line::from(format!("{}  Wi-Fi {}", w.interface_name, state)));
        }
        None => lines.push(Line::from(format!(
            "Wi-Fi: {}",
            format_reading_state(&ctx.hw.wifi)
        ))),
    }
    lines.push(Line::from(""));

    match ctx.core.network.value() {
        Some(n) => {
            let pal = ctx.ui.theme.palette();
            lines.push(Line::from(format!(
                "Physical (en*) Total:  ↓ {}   ↑ {}   (tunnels/bridges listed separately to avoid double-count)",
                format_rate(n.physical_rx_bytes_per_sec),
                format_rate(n.physical_tx_bytes_per_sec)
            )));
            let gw = n.default_gateway.as_deref().unwrap_or("--");
            let ip = n.primary_ipv4.as_deref().unwrap_or("--");
            let pif = n.primary_interface.as_deref().unwrap_or("--");
            let tcp = n.tcp_sockets.map(|v| v.to_string()).unwrap_or("--".into());
            let udp = n.udp_sockets.map(|v| v.to_string()).unwrap_or("--".into());
            lines.push(Line::from(format!(
                "Route: Primary={pif} ({ip})   Gateway={gw}   Sockets: TCP {tcp} / UDP {udp}"
            )));
            let chart_w = (area.width as usize).saturating_sub(6).min(76);
            if chart_w >= 16 {
                for row in braille_chart_lines(&ctx.history.net_rx_bps, chart_w, 2, None) {
                    lines.push(Line::from(Span::styled(row, Style::default().fg(pal.net))));
                }
            }
            let hidden_down = if ctx.ui.hide_inactive_interfaces {
                n.interfaces
                    .iter()
                    .filter(|i| !(i.is_up && i.is_running))
                    .count()
            } else {
                0
            };
            if hidden_down > 0 {
                lines.push(Line::from(Span::styled(
                    format!("Hiding {hidden_down} inactive interfaces (press 'v' to show all)"),
                    Style::default().fg(pal.muted),
                )));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(format!(
                "{:<10} {:<8} {:<5} {:<15} {:>11} {:>11} {:>11} {:>11}",
                "Interface", "Kind", "State", "IPv4", "RX/s", "TX/s", "Total RX", "Total TX"
            )));
            for iface in n
                .interfaces
                .iter()
                .filter(|i| !ctx.ui.hide_inactive_interfaces || (i.is_up && i.is_running))
            {
                let state = if iface.is_up && iface.is_running {
                    "UP"
                } else if iface.is_up {
                    "up"
                } else {
                    "down"
                };
                lines.push(Line::from(format!(
                    "{:<10} {:<8} {:<5} {:<15} {:>11} {:>11} {:>11} {:>11}",
                    truncate_str(&iface.name, 10),
                    iface.kind.label(),
                    state,
                    iface.ipv4.as_deref().unwrap_or("--"),
                    format_rate(iface.rx_bytes_per_sec),
                    format_rate(iface.tx_bytes_per_sec),
                    format_bytes(iface.total_rx_bytes),
                    format_bytes(iface.total_tx_bytes)
                )));
            }
        }
        None => lines.push(Line::from(format!(
            "Network: {}",
            format_reading_state(&ctx.core.network)
        ))),
    }

    let inner_h = area.height.saturating_sub(2) as usize;
    let scroll = ctx.ui.clamp_scroll(lines.len(), inner_h);
    let p = Paragraph::new(lines)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Network Interfaces "),
        )
        .scroll((scroll, 0));
    frame.render_widget(p, area);
}

// ============================================================================
// [5] Hardware & Capabilities Detail
// ============================================================================

fn render_hardware(frame: &mut Frame, area: Rect, ctx: &mut RenderContext<'_>) {
    let mut lines = Vec::new();

    // 1. GPU section (IOAccelerator)
    lines.push(Line::from(Span::styled(
        "GPU Devices (IOAccelerator)",
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    )));
    match ctx.hw.gpu.value() {
        Some(g) => {
            for dev in &g.devices {
                let util = dev
                    .device_util_pct
                    .map(|u| format!("{u:.0}%"))
                    .unwrap_or("--".into());
                let rend = dev
                    .renderer_util_pct
                    .map(|u| format!("{u:.0}%"))
                    .unwrap_or("--".into());
                let tiler = dev
                    .tiler_util_pct
                    .map(|u| format!("{u:.0}%"))
                    .unwrap_or("--".into());
                let mem_desc = match dev.kind {
                    crate::model::GpuKind::Discrete => {
                        if let Some(vtot) = dev.vram_total_bytes {
                            let vused = dev.vram_used_bytes.map(format_bytes).unwrap_or("--".into());
                            format!("VRAM: {vused}/{}", format_bytes(vtot))
                        } else {
                            "VRAM: --".into()
                        }
                    }
                    crate::model::GpuKind::Integrated => {
                        let s_use = dev
                            .shared_mem_in_use_bytes
                            .map(format_bytes)
                            .unwrap_or("--".into());
                        if let Some(vmax) = dev.vram_total_bytes {
                            format!("Shared: {s_use} (max {})", format_bytes(vmax))
                        } else {
                            format!("Shared: {s_use}")
                        }
                    }
                    _ => {
                        let s_use = dev
                            .shared_mem_in_use_bytes
                            .map(format_bytes)
                            .unwrap_or("--".into());
                        let s_alloc = dev
                            .shared_mem_alloc_bytes
                            .map(format_bytes)
                            .unwrap_or("--".into());
                        format!("Shared: {s_use} (alloc {s_alloc})")
                    }
                };
                lines.push(Line::from(format!(
                    "{} [{}]  Util:{util}  Rend:{rend}  Tiler:{tiler}  {mem_desc}",
                    dev.name,
                    dev.kind.label()
                )));
            }
        }
        None => lines.push(Line::from(format!(
            "GPU: {}",
            format_reading_state(&ctx.hw.gpu)
        ))),
    }

    // 2. Apple Silicon SoC Frequency & Power (IOReport + pmgr)
    if let Some(soc) = ctx.hw.soc.value() {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Apple Silicon SoC Telemetry (IOReport + pmgr)",
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )));
        for cl in &soc.clusters {
            let f = cl
                .active_freq_mhz
                .map(|m| format!("{m:.0} MHz"))
                .unwrap_or("--".into());
            let max = cl
                .max_freq_mhz
                .map(|m| format!(" / {m:.0} MHz"))
                .unwrap_or_default();
            lines.push(Line::from(format!(
                "Cluster {:<10} active {:5.1}%   freq {}{}",
                cl.name, cl.active_pct, f, max
            )));
        }
        if soc.gpu_active_pct.is_some() || soc.gpu_active_freq_mhz.is_some() {
            let ga = soc
                .gpu_active_pct
                .map(|v| format!("{v:5.1}%"))
                .unwrap_or("--".into());
            let gf = soc
                .gpu_active_freq_mhz
                .map(|m| format!("{m:.0} MHz"))
                .unwrap_or("--".into());
            let gmax = soc
                .gpu_max_freq_mhz
                .map(|m| format!(" / {m:.0} MHz"))
                .unwrap_or_default();
            lines.push(Line::from(format!(
                "GPU Cluster        active {ga}   freq {gf}{gmax}"
            )));
        }
        if !soc.power_domains.is_empty() {
            let p_desc = soc
                .power_domains
                .iter()
                .map(|d| match (d.state, d.watts) {
                    (PowerDomainState::Valid, Some(w)) => format!("{}: {w:.2} W", d.name),
                    (PowerDomainState::Held, Some(w)) => format!("{}: ~{w:.2} W (held)", d.name),
                    (PowerDomainState::Calibrating, _) => format!("{}: [calibrating]", d.name),
                    (PowerDomainState::Frozen, _) => format!("{}: [frozen]", d.name),
                    _ => format!("{}: --", d.name),
                })
                .collect::<Vec<_>>()
                .join("   ");
            lines.push(Line::from(format!("SoC Power: {p_desc}")));
        }
    }

    // 3. Power & Battery
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "Power & Battery",
        Style::default()
            .fg(Color::LightCyan)
            .add_modifier(Modifier::BOLD),
    )));
    if let Some(p) = ctx.hw.power.value() {
        lines.push(Line::from(format!(
            "Source: {}  Status: {}  Charge: {}  Health: {}  Cycles: {}  Temp: {}",
            p.power_source.label(),
            if p.has_internal_battery {
                battery_status_label(p)
            } else {
                "No Battery"
            },
            p.charge_pct
                .map(|v| format!("{v:.1}%"))
                .unwrap_or("--".into()),
            p.health_pct
                .map(|h| format!("{h:.1}%"))
                .unwrap_or("--".into()),
            p.cycle_count
                .map(|c| c.to_string())
                .unwrap_or("--".into()),
            p.battery_temp_c
                .map(|t| ctx.ui.temp_unit.format_temp(t))
                .unwrap_or("--".into()),
        )));
        lines.push(Line::from(format!(
            "Battery Net: {} ({}/{})   Adapter Rated: {}   System Input: {}   System Load: {}",
            p.battery_net_power_w
                .map(|w| format!("{w:+.2}W"))
                .unwrap_or("--".into()),
            p.voltage_v
                .map(|v| format!("{v:.2}V"))
                .unwrap_or("--".into()),
            p.amperage_a
                .map(|a| format!("{a:+.2}A"))
                .unwrap_or("--".into()),
            p.adapter_rated_watts
                .map(|w| format!("{w:.0}W"))
                .unwrap_or("--".into()),
            p.system_input_power_w
                .map(|w| format!("{w:.2}W"))
                .unwrap_or("--".into()),
            p.system_load_power_w
                .map(|w| format!("{w:.2}W"))
                .unwrap_or("--".into()),
        )));
    } else {
        lines.push(Line::from(format!(
            "Power: {}",
            format_reading_state(&ctx.hw.power)
        )));
    }

    // 4. Fans & Thermal Sensors
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "Fans & Thermal Sensors (SMC / IOHID)",
        Style::default()
            .fg(Color::LightRed)
            .add_modifier(Modifier::BOLD),
    )));
    match ctx.hw.hardware.value() {
        Some(h) => {
            match &h.fan_status {
                FanStatus::Fanless { verified_by } => {
                    lines.push(Line::from(format!("Fans: Fanless ({verified_by})")))
                }
                FanStatus::Fans { fans } => {
                    for f in fans {
                        lines.push(Line::from(format!(
                            "Fan #{}: current={} RPM  min={} RPM  max={} RPM",
                            f.index,
                            f.current_rpm
                                .map(|v| format!("{v:.0}"))
                                .unwrap_or("--".into()),
                            f.min_rpm
                                .map(|v| format!("{v:.0}"))
                                .unwrap_or("--".into()),
                            f.max_rpm
                                .map(|v| format!("{v:.0}"))
                                .unwrap_or("--".into()),
                        )));
                    }
                }
                FanStatus::Unavailable { reason } => {
                    lines.push(Line::from(format!("Fans: unavailable ({reason})")))
                }
            }

            if !h.power_sensors.is_empty() {
                lines.push(Line::from(""));
                lines.push(Line::from(Span::styled(
                    "SMC Power Sensors",
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                )));
                for ps in &h.power_sensors {
                    lines.push(Line::from(format!(
                        "{:<8} {:<24} {:7.2} {}  ({})",
                        ps.key, ps.label, ps.value, ps.unit, ps.source
                    )));
                }
            }

            if !h.temperatures.is_empty() {
                lines.push(Line::from(""));
                let hot_thresh = ctx.ui.temp_warn_c as f64;
                for t in &h.temperatures {
                    let row_str = format!(
                        "[{:<7}] {:<24} {:>7}  [{}]",
                        t.group.label(),
                        truncate_str(&t.label, 24),
                        ctx.ui.temp_unit.format_temp(t.value),
                        t.source
                    );
                    if t.value >= hot_thresh {
                        lines.push(Line::from(Span::styled(
                            format!("{row_str}  [HOT]"),
                            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                        )));
                    } else {
                        lines.push(Line::from(row_str));
                    }
                }
            }

            if let Some(bt) = ctx.hw.bluetooth.value() {
                lines.push(Line::from(""));
                lines.push(Line::from(Span::styled(
                    "Wireless / Bluetooth Peripherals (HID + AirPods/Audio, zero-sudo)",
                    Style::default()
                        .fg(ctx.ui.theme.palette().accent)
                        .add_modifier(Modifier::BOLD),
                )));
                if bt.devices.is_empty() {
                    lines.push(Line::from("  No battery-reporting wireless peripherals connected"));
                } else {
                    for d in &bt.devices {
                        let tr = d.transport.as_deref().unwrap_or("Bluetooth");
                        lines.push(Line::from(format!(
                            "  {:<28} {:<20} [{}]",
                            truncate_str(&d.name, 28),
                            d.format_battery_summary(),
                            tr
                        )));
                    }
                }
            }

            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "Backend Capabilities",
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            )));
            for cap in &h.capabilities {
                let color = match cap.status {
                    CapabilityStatus::Available => Color::Green,
                    CapabilityStatus::Degraded => Color::Yellow,
                    CapabilityStatus::Unavailable => Color::DarkGray,
                };
                lines.push(Line::from(vec![
                    Span::styled(format!("{:<20} ", cap.domain), Style::default().fg(color)),
                    Span::raw(format!("[{:?}] {} — {}", cap.status, cap.source, cap.detail)),
                ]));
            }
        }
        None => lines.push(Line::from(format!(
            "Hardware: {}",
            format_reading_state(&ctx.hw.hardware)
        ))),
    }

    let inner_h = area.height.saturating_sub(2) as usize;
    let scroll = ctx.ui.clamp_scroll(lines.len(), inner_h);
    let p = Paragraph::new(lines)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Hardware Telemetry & Capabilities "),
        )
        .scroll((scroll, 0));
    frame.render_widget(p, area);
}

// ============================================================================
// [6] Processes (On-demand scan active only on this tab; responsive columns)
// ============================================================================

fn render_processes(frame: &mut Frame, area: Rect, ctx: &mut RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let mode_lbl = if ctx.ui.proc_tree { "tree" } else { "flat" };
    let block = Block::default().borders(Borders::ALL).title(format!(
        " Processes (on-demand · {} · sort: {}) ",
        mode_lbl,
        ctx.ui.proc_sort.label()
    ));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let Some(snap) = ctx.procs.value() else {
        ctx.ui.max_scroll = 0;
        ctx.ui.scroll = 0;
        ctx.ui.proc_selected_key = None;
        ctx.ui.proc_selected_info = None;
        ctx.ui.proc_nav_delta = 0;
        ctx.ui.proc_select_first = false;
        let msg = Paragraph::new(format!(
            "Process scanner: {} (runs only while this tab is open)",
            format_reading_state(ctx.procs)
        ));
        frame.render_widget(msg, inner);
        return;
    };

    let filter_lower = ctx.ui.proc_filter.to_lowercase();
    let mut list: Vec<_> = snap
        .processes
        .iter()
        .filter(|p| {
            filter_lower.is_empty()
                || p.name.to_lowercase().contains(&filter_lower)
                || p.pid.to_string().contains(&filter_lower)
        })
        .collect();

    match ctx.ui.proc_sort {
        ProcessSort::Cpu => list.sort_by(|a, b| {
            b.cpu_pct
                .unwrap_or(-1.0)
                .total_cmp(&a.cpu_pct.unwrap_or(-1.0))
                .then_with(|| b.rss_bytes.cmp(&a.rss_bytes))
        }),
        ProcessSort::Memory => list.sort_by(|a, b| b.rss_bytes.cmp(&a.rss_bytes)),
        ProcessSort::Pid => list.sort_by(|a, b| a.pid.cmp(&b.pid)),
    }

    let ordered: Vec<(usize, &crate::model::ProcessInfo)> = if ctx.ui.proc_tree {
        build_process_tree(&list)
    } else {
        list.into_iter().map(|p| (0usize, p)).collect()
    };

    // Reserve 1 line for header; guarantee at least 1 visible data row when inner.height >= 2
    let visible_rows = (inner.height as usize).saturating_sub(1).max(1);
    let nav_delta = std::mem::take(&mut ctx.ui.proc_nav_delta);
    let select_first = std::mem::take(&mut ctx.ui.proc_select_first);

    let selected_idx: Option<usize> = if ordered.is_empty() {
        ctx.ui.proc_selected_key = None;
        ctx.ui.proc_selected_info = None;
        ctx.ui.scroll = 0;
        ctx.ui.max_scroll = 0;
        None
    } else {
        // Resolve selection by process identity `(pid, start_time_sec, start_time_usec)` so live
        // CPU/RSS re-sorting NEVER silently switches the selected target to a different process.
        let current_idx = ctx.ui.proc_selected_key.and_then(|key| {
            ordered.iter().position(|(_, p)| {
                (p.pid, p.start_time_sec, p.start_time_usec) == key
            })
        });

        let resolved_idx = if select_first {
            Some(0)
        } else if let Some(idx) = current_idx {
            let next = (idx as isize + nav_delta as isize).clamp(0, (ordered.len() - 1) as isize)
                as usize;
            Some(next)
        } else if nav_delta != 0 {
            let base = (ctx.ui.scroll as usize).min(ordered.len() - 1);
            let next = if nav_delta > 0 {
                (base + nav_delta as usize - 1).min(ordered.len() - 1)
            } else {
                base.saturating_sub(nav_delta.unsigned_abs() as usize)
            };
            Some(next)
        } else {
            // Previously selected process exited or no selection yet: clear rather than silently re-targeting
            None
        };

        if let Some(idx) = resolved_idx {
            let sel = ordered[idx].1;
            ctx.ui.proc_selected_key = Some((sel.pid, sel.start_time_sec, sel.start_time_usec));
            ctx.ui.proc_selected_info = Some((
                sel.pid,
                sel.start_time_sec,
                sel.start_time_usec,
                sel.name.clone(),
            ));
            let cur_scroll = ctx.ui.scroll as usize;
            if idx < cur_scroll {
                ctx.ui.scroll = idx.min(u16::MAX as usize) as u16;
            } else if idx >= cur_scroll + visible_rows {
                let new_scroll = idx + 1 - visible_rows;
                ctx.ui.scroll = new_scroll.min(u16::MAX as usize) as u16;
            }
        } else {
            ctx.ui.proc_selected_key = None;
            ctx.ui.proc_selected_info = None;
        }
        resolved_idx
    };
    let skip = ctx.ui.clamp_scroll(ordered.len(), visible_rows) as usize;
    let sel_style = Style::default()
        .fg(pal.tab_active_fg)
        .bg(pal.tab_active_bg)
        .add_modifier(Modifier::BOLD);

    let format_name = |depth: usize, name: &str| -> String {
        if depth == 0 {
            name.to_string()
        } else {
            let capped = depth.min(6);
            let indent = "  ".repeat(capped.saturating_sub(1));
            format!("{indent}└─ {name}")
        }
    };

    if inner.width < 32 {
        // Ultra-narrow mode (down to 20-col terminal): keep PID + NAME only
        let rows = ordered
            .into_iter()
            .enumerate()
            .skip(skip)
            .take(visible_rows)
            .map(|(idx, (depth, p))| {
                let row = Row::new(vec![
                    Cell::from(format!("{:>6}", p.pid)),
                    Cell::from(format_name(depth, &p.name)),
                ]);
                if selected_idx == Some(idx) { row.style(sel_style) } else { row }
            });
        let header = Row::new(vec!["   PID", "NAME"])
            .style(Style::default().fg(pal.accent).add_modifier(Modifier::BOLD));
        let table = Table::new(rows, [Constraint::Length(6), Constraint::Min(4)]).header(header);
        frame.render_widget(table, inner);
    } else if inner.width < 52 {
        let rows = ordered
            .into_iter()
            .enumerate()
            .skip(skip)
            .take(visible_rows)
            .map(|(idx, (depth, p))| {
                let row = Row::new(vec![
                    Cell::from(format!("{:>6}", p.pid)),
                    Cell::from(
                        p.cpu_pct
                            .map(|c| format!("{c:>5.1}%"))
                            .unwrap_or_else(|| "   --".into()),
                    ),
                    Cell::from(format!("{:>8}", format_bytes(p.rss_bytes))),
                    Cell::from(format_name(depth, &p.name)),
                ]);
                if selected_idx == Some(idx) { row.style(sel_style) } else { row }
            });
        let header = Row::new(vec!["   PID", "  CPU%", "     RSS", "NAME"])
            .style(Style::default().fg(pal.accent).add_modifier(Modifier::BOLD));
        let table = Table::new(
            rows,
            [
                Constraint::Length(6),
                Constraint::Length(7),
                Constraint::Length(9),
                Constraint::Min(6),
            ],
        )
        .header(header);
        frame.render_widget(table, inner);
    } else {
        let rows = ordered
            .into_iter()
            .enumerate()
            .skip(skip)
            .take(visible_rows)
            .map(|(idx, (depth, p))| {
                let row = Row::new(vec![
                    Cell::from(format!("{:>6}", p.pid)),
                    Cell::from(
                        p.cpu_pct
                            .map(|c| format!("{c:>6.1}%"))
                            .unwrap_or_else(|| "    --".into()),
                    ),
                    Cell::from(format!("{:>10}", format_bytes(p.rss_bytes))),
                    Cell::from(format!("{:>4}", p.threads)),
                    Cell::from(format_name(depth, &p.name)),
                ]);
                if selected_idx == Some(idx) { row.style(sel_style) } else { row }
            });

        let header = Row::new(vec!["   PID", "   CPU%", "       RSS", " THR", "NAME"])
            .style(Style::default().fg(pal.accent).add_modifier(Modifier::BOLD));

        let table = Table::new(
            rows,
            [
                Constraint::Length(7),
                Constraint::Length(8),
                Constraint::Length(11),
                Constraint::Length(5),
                Constraint::Min(10),
            ],
        )
        .header(header);

        frame.render_widget(table, inner);
    }
}

/// Pre-wraps styled `Line`s by whole-line grapheme cluster display width so rendered height and scroll limits
/// never diverge, preserving wide characters, combining sequences, and cross-span grapheme clusters with styles.
fn wrap_lines_to_width(lines: Vec<Line<'static>>, width: u16) -> Vec<Line<'static>> {
    let max_w = (width as usize).max(1);
    let mut out = Vec::with_capacity(lines.len());

    for line in lines {
        if line.spans.is_empty() {
            out.push(Line::default());
            continue;
        }

        let mut full = String::new();
        let mut ranges: Vec<(usize, usize, Style)> = Vec::with_capacity(line.spans.len());
        for span in line.spans {
            let start = full.len();
            full.push_str(&span.content);
            let end = full.len();
            if end > start {
                ranges.push((start, end, span.style));
            }
        }
        if full.is_empty() {
            out.push(Line::default());
            continue;
        }

        let mut cur_spans: Vec<(Style, String)> = Vec::new();
        let mut cur_w = 0usize;
        let mut span_idx = 0usize;

        for (g_start, g) in full.grapheme_indices(true) {
            let g_end = g_start + g.len();
            let gw = g.width();

            if cur_w > 0 && cur_w + gw > max_w {
                out.push(Line::from(
                    cur_spans
                        .drain(..)
                        .map(|(st, s)| Span::styled(s, st))
                        .collect::<Vec<_>>(),
                ));
                cur_w = 0;
            }

            // Advance span cursor to first span overlapping [g_start, g_end)
            while span_idx < ranges.len() && ranges[span_idx].1 <= g_start {
                span_idx += 1;
            }
            let mut idx = span_idx;
            while idx < ranges.len() && ranges[idx].0 < g_end {
                let (s_start, s_end, style) = ranges[idx];
                let seg_start = g_start.max(s_start);
                let seg_end = g_end.min(s_end);
                if seg_end > seg_start {
                    let piece = &full[seg_start..seg_end];
                    if let Some((last_style, last_buf)) = cur_spans.last_mut() {
                        if *last_style == style {
                            last_buf.push_str(piece);
                        } else {
                            cur_spans.push((style, piece.to_string()));
                        }
                    } else {
                        cur_spans.push((style, piece.to_string()));
                    }
                }
                if s_end <= g_end {
                    idx += 1;
                } else {
                    break;
                }
            }
            cur_w += gw;
        }

        if !cur_spans.is_empty() {
            out.push(Line::from(
                cur_spans
                    .into_iter()
                    .map(|(st, s)| Span::styled(s, st))
                    .collect::<Vec<_>>(),
            ));
        }
    }

    out
}

/// Truncates a string by grapheme cluster display width (terminal columns) without splitting combining marks.
fn truncate_str(s: &str, max_cols: usize) -> String {
    let mut out = String::new();
    let mut cols = 0usize;
    for g in s.graphemes(true) {
        let gw = g.width();
        if cols + gw > max_cols {
            break;
        }
        out.push_str(g);
        cols += gw;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_lines_matches_exact_row_count() {
        let line = Line::from(vec![
            Span::raw("0123456789"),
            Span::raw("0123456789"),
            Span::raw("ABCDE"),
        ]);
        let wrapped = wrap_lines_to_width(vec![line], 10);
        assert_eq!(wrapped.len(), 3);
        assert_eq!(wrapped[0].to_string(), "0123456789");
        assert_eq!(wrapped[1].to_string(), "0123456789");
        assert_eq!(wrapped[2].to_string(), "ABCDE");
    }

    #[test]
    fn wrap_and_truncate_preserve_wide_cjk_graphemes() {
        // "磁盘AB" occupies 2 + 2 + 1 + 1 = 6 terminal columns; at width 4 it wraps into 2 rows without loss
        let line = Line::from(vec![Span::raw("磁盘AB")]);
        let wrapped = wrap_lines_to_width(vec![line], 4);
        assert_eq!(wrapped.len(), 2);
        assert_eq!(wrapped[0].to_string(), "磁盘");
        assert_eq!(wrapped[1].to_string(), "AB");
        assert_eq!(truncate_str("磁盘AB", 4), "磁盘");
        assert_eq!(truncate_str("磁盘AB", 3), "磁");
    }

    #[test]
    fn wrap_preserves_cross_span_grapheme_and_styles() {
        // ZWJ emoji sequence split across two styled spans must stay together on one wrapped line
        let s1 = Style::default().fg(Color::Cyan);
        let s2 = Style::default().fg(Color::Yellow);
        let line = Line::from(vec![
            Span::styled("A", s1),
            Span::styled("👩\u{200d}", s1),
            Span::styled("💻", s2),
        ]);
        let wrapped = wrap_lines_to_width(vec![line], 2);
        assert_eq!(wrapped.len(), 2);
        assert_eq!(wrapped[0].to_string(), "A");
        assert_eq!(wrapped[1].to_string(), "👩‍💻");
        assert_eq!(wrapped[1].spans.len(), 2);
        assert_eq!(wrapped[1].spans[0].style, s1);
        assert_eq!(wrapped[1].spans[1].style, s2);
    }
}
