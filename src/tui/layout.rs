use crate::collect::process::build_process_tree;
use crate::config::{AppConfig, LayoutMode, TempUnit, ThemePalette, ThemePreset};
use crate::model::{
    CapabilityStatus, CoreDomainSnapshot, FanStatus, HardwareDomainSnapshot, MemoryPressure,
    PowerDomainState, PowerSnapshot, PowerSourceKind, ProcessSnapshot, Reading, SmartSnapshot,
    ThermalGroup,
};
use crate::sampler::HistorySeries;
use crate::tui::widgets::{
    braille_area_lines, braille_mirror_lines, core_micro_bars, format_bytes, format_bytes_compact,
    format_bytes_u128, format_rate, format_rate_compact, format_reading_state, kv_line,
    local_time_hhmm, pct_bar, pct_color_pal, reading_badge_span, segmented_bar_spans,
    single_bar_spans, sparkline_string, temp_color, thin_segmented_bar_spans,
    thin_single_bar_spans, wifi_signal_bars,
};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Cell, Clear, Padding, Paragraph, Row, Table};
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

    pub fn short_label(self) -> &'static str {
        match self {
            Tab::Overview => "1 Overview",
            Tab::CpuMem => "2 CPU/Mem",
            Tab::Disks => "3 Disks",
            Tab::Network => "4 Net",
            Tab::Hardware => "5 HW",
            Tab::Processes => "6 Procs",
        }
    }

    pub fn compact_label(self) -> &'static str {
        match self {
            Tab::Overview => "1:Ov",
            Tab::CpuMem => "2:CPU",
            Tab::Disks => "3:Dsk",
            Tab::Network => "4:Net",
            Tab::Hardware => "5:HW",
            Tab::Processes => "6:Prc",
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
    pub layout: LayoutMode,
    pub hud_show_procs: bool,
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
            layout: cfg.layout,
            hud_show_procs: false,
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
        frame.render_widget(Paragraph::new(msg), area);
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // Fixed tab/HUD bar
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
        let pal = ctx.ui.theme.palette();
        frame.render_widget(Clear, popup);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(pal.crit))
            .title(Span::styled(
                " Confirm Process Signal ",
                Style::default().fg(pal.crit).add_modifier(Modifier::BOLD),
            ))
            .style(Style::default().bg(Color::Black));
        frame.render_widget(Paragraph::new(wrapped_lines).block(block), popup);
    }
}

// ============================================================================
// Shared Card & Telemetry Helpers
// ============================================================================

fn card_block<'a>(
    area: Rect,
    left_title: Line<'a>,
    right_title: Option<Line<'a>>,
    border_color: Color,
) -> Block<'a> {
    let left_w = line_display_width(&left_title);
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .title_top(left_title.left_aligned());
    if area.width >= 10 {
        block = block.padding(Padding::horizontal(1));
    }

    if let Some(rt) = right_title {
        let right_w = line_display_width(&rt);
        // Reserve 2 corner chars + 2 dash buffer so left & right titles never collide
        if left_w + right_w + 4 <= area.width as usize {
            block = block.title_top(rt.right_aligned());
        }
    }
    block
}

fn line_display_width(line: &Line<'_>) -> usize {
    line.spans.iter().map(|s| s.content.width()).sum()
}

fn short_chip_name(ctx: &RenderContext<'_>) -> String {
    if let Some(c) = ctx.core.cpu.value() {
        let b = c.topology.brand.trim();
        if !b.is_empty() {
            if b.starts_with("Apple ") {
                return truncate_str(b, 18);
            }
            // Trim noisy Intel trademark suffixes for the compact header pill
            let cleaned = b
                .replace("(R)", "")
                .replace("(TM)", "")
                .replace("CPU ", "")
                .replace("Intel Core ", "Core ");
            return truncate_str(cleaned.trim(), 20);
        }
    }
    ctx.host_arch.to_string()
}

fn format_interval_short(ms: u64) -> String {
    if ms % 1000 == 0 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        format!("{ms}ms")
    }
}

fn pressure_dot_color(p: Option<MemoryPressure>, pal: &ThemePalette) -> Color {
    match p {
        Some(MemoryPressure::Normal) => pal.ok,
        Some(MemoryPressure::Warning) => pal.warn,
        Some(MemoryPressure::Critical) => pal.crit,
        _ => pal.muted,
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
        (Some(u), Some(t)) => format!("{}/{}", format_bytes_compact(u), format_bytes_compact(t)),
        _ => "--".to_string(),
    }
}

fn peak_temp_for_group(
    sensors: &[crate::model::SensorReading],
    group: ThermalGroup,
) -> Option<f64> {
    sensors
        .iter()
        .filter(|s| s.group == group && s.value.is_finite())
        .map(|s| s.value)
        .reduce(f64::max)
}

fn overall_peak_temp(ctx: &RenderContext<'_>) -> Option<f64> {
    let h = ctx.hw.hardware.value()?;
    peak_temp_for_group(&h.temperatures, ThermalGroup::Cpu).or_else(|| {
        h.temperatures
            .iter()
            .filter(|t| t.value.is_finite())
            .map(|t| t.value)
            .reduce(f64::max)
    })
}

fn headline_power_watts(ctx: &RenderContext<'_>) -> Option<f64> {
    if let Some(p) = ctx.hw.power.value() {
        if let Some(w) = p.system_input_power_w.filter(|v| v.is_finite() && *v > 0.0) {
            return Some(w);
        }
        if let Some(w) = p.system_load_power_w.filter(|v| v.is_finite() && *v > 0.0) {
            return Some(w);
        }
    }
    if let Some(soc) = ctx.hw.soc.value() {
        if let Some(w) = soc.total_soc_power_w.filter(|v| v.is_finite() && *v >= 0.0) {
            return Some(w);
        }
    }
    None
}

fn is_hud_active(area: Rect, ctx: &RenderContext<'_>) -> bool {
    ctx.ui.tab == Tab::Overview
        && ctx.ui.layout == LayoutMode::Hud
        && area.width >= 100
        && area.height >= 24
}

fn is_clean_active(area: Rect, ctx: &RenderContext<'_>) -> bool {
    ctx.ui.tab == Tab::Overview
        && ctx.ui.layout == LayoutMode::Clean
        && area.width >= 100
        && area.height >= 24
}

fn push_mirror_axis_dual(
    lines: &mut Vec<Line<'static>>,
    up_label: &str,
    up_color: Color,
    lo_label: &str,
    lo_color: Color,
    width: usize,
    pal: &ThemePalette,
) {
    if width < 6 {
        return;
    }
    let left_tag = format!("──{up_label}▲");
    let right_tag = format!("▼{lo_label}──");
    let used = left_tag.width() + right_tag.width();
    if used + 2 <= width {
        let mid = width - used;
        lines.push(Line::from(vec![
            Span::styled("──", Style::default().fg(pal.border)),
            Span::styled(format!("{up_label}▲"), Style::default().fg(up_color)),
            Span::styled("─".repeat(mid), Style::default().fg(pal.border)),
            Span::styled(format!("▼{lo_label}"), Style::default().fg(lo_color)),
            Span::styled("──", Style::default().fg(pal.border)),
        ]));
    } else {
        lines.push(Line::from(Span::styled(
            "─".repeat(width),
            Style::default().fg(pal.border),
        )));
    }
}

// ============================================================================
// Header & Footer
// ============================================================================

fn render_header(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let full = frame.area();
    if is_hud_active(full, ctx) {
        render_hud_menubar_header(frame, area, ctx);
        return;
    }
    if is_clean_active(full, ctx) {
        render_clean_header(frame, area, ctx);
        return;
    }

    let pal = ctx.ui.theme.palette();
    let mut left_spans = vec![
        Span::styled(
            " ◆ istat ",
            Style::default()
                .fg(pal.tab_active_fg)
                .bg(pal.tab_active_bg)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
    ];

    let compact_tabs = area.width < 84;
    for tab in Tab::ALL {
        let lbl = if compact_tabs {
            tab.compact_label()
        } else {
            tab.short_label()
        };
        if tab == ctx.ui.tab {
            left_spans.push(Span::styled(
                format!(" {lbl} "),
                Style::default()
                    .fg(pal.tab_active_fg)
                    .bg(pal.tab_active_bg)
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            left_spans.push(Span::styled(
                format!(" {lbl} "),
                Style::default().fg(pal.muted),
            ));
        }
        left_spans.push(Span::raw(" "));
    }

    let clock = local_time_hhmm();
    let status_spans: Vec<Span<'static>> = if ctx.ui.paused {
        vec![Span::styled(
            " ● PAUSED ",
            Style::default()
                .fg(pal.tab_active_fg)
                .bg(pal.warn)
                .add_modifier(Modifier::BOLD),
        )]
    } else if !clock.is_empty() {
        vec![
            Span::styled(
                "● ",
                Style::default().fg(pal.ok).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "LIVE ",
                Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("{clock} "), Style::default().fg(pal.muted)),
        ]
    } else {
        vec![
            Span::styled(
                "● ",
                Style::default().fg(pal.ok).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "LIVE ",
                Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
            ),
        ]
    };

    let left_w: usize = left_spans.iter().map(|s| s.content.width()).sum();
    let total_w = area.width as usize;
    let avail = total_w.saturating_sub(left_w);

    // Progressively choose the richest right-side header tier that strictly fits `<= avail`,
    // so `● LIVE` / `● PAUSED` never disappears on 100-col or 120-col terminals.
    let chip = short_chip_name(ctx);
    let rate = format_interval_short(ctx.interval_ms);
    let unit = ctx.ui.temp_unit.symbol();
    let status_w: usize = status_spans.iter().map(|s| s.content.width()).sum();

    let candidates = [
        format!("{chip} · {} · {rate} · {unit} · ", ctx.os_version),
        format!("{chip} · {rate} · {unit} · "),
        format!("{rate} · {unit} · "),
        String::new(),
    ];

    let mut chosen_right: Option<Vec<Span<'static>>> = None;
    for prefix in candidates {
        let total_right_w = prefix.width() + status_w;
        if total_right_w <= avail {
            let mut r = Vec::new();
            if !prefix.is_empty() {
                r.push(Span::styled(prefix, Style::default().fg(pal.muted)));
            }
            r.extend(status_spans.clone());
            chosen_right = Some(r);
            break;
        }
    }
    if chosen_right.is_none() {
        // Fallback without clock if tight
        let minimal_status: Vec<Span<'static>> = if ctx.ui.paused {
            vec![Span::styled(
                " ● PAUSED ",
                Style::default()
                    .fg(pal.tab_active_fg)
                    .bg(pal.warn)
                    .add_modifier(Modifier::BOLD),
            )]
        } else {
            vec![
                Span::styled("● ", Style::default().fg(pal.ok).add_modifier(Modifier::BOLD)),
                Span::styled("LIVE ", Style::default().fg(pal.text).add_modifier(Modifier::BOLD)),
            ]
        };
        let min_w: usize = minimal_status.iter().map(|s| s.content.width()).sum();
        if min_w <= avail {
            chosen_right = Some(minimal_status);
        }
    }

    let mut spans = left_spans;
    if let Some(right_spans) = chosen_right {
        let right_w: usize = right_spans.iter().map(|s| s.content.width()).sum();
        let pad = total_w.saturating_sub(left_w + right_w);
        if pad > 0 {
            spans.push(Span::raw(" ".repeat(pad)));
        }
        spans.extend(right_spans);
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Style B (`Clean Instrument`) top bar: left host info, centered minimal tabs, right status dot.
fn render_clean_header(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let total_w = area.width as usize;
    let chip = short_chip_name(ctx);
    let rate = format_interval_short(ctx.interval_ms);
    let unit = ctx.ui.temp_unit.symbol();

    let left_spans = vec![
        Span::styled(
            " istat",
            Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" · {chip}"), Style::default().fg(pal.muted)),
    ];
    let left_w: usize = left_spans.iter().map(|s| s.content.width()).sum();

    let mut center_spans = Vec::new();
    let labels = ["Overview", "CPU/Mem", "Disks", "Net", "HW", "Procs"];
    for (i, tab) in Tab::ALL.iter().enumerate() {
        if i > 0 {
            center_spans.push(Span::raw("  "));
        }
        if *tab == ctx.ui.tab {
            center_spans.push(Span::styled(
                format!("[{}]", labels[i]),
                Style::default()
                    .fg(pal.accent)
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            center_spans.push(Span::styled(labels[i], Style::default().fg(pal.muted)));
        }
    }
    let center_w: usize = center_spans.iter().map(|s| s.content.width()).sum();

    let right_spans: Vec<Span<'static>> = if ctx.ui.paused {
        vec![Span::styled(
            "● PAUSED ",
            Style::default().fg(pal.warn).add_modifier(Modifier::BOLD),
        )]
    } else {
        vec![
            Span::styled("● ", Style::default().fg(pal.ok).add_modifier(Modifier::BOLD)),
            Span::styled(
                format!("LIVE {rate} {unit} "),
                Style::default().fg(pal.muted),
            ),
        ]
    };
    let right_w: usize = right_spans.iter().map(|s| s.content.width()).sum();

    let mut spans = left_spans;
    if left_w + center_w + right_w + 4 <= total_w {
        let free = total_w - left_w - center_w - right_w;
        let pad_l = free / 2;
        let pad_r = free - pad_l;
        spans.push(Span::raw(" ".repeat(pad_l)));
        spans.extend(center_spans);
        spans.push(Span::raw(" ".repeat(pad_r)));
        spans.extend(right_spans);
    } else if left_w + right_w + 1 <= total_w {
        spans.push(Span::raw(" ".repeat(total_w - left_w - right_w)));
        spans.extend(right_spans);
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Style C top bar: compact iStat Menus menubar telemetry strip.
fn render_hud_menubar_header(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let div = Span::styled(" │ ", Style::default().fg(pal.border));
    let total_w = area.width as usize;

    // Reserve right status pill first so it is never clipped.
    let rate = format_interval_short(ctx.interval_ms);
    let right_spans: Vec<Span<'static>> = if ctx.ui.paused {
        vec![Span::styled(
            " ● PAUSED ",
            Style::default()
                .fg(pal.tab_active_fg)
                .bg(pal.warn)
                .add_modifier(Modifier::BOLD),
        )]
    } else {
        vec![
            Span::styled(
                "● ",
                Style::default().fg(pal.ok).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("LIVE {rate} "),
                Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
            ),
        ]
    };
    let right_w: usize = right_spans.iter().map(|s| s.content.width()).sum();
    let max_left_w = total_w.saturating_sub(right_w + 1);

    let mut left_spans: Vec<Span<'static>> = vec![Span::styled(
        " ◆ istat ",
        Style::default()
            .fg(pal.tab_active_fg)
            .bg(pal.tab_active_bg)
            .add_modifier(Modifier::BOLD),
    )];
    let mut left_w: usize = left_spans.iter().map(|s| s.content.width()).sum();

    let try_push = |dst: &mut Vec<Span<'static>>, cur_w: &mut usize, seg: Vec<Span<'static>>| {
        let seg_w: usize = seg.iter().map(|s| s.content.width()).sum();
        if *cur_w + seg_w <= max_left_w {
            dst.extend(seg);
            *cur_w += seg_w;
        }
    };

    // CPU capsule (with optional sparkline if space allows)
    let cpu_seg = match ctx.core.cpu.value() {
        Some(c) => {
            let alert = c.total_pct >= ctx.ui.cpu_warn_pct as f64;
            let col = if alert { pal.crit } else { pal.cpu };
            let mut s = vec![
                div.clone(),
                Span::styled("CPU ", Style::default().fg(pal.muted)),
                Span::styled(
                    format!("{:3.0}%", c.total_pct),
                    Style::default().fg(col).add_modifier(Modifier::BOLD),
                ),
            ];
            if total_w >= 114 {
                s.push(Span::raw(" "));
                s.push(Span::styled(
                    sparkline_string(&ctx.history.cpu_pct, 5, Some(100.0)),
                    Style::default().fg(col),
                ));
            }
            s
        }
        None => vec![
            div.clone(),
            Span::styled("CPU --", Style::default().fg(pal.muted)),
        ],
    };
    try_push(&mut left_spans, &mut left_w, cpu_seg);

    // Memory capsule (with optional mini bar if space allows)
    let mem_seg = match ctx.core.memory.value() {
        Some(m) => {
            let pct = m.used_pct();
            let alert = pct >= ctx.ui.mem_warn_pct as f64;
            let col = if alert { pal.crit } else { pal.mem };
            let mut s = vec![
                div.clone(),
                Span::styled("MEM ", Style::default().fg(pal.muted)),
                Span::styled(
                    format!("{:3.0}%", pct),
                    Style::default().fg(col).add_modifier(Modifier::BOLD),
                ),
            ];
            if total_w >= 114 {
                s.push(Span::raw(" "));
                s.extend(single_bar_spans(pct / 100.0, 5, col, pal.track));
            }
            s
        }
        None => vec![
            div.clone(),
            Span::styled("MEM --", Style::default().fg(pal.muted)),
        ],
    };
    try_push(&mut left_spans, &mut left_w, mem_seg);

    // Network capsule
    let net_seg = match ctx.core.network.value() {
        Some(n) => vec![
            div.clone(),
            Span::styled("NET ", Style::default().fg(pal.muted)),
            Span::styled(
                format!("↓{}", format_rate_compact(n.physical_rx_bytes_per_sec)),
                Style::default().fg(pal.net).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
            Span::styled(
                format!("↑{}", format_rate_compact(n.physical_tx_bytes_per_sec)),
                Style::default().fg(pal.net_tx).add_modifier(Modifier::BOLD),
            ),
        ],
        None => vec![
            div.clone(),
            Span::styled("NET --", Style::default().fg(pal.muted)),
        ],
    };
    try_push(&mut left_spans, &mut left_w, net_seg);

    // Peak temperature capsule
    if let Some(t) = overall_peak_temp(ctx) {
        let col = temp_color(t, ctx.ui.temp_warn_c, &pal);
        try_push(
            &mut left_spans,
            &mut left_w,
            vec![
                div.clone(),
                Span::styled(
                    ctx.ui.temp_unit.format_temp(t),
                    Style::default().fg(col).add_modifier(Modifier::BOLD),
                ),
            ],
        );
    }

    // Power / Battery capsule
    if let Some(w) = headline_power_watts(ctx) {
        try_push(
            &mut left_spans,
            &mut left_w,
            vec![
                div.clone(),
                Span::styled(
                    format!("{w:.1}W"),
                    Style::default().fg(pal.power).add_modifier(Modifier::BOLD),
                ),
            ],
        );
    } else if let Some(pct) = ctx.hw.power.value().and_then(|p| p.charge_pct) {
        try_push(
            &mut left_spans,
            &mut left_w,
            vec![
                div.clone(),
                Span::styled(
                    format!("BAT {pct:.0}%"),
                    Style::default().fg(pal.power).add_modifier(Modifier::BOLD),
                ),
            ],
        );
    }

    let mut spans = left_spans;
    if left_w + right_w <= total_w {
        let pad = total_w - left_w - right_w;
        if pad > 0 {
            spans.push(Span::raw(" ".repeat(pad)));
        }
        spans.extend(right_spans);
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

    let full = frame.area();
    let w = area.width as usize;
    let text = if ctx.ui.filter_mode {
        format!(
            " Filter: {}_  (Enter confirm, Esc clear)",
            ctx.ui.proc_filter
        )
    } else if ctx.ui.tab == Tab::Processes {
        let f_lbl = if ctx.ui.proc_filter.is_empty() {
            "none"
        } else {
            ctx.ui.proc_filter.as_str()
        };
        let t_lbl = if ctx.ui.proc_tree { "Flat" } else { "Tree" };
        if w >= 98 {
            format!(
                " c/m/p:Sort({}) · T:{t_lbl} · /:Filter({f_lbl}) · x:TERM · K:KILL · j/k:Sel · ?:Help · q:Quit",
                ctx.ui.proc_sort.label(),
            )
        } else if w >= 72 {
            format!(
                " c/m/p:{} T:{t_lbl} /:Filt x:TERM K:KILL j/k ?:Help q:Quit",
                ctx.ui.proc_sort.label()
            )
        } else {
            " c/m/p T / x K ?:Help q:Quit".to_string()
        }
    } else if ctx.ui.tab == Tab::Disks {
        let v_lbl = if ctx.ui.hide_virtual_disks {
            "Show Virt"
        } else {
            "Hide Virt"
        };
        if w >= 104 {
            format!(
                " 1-6/Tab:View · s:NVMe SMART · v:{v_lbl} · Space:Pause · t:{} · W:Save · ?:Help · q:Quit",
                ctx.ui.theme.as_str()
            )
        } else if w >= 72 {
            format!(" 1-6 s:SMART v:{v_lbl} Space W:Save ?:Help q:Quit")
        } else {
            " 1-6 s v ?:Help q:Quit".to_string()
        }
    } else if ctx.ui.tab == Tab::Network {
        let v_lbl = if ctx.ui.hide_inactive_interfaces {
            "Show Down"
        } else {
            "Hide Down"
        };
        if w >= 98 {
            format!(
                " 1-6/Tab:View · v:{v_lbl} · Space:Pause · t:{} · W:Save · ?:Help · q:Quit",
                ctx.ui.theme.as_str()
            )
        } else if w >= 68 {
            format!(" 1-6 v:{v_lbl} Space t:{} W:Save ?:Help q:Quit", ctx.ui.theme.as_str())
        } else {
            " 1-6 v ?:Help q:Quit".to_string()
        }
    } else if is_hud_active(full, ctx) {
        let p_lbl = if ctx.ui.hud_show_procs {
            "p:HW"
        } else {
            "p:Procs"
        };
        if w >= 134 {
            format!(
                " 1:HUD 2:CPU/Mem 3:Disks 4:Net 5:HW 6:Procs │ l:Cockpit · {p_lbl} · Space:Pause · +/-:Rate · u:{} · t:{} · W:Save · ?:Help · q:Quit",
                ctx.ui.temp_unit.symbol(),
                ctx.ui.theme.as_str()
            )
        } else {
            format!(
                " 1:HUD 2:CPU 3:Dsk 4:Net 5:HW 6:Prc │ l:Next · {p_lbl} · Space · +/- · t:{} · W · ?:Help · q:Quit",
                ctx.ui.theme.as_str()
            )
        }
    } else if w >= 108 {
        format!(
            " 1-6/Tab:View · l:Layout({}) · Space:Pause · +/-:Rate · u:{} · t:{} · W:Save · ?:Help · q:Quit",
            ctx.ui.layout.label(),
            ctx.ui.temp_unit.symbol(),
            ctx.ui.theme.as_str()
        )
    } else if w >= 76 {
        format!(
            " 1-6/Tab l:{} Space +/- u:{} t:{} W:Save ?:Help q:Quit",
            ctx.ui.layout.label(),
            ctx.ui.temp_unit.symbol(),
            ctx.ui.theme.as_str()
        )
    } else {
        " 1-6 l Space ?:Help q:Quit".to_string()
    };

    frame.render_widget(
        Paragraph::new(text).style(Style::default().fg(pal.muted)),
        area,
    );
}

fn render_help_overlay(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let popup_w = area.width.saturating_sub(6).min(72);
    let popup_h = area.height.saturating_sub(4).min(19);
    if popup_w < 24 || popup_h < 8 {
        return;
    }
    let inner_w = popup_w.saturating_sub(2) as usize;
    let popup = Rect {
        x: area.x + (area.width.saturating_sub(popup_w)) / 2,
        y: area.y + (area.height.saturating_sub(popup_h)) / 2,
        width: popup_w,
        height: popup_h,
    };

    let cfg_path = AppConfig::config_path()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "~/.config/istat/config.toml".into());
    let path_budget = inner_w.saturating_sub(40);
    let save_line = if path_budget >= 10 {
        format!(
            "  W                       Save config ({})",
            truncate_str(&cfg_path, path_budget)
        )
    } else {
        "  W                       Save config".into()
    };

    let lines = vec![
        Line::from(Span::styled(
            "Navigation & Views",
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
        )),
        Line::from("  1-6 / Tab / Shift+Tab   Switch dashboard tabs"),
        Line::from(format!(
            "  l                       Cycle layout ({}: Cockpit/Clean/HUD)",
            ctx.ui.layout.label()
        )),
        Line::from("  p (HUD)                 Toggle on-demand Top Processes drawer"),
        Line::from("  j/k / Arrows / PgUp/Dn  Scroll detail panels (g: top)"),
        Line::from(""),
        Line::from(Span::styled(
            "Controls & Preferences",
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
        )),
        Line::from("  Space                   Pause / Resume live updates"),
        Line::from("  + / -                   Faster / Slower rate (500ms-5000ms)"),
        Line::from(format!(
            "  u / t                   Unit ({}) / Theme ({})",
            ctx.ui.temp_unit.symbol(),
            ctx.ui.theme.as_str()
        )),
        Line::from(Span::styled(
            "                          Themes: macos · nord · amber · tokyo · mono",
            Style::default().fg(pal.muted),
        )),
        Line::from(save_line),
        Line::from("  s (Disks) / v (Disk/Net) NVMe SMART query / toggle virt or down"),
        Line::from("  T / x / K (Processes)   Toggle Tree / send SIGTERM / SIGKILL"),
        Line::from("  c/m/p, / (Processes)    Sort by CPU/RSS/PID, filter by name"),
        Line::from("  ? / Esc / q             Close help (q on main view quits)"),
    ];

    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(pal.accent))
        .title(Span::styled(
            " istat Help (?) ",
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
        ))
        .style(Style::default().bg(Color::Black).fg(pal.text));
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
// [1] Overview: Cockpit (Style A) <-> HUD (Style C) on >=100x24; 80x24 compact fallback
// ============================================================================

fn render_overview(frame: &mut Frame, area: Rect, ctx: &mut RenderContext<'_>) {
    let full = frame.area();
    if full.width >= 100 && full.height >= 24 {
        ctx.ui.max_scroll = 0;
        ctx.ui.scroll = 0;
        match ctx.ui.layout {
            LayoutMode::Cockpit => render_overview_cockpit(frame, area, ctx),
            LayoutMode::Clean => render_overview_clean(frame, area, ctx),
            LayoutMode::Hud => render_overview_hud(frame, area, ctx),
        }
    } else {
        let raw_lines = build_compact_overview_lines(ctx);
        let wrapped = wrap_lines_to_width(raw_lines, area.width);
        let scroll = ctx.ui.clamp_scroll(wrapped.len(), area.height as usize);
        let p = Paragraph::new(wrapped).scroll((scroll, 0));
        frame.render_widget(p, area);
    }
}

/// Style A: Precision Cockpit (2x3 rounded dashboard cards with area/mirror graphs & segmented bars).
fn render_overview_cockpit(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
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

    render_cpu_card(frame, top[0], ctx, false);
    render_mem_card(frame, top[1], ctx, false);
    render_net_card(frame, mid[0], ctx);
    render_disk_card(frame, mid[1], ctx);
    render_thermal_card(frame, bot[0], ctx);
    render_power_card(frame, bot[1], ctx);
}

/// Style B: Clean Instrument (minimal 2x3 rounded cards with hairline progress bars & airy hierarchy).
fn render_overview_clean(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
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

    render_clean_cpu_card(frame, top[0], ctx);
    render_clean_mem_card(frame, top[1], ctx);
    render_clean_net_card(frame, mid[0], ctx);
    render_clean_disk_card(frame, mid[1], ctx);
    render_clean_thermal_card(frame, bot[0], ctx);
    render_clean_gpu_power_card(frame, bot[1], ctx);
}

fn render_clean_cpu_card(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let cpu_alert = ctx
        .core
        .cpu
        .value()
        .is_some_and(|c| c.total_pct >= ctx.ui.cpu_warn_pct as f64);
    let mut left_spans = vec![
        Span::styled(
            " CPU ",
            Style::default()
                .fg(if cpu_alert { pal.crit } else { pal.cpu })
                .add_modifier(Modifier::BOLD),
        ),
        reading_badge_span(&ctx.core.cpu, &pal),
    ];
    if cpu_alert {
        left_spans.push(Span::styled(
            " [ALERT] ",
            Style::default()
                .fg(pal.tab_active_fg)
                .bg(pal.crit)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let block = card_block(
        area,
        Line::from(left_spans),
        None,
        if cpu_alert { pal.crit } else { pal.border },
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let w = inner.width as usize;
    let h = inner.height as usize;
    let mut lines = Vec::new();
    match ctx.core.cpu.value() {
        Some(c) => {
            let pct_col = if cpu_alert {
                pal.crit
            } else {
                pct_color_pal(c.total_pct, &pal)
            };
            lines.push(Line::from(vec![
                Span::styled(
                    format!("{:>5.1}%", c.total_pct),
                    Style::default().fg(pct_col).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(
                        "   usr {:4.1}  sys {:4.1}  load {:.2}",
                        c.user_pct, c.system_pct, c.load_avg[0]
                    ),
                    Style::default().fg(pal.muted),
                ),
            ]));
            if w > 0 {
                lines.push(Line::from(thin_segmented_bar_spans(
                    &[
                        (c.user_pct, pal.cpu),
                        ((c.system_pct + c.nice_pct).max(0.0), pal.cpu_sys),
                    ],
                    100.0,
                    w,
                    pal.track,
                )));
            }

            let mut footer_spans = Vec::new();
            let cl_text = ctx
                .hw
                .soc
                .value()
                .filter(|s| !s.clusters.is_empty())
                .map(|s| {
                    s.clusters
                        .iter()
                        .take(2)
                        .map(|cl| {
                            let short = cl.name.chars().next().unwrap_or('C');
                            let freq = cl
                                .active_freq_mhz
                                .map(|m| format!("@{:.2}G", m / 1000.0))
                                .unwrap_or_default();
                            format!("{short} {:.0}%{freq}", cl.active_pct)
                        })
                        .collect::<Vec<_>>()
                        .join("  ")
                })
                .unwrap_or_else(|| {
                    format!(
                        "{}P/{}L  load {:.2} {:.2}",
                        c.topology.physical_cores,
                        c.topology.logical_cores,
                        c.load_avg[1],
                        c.load_avg[2]
                    )
                });
            let suffix = format!("  {cl_text}");
            let bar_budget = w.saturating_sub(suffix.width()).clamp(4, 24);
            footer_spans.extend(core_micro_bars(&c.cores, bar_budget, &pal));
            footer_spans.push(Span::styled(
                truncate_str(&suffix, w.saturating_sub(bar_budget)),
                Style::default().fg(pal.muted),
            ));

            let chart_rows = h.saturating_sub(lines.len() + 1).min(3);
            if chart_rows > 0 && w >= 4 {
                for r in braille_area_lines(&ctx.history.cpu_pct, w, chart_rows, Some(100.0)) {
                    lines.push(Line::from(Span::styled(r, Style::default().fg(pal.cpu))));
                }
            }
            lines.push(Line::from(footer_spans));
        }
        None => {
            lines.push(Line::from(Span::styled(
                format!("Status: {}", format_reading_state(&ctx.core.cpu)),
                Style::default().fg(pal.muted),
            )));
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_clean_mem_card(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let mem_alert = ctx
        .core
        .memory
        .value()
        .is_some_and(|m| m.used_pct() >= ctx.ui.mem_warn_pct as f64);
    let mut left_spans = vec![
        Span::styled(
            " Memory ",
            Style::default()
                .fg(if mem_alert { pal.crit } else { pal.mem })
                .add_modifier(Modifier::BOLD),
        ),
        reading_badge_span(&ctx.core.memory, &pal),
    ];
    if mem_alert {
        left_spans.push(Span::styled(
            " [ALERT] ",
            Style::default()
                .fg(pal.tab_active_fg)
                .bg(pal.crit)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let block = card_block(
        area,
        Line::from(left_spans),
        None,
        if mem_alert { pal.crit } else { pal.border },
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let w = inner.width as usize;
    let h = inner.height as usize;
    let mut lines = Vec::new();
    match ctx.core.memory.value() {
        Some(m) => {
            let pct = m.used_pct();
            let pct_col = if mem_alert {
                pal.crit
            } else {
                pct_color_pal(pct, &pal)
            };
            let p_col = pressure_dot_color(m.pressure, &pal);
            let p_lbl = m.pressure.map(|p| p.label()).unwrap_or("--");
            lines.push(Line::from(vec![
                Span::styled(
                    format!("{:>5.1}%", pct),
                    Style::default().fg(pct_col).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(
                        "   {} / {}   ",
                        format_bytes(m.used_bytes),
                        format_bytes(m.total_bytes)
                    ),
                    Style::default().fg(pal.text),
                ),
                Span::styled("● ", Style::default().fg(p_col)),
                Span::styled(p_lbl, Style::default().fg(pal.muted)),
            ]));
            if w > 0 {
                lines.push(Line::from(thin_segmented_bar_spans(
                    &[
                        (m.app_bytes as f64, pal.mem),
                        (m.wired_bytes as f64, pal.mem_wired),
                        (m.compressed_bytes as f64, pal.mem_comp),
                        (m.cached_files_bytes as f64, pal.mem_cached),
                    ],
                    m.total_bytes.max(1) as f64,
                    w,
                    pal.track,
                )));
            }
            let chart_rows = h.saturating_sub(lines.len() + 1).min(3);
            if chart_rows > 0 && w >= 4 {
                for r in braille_area_lines(&ctx.history.mem_pct, w, chart_rows, Some(100.0)) {
                    lines.push(Line::from(Span::styled(r, Style::default().fg(pal.mem))));
                }
            }
            let meta = format!(
                "App {} · Wired {} · Comp {} · Swap {}",
                format_bytes_compact(m.app_bytes),
                format_bytes_compact(m.wired_bytes),
                format_bytes_compact(m.compressed_bytes),
                format_opt_swap(m.swap_used_bytes, m.swap_total_bytes)
            );
            lines.push(Line::from(Span::styled(
                truncate_str(&meta, w),
                Style::default().fg(pal.muted),
            )));
        }
        None => {
            lines.push(Line::from(Span::styled(
                format!("Status: {}", format_reading_state(&ctx.core.memory)),
                Style::default().fg(pal.muted),
            )));
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_clean_net_card(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let block = card_block(
        area,
        Line::from(vec![
            Span::styled(
                " Network ",
                Style::default().fg(pal.net).add_modifier(Modifier::BOLD),
            ),
            reading_badge_span(&ctx.core.network, &pal),
        ]),
        None,
        pal.border,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let w = inner.width as usize;
    let h = inner.height as usize;
    let mut lines = Vec::new();
    match ctx.core.network.value() {
        Some(n) => {
            let iface = n.primary_interface.as_deref().unwrap_or("en*");
            lines.push(Line::from(vec![
                Span::styled(
                    format!("↓ {}   ", format_rate(n.physical_rx_bytes_per_sec)),
                    Style::default().fg(pal.net).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("↑ {}   ", format_rate(n.physical_tx_bytes_per_sec)),
                    Style::default().fg(pal.net_tx).add_modifier(Modifier::BOLD),
                ),
                Span::styled(iface.to_string(), Style::default().fg(pal.muted)),
            ]));

            let avail = h.saturating_sub(2);
            if w >= 6 && avail >= 3 {
                let graph_rows = avail - 1;
                let up_r = ((graph_rows + 1) / 2).min(2);
                let lo_r = (graph_rows - up_r).min(2);
                let (up, lo) = braille_mirror_lines(
                    &ctx.history.net_rx_bps,
                    &ctx.history.net_tx_bps,
                    w,
                    up_r,
                    lo_r,
                    None,
                );
                for r in up {
                    lines.push(Line::from(Span::styled(r, Style::default().fg(pal.net))));
                }
                push_mirror_axis_dual(&mut lines, "RX", pal.net, "TX", pal.net_tx, w, &pal);
                for r in lo {
                    lines.push(Line::from(Span::styled(r, Style::default().fg(pal.net_tx))));
                }
            } else if w >= 6 && avail >= 2 {
                let (up, lo) = braille_mirror_lines(
                    &ctx.history.net_rx_bps,
                    &ctx.history.net_tx_bps,
                    w,
                    1,
                    1,
                    None,
                );
                for r in up {
                    lines.push(Line::from(Span::styled(r, Style::default().fg(pal.net))));
                }
                for r in lo {
                    lines.push(Line::from(Span::styled(r, Style::default().fg(pal.net_tx))));
                }
            }

            let mut foot = Vec::new();
            let route = match (&n.primary_ipv4, &n.default_gateway) {
                (Some(ip), Some(gw)) => format!("{ip} → {gw}"),
                (Some(ip), None) => ip.clone(),
                _ => "No active IPv4".into(),
            };
            foot.push(Span::styled(route, Style::default().fg(pal.muted)));
            if let Some(wifi) = ctx.hw.wifi.value().filter(|wf| wf.associated) {
                foot.push(Span::styled(" · ", Style::default().fg(pal.border)));
                foot.extend(wifi_signal_bars(wifi.rssi_dbm, &pal));
                if let Some(rssi) = wifi.rssi_dbm {
                    foot.push(Span::styled(format!(" {rssi}dBm"), Style::default().fg(pal.muted)));
                }
            }
            lines.push(Line::from(foot));
        }
        None => {
            lines.push(Line::from(Span::styled(
                format!("Status: {}", format_reading_state(&ctx.core.network)),
                Style::default().fg(pal.muted),
            )));
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_clean_disk_card(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let block = card_block(
        area,
        Line::from(vec![
            Span::styled(
                " Disk I/O ",
                Style::default().fg(pal.disk).add_modifier(Modifier::BOLD),
            ),
            reading_badge_span(&ctx.core.disks, &pal),
        ]),
        None,
        pal.border,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let w = inner.width as usize;
    let h = inner.height as usize;
    let mut lines = Vec::new();
    match ctx.core.disks.value() {
        Some(d) => {
            let phys = d.devices.iter().filter(|dev| !dev.is_virtual).count();
            lines.push(Line::from(vec![
                Span::styled(
                    format!("R {}   ", format_rate(d.total_read_bytes_per_sec)),
                    Style::default()
                        .fg(pal.disk_read)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("W {}   ", format_rate(d.total_write_bytes_per_sec)),
                    Style::default()
                        .fg(pal.disk_write)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("Physical ({phys})"), Style::default().fg(pal.muted)),
            ]));

            let avail = h.saturating_sub(2);
            if w >= 6 && avail >= 3 {
                let graph_rows = avail - 1;
                let up_r = ((graph_rows + 1) / 2).min(2);
                let lo_r = (graph_rows - up_r).min(2);
                let (up, lo) = braille_mirror_lines(
                    &ctx.history.disk_read_bps,
                    &ctx.history.disk_write_bps,
                    w,
                    up_r,
                    lo_r,
                    None,
                );
                for r in up {
                    lines.push(Line::from(Span::styled(r, Style::default().fg(pal.disk_read))));
                }
                push_mirror_axis_dual(&mut lines, "R", pal.disk_read, "W", pal.disk_write, w, &pal);
                for r in lo {
                    lines.push(Line::from(Span::styled(r, Style::default().fg(pal.disk_write))));
                }
            } else if w >= 6 && avail >= 2 {
                let (up, lo) = braille_mirror_lines(
                    &ctx.history.disk_read_bps,
                    &ctx.history.disk_write_bps,
                    w,
                    1,
                    1,
                    None,
                );
                for r in up {
                    lines.push(Line::from(Span::styled(r, Style::default().fg(pal.disk_read))));
                }
                for r in lo {
                    lines.push(Line::from(Span::styled(r, Style::default().fg(pal.disk_write))));
                }
            }

            if let Some(v) = d.volumes.first() {
                let pct = v.used_pct();
                let smart_s = ctx
                    .smart
                    .and_then(|r| r.value())
                    .and_then(|s| s.devices.iter().find_map(|dev| dev.health.as_ref()))
                    .and_then(|h| h.temperature_c)
                    .map(|t| format!(" · SMART {}", ctx.ui.temp_unit.format_temp(t)))
                    .unwrap_or_default();
                let mount = truncate_str(&v.mount_point, 6);
                let tail = format!(" {:>3.0}%{smart_s}", pct);
                let bar_w = w.saturating_sub(mount.width() + tail.width() + 1).min(20);
                let mut foot = vec![Span::styled(format!("{mount} "), Style::default().fg(pal.text))];
                if bar_w >= 2 {
                    foot.extend(thin_single_bar_spans(pct / 100.0, bar_w, pal.disk, pal.track));
                }
                foot.push(Span::styled(tail, Style::default().fg(pal.muted)));
                lines.push(Line::from(foot));
            }
        }
        None => {
            lines.push(Line::from(Span::styled(
                format!("Status: {}", format_reading_state(&ctx.core.disks)),
                Style::default().fg(pal.muted),
            )));
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_clean_thermal_card(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let temp_alert = ctx.hw.hardware.value().is_some_and(|h| {
        h.temperatures
            .iter()
            .any(|t| t.value.is_finite() && t.value >= ctx.ui.temp_warn_c as f64)
    });
    let mut left_spans = vec![
        Span::styled(
            " Thermal & Fans ",
            Style::default()
                .fg(if temp_alert { pal.crit } else { pal.thermal })
                .add_modifier(Modifier::BOLD),
        ),
        reading_badge_span(&ctx.hw.hardware, &pal),
    ];
    if temp_alert {
        left_spans.push(Span::styled(
            " [HOT] ",
            Style::default()
                .fg(pal.tab_active_fg)
                .bg(pal.crit)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let block = card_block(
        area,
        Line::from(left_spans),
        None,
        if temp_alert { pal.crit } else { pal.border },
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let w = inner.width as usize;
    let mut lines = Vec::new();
    match ctx.hw.hardware.value() {
        Some(h) => {
            let peak_opt = overall_peak_temp(ctx);
            let peak_s = peak_opt
                .map(|t| format!("{} Peak", ctx.ui.temp_unit.format_temp(t)))
                .unwrap_or_else(|| "Temp --".into());
            let peak_col = peak_opt
                .map(|t| temp_color(t, ctx.ui.temp_warn_c, &pal))
                .unwrap_or(pal.muted);
            let fan_s = match &h.fan_status {
                FanStatus::Fanless { .. } => "Fanless".to_string(),
                FanStatus::Fans { fans } => fans
                    .iter()
                    .take(2)
                    .map(|f| {
                        let c = f
                            .current_rpm
                            .filter(|v| v.is_finite())
                            .map(|r| format!("{r:.0}"))
                            .unwrap_or_else(|| "--".into());
                        let m = f
                            .max_rpm
                            .filter(|v| v.is_finite() && *v > 0.0)
                            .map(|r| format!("/{r:.0}"))
                            .unwrap_or_default();
                        format!("Fan{} {c}{m} RPM", f.index)
                    })
                    .collect::<Vec<_>>()
                    .join("  "),
                FanStatus::Unavailable { .. } => "Fans --".into(),
            };
            lines.push(Line::from(vec![
                Span::styled(
                    format!("{peak_s}   "),
                    Style::default().fg(peak_col).add_modifier(Modifier::BOLD),
                ),
                Span::styled(fan_s, Style::default().fg(pal.muted)),
            ]));

            let mut groups = Vec::new();
            for (grp, short) in [
                (ThermalGroup::Cpu, "CPU"),
                (ThermalGroup::Gpu, "GPU"),
                (ThermalGroup::Storage, "SSD"),
                (ThermalGroup::Battery, "BAT"),
            ] {
                if let Some(t) = peak_temp_for_group(&h.temperatures, grp) {
                    groups.push(format!("{short} {}", ctx.ui.temp_unit.format_temp(t)));
                }
            }
            if !groups.is_empty() {
                lines.push(Line::from(Span::styled(
                    truncate_str(&groups.join("   "), w),
                    Style::default().fg(pal.text),
                )));
            }
            if let Some(peak) = peak_opt {
                if w > 0 {
                    lines.push(Line::from(thin_single_bar_spans(
                        (peak / 100.0).clamp(0.0, 1.0),
                        w,
                        peak_col,
                        pal.track,
                    )));
                }
            }
        }
        None => {
            lines.push(Line::from(Span::styled(
                format!("Status: {}", format_reading_state(&ctx.hw.hardware)),
                Style::default().fg(pal.muted),
            )));
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_clean_gpu_power_card(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let block = card_block(
        area,
        Line::from(vec![
            Span::styled(
                " GPU & Power ",
                Style::default().fg(pal.power).add_modifier(Modifier::BOLD),
            ),
            reading_badge_span(&ctx.hw.power, &pal),
        ]),
        None,
        pal.border,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let w = inner.width as usize;
    let mut lines = Vec::new();

    if let Some(dev) = ctx.hw.gpu.value().and_then(|g| g.devices.first()) {
        let util_s = dev
            .device_util_pct
            .filter(|u| u.is_finite())
            .map(|u| format!("{u:.0}%"))
            .unwrap_or_else(|| "--%".into());
        let freq_s = ctx
            .hw
            .soc
            .value()
            .and_then(|s| s.gpu_active_freq_mhz)
            .map(|m| format!(" @{m:.0}MHz"))
            .unwrap_or_default();
        let sys_in = headline_power_watts(ctx)
            .map(|wt| format!("   Sys {wt:.2}W"))
            .unwrap_or_default();
        lines.push(Line::from(vec![
            Span::styled(
                format!("{util_s} "),
                Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                truncate_str(&format!("{}{freq_s}{sys_in}", dev.name), w.saturating_sub(6)),
                Style::default().fg(pal.text),
            ),
        ]));
        if let Some(u) = dev.device_util_pct.filter(|u| u.is_finite()) {
            if w > 0 {
                lines.push(Line::from(thin_single_bar_spans(
                    (u / 100.0).clamp(0.0, 1.0),
                    w,
                    pal.accent,
                    pal.track,
                )));
            }
        }
    }

    let mut row3_parts = Vec::new();
    if let Some(p) = ctx.hw.power.value() {
        if p.has_internal_battery {
            let pct = p
                .charge_pct
                .filter(|v| v.is_finite())
                .map(|v| format!("{v:.0}%"))
                .unwrap_or_else(|| "--%".into());
            row3_parts.push(format!("{} {pct} ({})", p.power_source.label(), battery_status_label(p)));
        } else {
            row3_parts.push(p.power_source.label().to_string());
        }
    }
    if let Some(bt) = ctx.hw.bluetooth.value() {
        for d in bt.devices.iter().take(2) {
            row3_parts.push(format!("{} {}", truncate_str(&d.name, 14), d.format_battery_summary()));
        }
    }
    if !row3_parts.is_empty() {
        lines.push(Line::from(Span::styled(
            truncate_str(&row3_parts.join(" · "), w),
            Style::default().fg(pal.muted),
        )));
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("Status: {}", format_reading_state(&ctx.hw.power)),
            Style::default().fg(pal.muted),
        )));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

/// Style C: iStat Menus HUD (left 56% high-res oscilloscopes, right 44% vertical hardware drawer).
fn render_overview_hud(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(56), Constraint::Percentage(44)])
        .split(area);

    let left = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage(40),
            Constraint::Percentage(30),
            Constraint::Percentage(30),
        ])
        .split(cols[0]);

    let right = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage(46),
            Constraint::Percentage(30),
            Constraint::Percentage(24),
        ])
        .split(cols[1]);

    render_cpu_card(frame, left[0], ctx, true);
    render_mem_card(frame, left[1], ctx, true);
    render_hud_net_oscilloscope(frame, left[2], ctx);

    render_hud_hw_thermal_drawer(frame, right[0], ctx);
    render_hud_storage_net_drawer(frame, right[1], ctx);
    if ctx.ui.hud_show_procs {
        render_hud_top_procs_drawer(frame, right[2], ctx);
    } else {
        render_hud_peripherals_drawer(frame, right[2], ctx);
    }
}

fn build_compact_overview_lines(ctx: &RenderContext<'_>) -> Vec<Line<'static>> {
    let pal = ctx.ui.theme.palette();
    let mut lines = Vec::new();

    let (cpu_str, cpu_color) = match ctx.core.cpu.value() {
        Some(c) => {
            let alert = c.total_pct >= ctx.ui.cpu_warn_pct as f64;
            let badge = if alert { " [ALERT]" } else { "" };
            (
                format!(
                    "{:5.1}%{} (usr {:4.1}% sys {:4.1}%)  load {:.2} {:.2} {:.2}",
                    c.total_pct,
                    badge,
                    c.user_pct,
                    c.system_pct,
                    c.load_avg[0],
                    c.load_avg[1],
                    c.load_avg[2]
                ),
                if alert { pal.crit } else { pal.cpu },
            )
        }
        None => (format_reading_state(&ctx.core.cpu).to_string(), pal.muted),
    };
    lines.push(kv_line("CPU", cpu_str, cpu_color, pal.muted));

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
                if alert { pal.crit } else { pal.mem },
            )
        }
        None => (format_reading_state(&ctx.core.memory).to_string(), pal.muted),
    };
    lines.push(kv_line("Memory", mem_str, mem_color, pal.muted));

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
    lines.push(kv_line("Disk I/O", disk_str, pal.disk, pal.muted));

    let net_str = match ctx.core.network.value() {
        Some(n) => format!(
            "↓ {}  ↑ {}  (en* physical)",
            format_rate(n.physical_rx_bytes_per_sec),
            format_rate(n.physical_tx_bytes_per_sec)
        ),
        None => format_reading_state(&ctx.core.network).to_string(),
    };
    lines.push(kv_line("Network", net_str, pal.net, pal.muted));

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
                .any(|t| t.value.is_finite() && t.value >= ctx.ui.temp_warn_c as f64);
            let hot_badge = if hot { " [HOT]" } else { "" };
            let cpu_peak = peak_temp_for_group(&h.temperatures, ThermalGroup::Cpu);
            let temp_s = cpu_peak
                .or_else(|| {
                    h.temperatures
                        .iter()
                        .filter(|t| t.value.is_finite())
                        .map(|t| t.value)
                        .reduce(f64::max)
                })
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
                if hot { pal.crit } else { pal.thermal },
            )
        }
        None => (
            format_reading_state(&ctx.hw.hardware).to_string(),
            pal.muted,
        ),
    };
    lines.push(kv_line("Thermal", therm_str, therm_color, pal.muted));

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
                let pct = p
                    .charge_pct
                    .map(|v| format!("{v:.0}%"))
                    .unwrap_or("--".into());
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
                format!(
                    "{}{} (no internal battery){}",
                    gpu_prefix,
                    p.power_source.label(),
                    sys_in
                )
            }
        }
        None => format!("{}{}", gpu_prefix, format_reading_state(&ctx.hw.power)),
    };
    lines.push(kv_line("Power", pwr_str, pal.power, pal.muted));

    lines
}

// ============================================================================
// Cockpit & Shared Oscilloscope Cards
// ============================================================================

fn render_cpu_card(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>, hud_mode: bool) {
    let pal = ctx.ui.theme.palette();
    let cpu_alert = ctx
        .core
        .cpu
        .value()
        .is_some_and(|c| c.total_pct >= ctx.ui.cpu_warn_pct as f64);
    let title_label = if hud_mode {
        " CPU & SoC Activity "
    } else {
        " CPU "
    };

    let mut left_spans = vec![
        Span::styled(
            title_label,
            Style::default()
                .fg(if cpu_alert { pal.crit } else { pal.cpu })
                .add_modifier(Modifier::BOLD),
        ),
        reading_badge_span(&ctx.core.cpu, &pal),
    ];
    if cpu_alert {
        left_spans.push(Span::styled(
            " [ALERT] ",
            Style::default()
                .fg(pal.tab_active_fg)
                .bg(pal.crit)
                .add_modifier(Modifier::BOLD),
        ));
    }

    let right_title = ctx.core.cpu.value().map(|c| {
        let pct_col = if cpu_alert {
            pal.crit
        } else {
            pct_color_pal(c.total_pct, &pal)
        };
        if hud_mode {
            Line::from(vec![
                Span::styled(
                    format!(" {:.1}%", c.total_pct),
                    Style::default().fg(pct_col).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(" · load {:.2} ", c.load_avg[0]),
                    Style::default().fg(pal.muted),
                ),
            ])
        } else {
            Line::from(Span::styled(
                format!(" {:.1}% ", c.total_pct),
                Style::default().fg(pct_col).add_modifier(Modifier::BOLD),
            ))
        }
    });

    let border_col = if cpu_alert { pal.crit } else { pal.border };
    let block = card_block(area, Line::from(left_spans), right_title, border_col);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines = Vec::new();
    match ctx.core.cpu.value() {
        Some(c) => {
            let w = inner.width as usize;
            let h = inner.height as usize;

            // Row 1: Segmented User + Sys + Idle bar
            if w > 0 {
                let sys_total = (c.system_pct + c.nice_pct).max(0.0);
                lines.push(Line::from(segmented_bar_spans(
                    &[(c.user_pct, pal.cpu), (sys_total, pal.cpu_sys)],
                    100.0,
                    w,
                    pal.track,
                )));
            }

            // Optional Row 2: usr / sys / idle breakdown (in Cockpit or tall HUD)
            let show_breakdown_row = !hud_mode || h >= 7;
            if show_breakdown_row {
                lines.push(Line::from(vec![
                    Span::styled("usr ", Style::default().fg(pal.muted)),
                    Span::styled(
                        format!("{:4.1}%", c.user_pct),
                        Style::default().fg(pal.cpu).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("   sys ", Style::default().fg(pal.muted)),
                    Span::styled(
                        format!("{:4.1}%", c.system_pct),
                        Style::default()
                            .fg(pal.cpu_sys)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("   idle ", Style::default().fg(pal.muted)),
                    Span::styled(format!("{:4.1}%", c.idle_pct), Style::default().fg(pal.text)),
                ]));
            }

            // Build bottom telemetry rows first so we know exact chart row budget
            let mut footer_rows: Vec<Line<'static>> = Vec::new();
            if let Some(soc) = ctx.hw.soc.value() {
                if !soc.clusters.is_empty() && h >= 6 {
                    let mut cl_spans = Vec::new();
                    for (i, cl) in soc.clusters.iter().take(2).enumerate() {
                        if i > 0 {
                            cl_spans.push(Span::raw("  "));
                        }
                        let freq = cl
                            .active_freq_mhz
                            .map(|m| format!("@{m:.0}MHz"))
                            .unwrap_or_default();
                        cl_spans.push(Span::styled(
                            format!("{} ", cl.name),
                            Style::default().fg(pal.muted),
                        ));
                        cl_spans.push(Span::styled(
                            format!("{:.0}%", cl.active_pct),
                            Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
                        ));
                        if !freq.is_empty() {
                            cl_spans.push(Span::styled(freq, Style::default().fg(pal.accent)));
                        }
                    }
                    footer_rows.push(Line::from(cl_spans));
                }
            } else if h >= 7 {
                footer_rows.push(Line::from(Span::styled(
                    truncate_str(&c.topology.brand, w),
                    Style::default().fg(pal.muted),
                )));
            }

            // Cores micro-bar array + Load (or usr/sys when HUD is compact)
            let suffix = if hud_mode && !show_breakdown_row {
                format!("  u:{:.0}% s:{:.0}%", c.user_pct, c.system_pct)
            } else {
                format!("  Load {:.2} {:.2} {:.2}", c.load_avg[0], c.load_avg[1], c.load_avg[2])
            };
            let prefix = "Cores ";
            let bar_budget = w
                .saturating_sub(prefix.width() + suffix.width())
                .clamp(4, 24);
            let mut core_line = vec![Span::styled(prefix, Style::default().fg(pal.muted))];
            core_line.extend(core_micro_bars(&c.cores, bar_budget, &pal));
            core_line.push(Span::styled(suffix, Style::default().fg(pal.muted)));
            footer_rows.push(Line::from(core_line));

            // Middle: Solid Braille Area Chart using exact remaining vertical budget
            let used_rows = lines.len() + footer_rows.len();
            let chart_rows = h.saturating_sub(used_rows).min(if hud_mode { 5 } else { 3 });
            if chart_rows > 0 && w >= 4 {
                for row in braille_area_lines(&ctx.history.cpu_pct, w, chart_rows, Some(100.0)) {
                    lines.push(Line::from(Span::styled(row, Style::default().fg(pal.cpu))));
                }
            }
            lines.extend(footer_rows);
        }
        None => {
            lines.push(Line::from(Span::styled(
                format!("Status: {}", format_reading_state(&ctx.core.cpu)),
                Style::default().fg(pal.muted),
            )));
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_mem_card(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>, hud_mode: bool) {
    let pal = ctx.ui.theme.palette();
    let mem_alert = ctx
        .core
        .memory
        .value()
        .is_some_and(|m| m.used_pct() >= ctx.ui.mem_warn_pct as f64);

    let mut left_spans = vec![
        Span::styled(
            " Memory ",
            Style::default()
                .fg(if mem_alert { pal.crit } else { pal.mem })
                .add_modifier(Modifier::BOLD),
        ),
        reading_badge_span(&ctx.core.memory, &pal),
    ];
    if mem_alert {
        left_spans.push(Span::styled(
            " [ALERT] ",
            Style::default()
                .fg(pal.tab_active_fg)
                .bg(pal.crit)
                .add_modifier(Modifier::BOLD),
        ));
    }

    let right_title = ctx.core.memory.value().map(|m| {
        let pct = m.used_pct();
        let pct_col = if mem_alert {
            pal.crit
        } else {
            pct_color_pal(pct, &pal)
        };
        let p_col = pressure_dot_color(m.pressure, &pal);
        let p_lbl = m.pressure.map(|p| p.label()).unwrap_or("--");
        Line::from(vec![
            Span::styled(
                format!(" {:.1}%", pct),
                Style::default().fg(pct_col).add_modifier(Modifier::BOLD),
            ),
            Span::styled(" · ", Style::default().fg(pal.muted)),
            Span::styled("● ", Style::default().fg(p_col)),
            Span::styled(format!("{p_lbl} "), Style::default().fg(pal.text)),
        ])
    });

    let border_col = if mem_alert { pal.crit } else { pal.border };
    let block = card_block(area, Line::from(left_spans), right_title, border_col);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines = Vec::new();
    match ctx.core.memory.value() {
        Some(m) => {
            let w = inner.width as usize;
            let h = inner.height as usize;

            // Row 1: Segmented Memory composition bar (App / Wired / Comp / Cached)
            if w > 0 {
                lines.push(Line::from(segmented_bar_spans(
                    &[
                        (m.app_bytes as f64, pal.mem),
                        (m.wired_bytes as f64, pal.mem_wired),
                        (m.compressed_bytes as f64, pal.mem_comp),
                        (m.cached_files_bytes as f64, pal.mem_cached),
                    ],
                    m.total_bytes.max(1) as f64,
                    w,
                    pal.track,
                )));
            }

            // Row 2: Used/Total & Swap
            if hud_mode {
                let mut row2 = vec![
                    Span::styled(
                        format!(
                            "{}/{}",
                            format_bytes_compact(m.used_bytes),
                            format_bytes_compact(m.total_bytes)
                        ),
                        Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(" · ", Style::default().fg(pal.muted)),
                    Span::styled("■", Style::default().fg(pal.mem)),
                    Span::styled(
                        format!("A:{} ", format_bytes_compact(m.app_bytes)),
                        Style::default().fg(pal.muted),
                    ),
                    Span::styled("■", Style::default().fg(pal.mem_wired)),
                    Span::styled(
                        format!("W:{} ", format_bytes_compact(m.wired_bytes)),
                        Style::default().fg(pal.muted),
                    ),
                    Span::styled("■", Style::default().fg(pal.mem_comp)),
                    Span::styled(
                        format!("C:{}", format_bytes_compact(m.compressed_bytes)),
                        Style::default().fg(pal.muted),
                    ),
                ];
                let swp_s = format!(" Swp {}", format_opt_swap(m.swap_used_bytes, m.swap_total_bytes));
                let cur_w: usize = row2.iter().map(|s| s.content.width()).sum();
                if cur_w + swp_s.width() <= w {
                    row2.push(Span::styled(swp_s, Style::default().fg(pal.muted)));
                }
                lines.push(Line::from(row2));
            } else {
                lines.push(Line::from(vec![
                    Span::styled(
                        format!(
                            "{} / {}",
                            format_bytes(m.used_bytes),
                            format_bytes(m.total_bytes)
                        ),
                        Style::default().fg(pal.text).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("    Swap ", Style::default().fg(pal.muted)),
                    Span::styled(
                        format_opt_swap(m.swap_used_bytes, m.swap_total_bytes),
                        Style::default().fg(pal.text),
                    ),
                ]));
            }

            let mut footer_rows: Vec<Line<'static>> = Vec::new();
            if !hud_mode {
                footer_rows.push(Line::from(vec![
                    Span::styled("■", Style::default().fg(pal.mem)),
                    Span::styled(
                        format!("App {} ", format_bytes_compact(m.app_bytes)),
                        Style::default().fg(pal.muted),
                    ),
                    Span::styled("■", Style::default().fg(pal.mem_wired)),
                    Span::styled(
                        format!("Wir {} ", format_bytes_compact(m.wired_bytes)),
                        Style::default().fg(pal.muted),
                    ),
                    Span::styled("■", Style::default().fg(pal.mem_comp)),
                    Span::styled(
                        format!("Cmp {} ", format_bytes_compact(m.compressed_bytes)),
                        Style::default().fg(pal.muted),
                    ),
                    Span::styled("■", Style::default().fg(pal.mem_cached)),
                    Span::styled(
                        format!("Cch {}", format_bytes_compact(m.cached_files_bytes)),
                        Style::default().fg(pal.muted),
                    ),
                ]));
                if h >= 6 {
                    let p_col = pressure_dot_color(m.pressure, &pal);
                    let p_lbl = m.pressure.map(|p| p.label()).unwrap_or("--");
                    footer_rows.push(Line::from(vec![
                        Span::styled("Pressure ", Style::default().fg(pal.muted)),
                        Span::styled("● ", Style::default().fg(p_col)),
                        Span::styled(format!("{p_lbl} "), Style::default().fg(pal.text)),
                        Span::styled(
                            format!("· SwapIn {} Out {}", m.swapins_total, m.swapouts_total),
                            Style::default().fg(pal.muted),
                        ),
                    ]));
                }
            }

            let used_rows = lines.len() + footer_rows.len();
            let chart_rows = h.saturating_sub(used_rows).min(if hud_mode { 4 } else { 3 });
            if chart_rows > 0 && w >= 4 {
                for row in braille_area_lines(&ctx.history.mem_pct, w, chart_rows, Some(100.0)) {
                    lines.push(Line::from(Span::styled(row, Style::default().fg(pal.mem))));
                }
            }
            lines.extend(footer_rows);
        }
        None => {
            lines.push(Line::from(Span::styled(
                format!("Status: {}", format_reading_state(&ctx.core.memory)),
                Style::default().fg(pal.muted),
            )));
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_net_card(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let if_tag = ctx
        .core
        .network
        .value()
        .and_then(|n| n.primary_interface.as_deref())
        .map(|i| format!(" Network · {i} "))
        .unwrap_or_else(|| " Network (en*) ".to_string());

    let left_title = Line::from(vec![
        Span::styled(
            if_tag,
            Style::default().fg(pal.net).add_modifier(Modifier::BOLD),
        ),
        reading_badge_span(&ctx.core.network, &pal),
    ]);
    let right_title = ctx.core.network.value().map(|n| {
        Line::from(vec![
            Span::styled(
                format!(" ↓{}", format_rate_compact(n.physical_rx_bytes_per_sec)),
                Style::default().fg(pal.net).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
            Span::styled(
                format!("↑{} ", format_rate_compact(n.physical_tx_bytes_per_sec)),
                Style::default().fg(pal.net_tx).add_modifier(Modifier::BOLD),
            ),
        ])
    });

    let block = card_block(area, left_title, right_title, pal.border);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines = Vec::new();
    match ctx.core.network.value() {
        Some(n) => {
            let w = inner.width as usize;
            let h = inner.height as usize;

            let mut footer_rows = Vec::new();
            let route_line = match (&n.primary_ipv4, &n.default_gateway) {
                (Some(ip), Some(gw)) => format!("IP {ip} · GW {gw}"),
                (Some(ip), None) => format!("IP {ip}"),
                _ => "No active IPv4 route".into(),
            };
            footer_rows.push(Line::from(Span::styled(
                truncate_str(&route_line, w),
                Style::default().fg(pal.muted),
            )));

            // Wi-Fi signal bars + TCP/UDP sockets row
            let mut link_spans: Vec<Span<'static>> = Vec::new();
            if let Some(wifi) = ctx.hw.wifi.value() {
                if wifi.associated {
                    link_spans.push(Span::styled("Wi-Fi ", Style::default().fg(pal.muted)));
                    link_spans.extend(wifi_signal_bars(wifi.rssi_dbm, &pal));
                    if let Some(rssi) = wifi.rssi_dbm {
                        link_spans.push(Span::styled(
                            format!(" {rssi}dBm"),
                            Style::default().fg(pal.text),
                        ));
                    }
                    if let Some(rate) = wifi.tx_rate_mbps {
                        link_spans.push(Span::styled(
                            format!(" {rate:.0}M"),
                            Style::default().fg(pal.accent),
                        ));
                    }
                }
            }
            if let (Some(tcp), Some(udp)) = (n.tcp_sockets, n.udp_sockets) {
                if !link_spans.is_empty() {
                    link_spans.push(Span::styled(" · ", Style::default().fg(pal.border)));
                }
                link_spans.push(Span::styled(
                    format!("TCP {tcp} UDP {udp}"),
                    Style::default().fg(pal.muted),
                ));
            }
            if !link_spans.is_empty() {
                footer_rows.push(Line::from(link_spans));
            }

            // Mirror RX/TX oscilloscope in available middle height
            let avail = h.saturating_sub(footer_rows.len());
            if w >= 6 && avail >= 3 {
                let show_axis = avail >= 3;
                let graph_rows = if show_axis { avail - 1 } else { avail };
                let up_r = (graph_rows + 1) / 2;
                let lo_r = graph_rows - up_r;
                let (up_lines, lo_lines) = braille_mirror_lines(
                    &ctx.history.net_rx_bps,
                    &ctx.history.net_tx_bps,
                    w,
                    up_r.min(2),
                    lo_r.min(2),
                    None,
                );
                for r in up_lines {
                    lines.push(Line::from(Span::styled(r, Style::default().fg(pal.net))));
                }
                if show_axis {
                    push_mirror_axis_dual(&mut lines, "RX", pal.net, "TX", pal.net_tx, w, &pal);
                }
                for r in lo_lines {
                    lines.push(Line::from(Span::styled(r, Style::default().fg(pal.net_tx))));
                }
            } else if w >= 6 && avail >= 2 {
                let (up_lines, lo_lines) = braille_mirror_lines(
                    &ctx.history.net_rx_bps,
                    &ctx.history.net_tx_bps,
                    w,
                    1,
                    1,
                    None,
                );
                for r in up_lines {
                    lines.push(Line::from(Span::styled(r, Style::default().fg(pal.net))));
                }
                for r in lo_lines {
                    lines.push(Line::from(Span::styled(r, Style::default().fg(pal.net_tx))));
                }
            } else if avail >= 1 {
                lines.push(Line::from(vec![
                    Span::styled("↓ ", Style::default().fg(pal.net)),
                    Span::styled(
                        format!("{:<12}", format_rate(n.physical_rx_bytes_per_sec)),
                        Style::default().fg(pal.text),
                    ),
                    Span::styled("↑ ", Style::default().fg(pal.net_tx)),
                    Span::styled(
                        format_rate(n.physical_tx_bytes_per_sec),
                        Style::default().fg(pal.text),
                    ),
                ]));
            }

            lines.extend(footer_rows);
        }
        None => {
            lines.push(Line::from(Span::styled(
                format!("Status: {}", format_reading_state(&ctx.core.network)),
                Style::default().fg(pal.muted),
            )));
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_hud_net_oscilloscope(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let left_title = Line::from(vec![
        Span::styled(
            " Network Oscilloscope ",
            Style::default().fg(pal.net).add_modifier(Modifier::BOLD),
        ),
        reading_badge_span(&ctx.core.network, &pal),
    ]);
    let right_title = ctx.core.network.value().map(|n| {
        Line::from(vec![
            Span::styled(
                format!(" ↓{}", format_rate_compact(n.physical_rx_bytes_per_sec)),
                Style::default().fg(pal.net).add_modifier(Modifier::BOLD),
            ),
            Span::raw("  "),
            Span::styled(
                format!("↑{} ", format_rate_compact(n.physical_tx_bytes_per_sec)),
                Style::default().fg(pal.net_tx).add_modifier(Modifier::BOLD),
            ),
        ])
    });

    let block = card_block(area, left_title, right_title, pal.border);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines = Vec::new();
    match ctx.core.network.value() {
        Some(_) => {
            let w = inner.width as usize;
            let h = inner.height as usize;
            if w >= 6 && h >= 3 {
                let graph_rows = h - 1;
                let up_r = ((graph_rows + 1) / 2).min(3);
                let lo_r = (graph_rows - up_r).min(3);
                let (up_lines, lo_lines) = braille_mirror_lines(
                    &ctx.history.net_rx_bps,
                    &ctx.history.net_tx_bps,
                    w,
                    up_r,
                    lo_r,
                    None,
                );
                for r in up_lines {
                    lines.push(Line::from(Span::styled(r, Style::default().fg(pal.net))));
                }
                push_mirror_axis_dual(&mut lines, "RX", pal.net, "TX", pal.net_tx, w, &pal);
                for r in lo_lines {
                    lines.push(Line::from(Span::styled(r, Style::default().fg(pal.net_tx))));
                }
            } else if w >= 6 && h >= 2 {
                let (up_lines, lo_lines) = braille_mirror_lines(
                    &ctx.history.net_rx_bps,
                    &ctx.history.net_tx_bps,
                    w,
                    1,
                    1,
                    None,
                );
                for r in up_lines {
                    lines.push(Line::from(Span::styled(r, Style::default().fg(pal.net))));
                }
                for r in lo_lines {
                    lines.push(Line::from(Span::styled(r, Style::default().fg(pal.net_tx))));
                }
            }
        }
        None => {
            lines.push(Line::from(Span::styled(
                format!("Status: {}", format_reading_state(&ctx.core.network)),
                Style::default().fg(pal.muted),
            )));
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_disk_card(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let left_title = Line::from(vec![
        Span::styled(
            " Disk I/O · Physical ",
            Style::default().fg(pal.disk).add_modifier(Modifier::BOLD),
        ),
        reading_badge_span(&ctx.core.disks, &pal),
    ]);
    let right_title = ctx.core.disks.value().map(|d| {
        Line::from(vec![
            Span::styled(
                format!(" R {}", format_rate_compact(d.total_read_bytes_per_sec)),
                Style::default()
                    .fg(pal.disk_read)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("  "),
            Span::styled(
                format!("W {} ", format_rate_compact(d.total_write_bytes_per_sec)),
                Style::default()
                    .fg(pal.disk_write)
                    .add_modifier(Modifier::BOLD),
            ),
        ])
    });

    let block = card_block(area, left_title, right_title, pal.border);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines = Vec::new();
    match ctx.core.disks.value() {
        Some(d) => {
            let w = inner.width as usize;
            let h = inner.height as usize;

            let mut footer_rows = Vec::new();
            if let Some(v) = d.volumes.first() {
                footer_rows.push(volume_gauge_line(v, w, &pal));
            }
            footer_rows.push(smart_summary_line(ctx, w, &pal));

            let avail = h.saturating_sub(footer_rows.len());
            if w >= 6 && avail >= 3 {
                let graph_rows = avail - 1;
                let up_r = ((graph_rows + 1) / 2).min(2);
                let lo_r = (graph_rows - up_r).min(2);
                let (up_lines, lo_lines) = braille_mirror_lines(
                    &ctx.history.disk_read_bps,
                    &ctx.history.disk_write_bps,
                    w,
                    up_r,
                    lo_r,
                    None,
                );
                for r in up_lines {
                    lines.push(Line::from(Span::styled(r, Style::default().fg(pal.disk_read))));
                }
                push_mirror_axis_dual(&mut lines, "R", pal.disk_read, "W", pal.disk_write, w, &pal);
                for r in lo_lines {
                    lines.push(Line::from(Span::styled(r, Style::default().fg(pal.disk_write))));
                }
            } else if w >= 6 && avail >= 2 {
                let (up_lines, lo_lines) = braille_mirror_lines(
                    &ctx.history.disk_read_bps,
                    &ctx.history.disk_write_bps,
                    w,
                    1,
                    1,
                    None,
                );
                for r in up_lines {
                    lines.push(Line::from(Span::styled(r, Style::default().fg(pal.disk_read))));
                }
                for r in lo_lines {
                    lines.push(Line::from(Span::styled(r, Style::default().fg(pal.disk_write))));
                }
            }

            lines.extend(footer_rows);
        }
        None => {
            lines.push(Line::from(Span::styled(
                format!("Status: {}", format_reading_state(&ctx.core.disks)),
                Style::default().fg(pal.muted),
            )));
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn volume_gauge_line(v: &crate::model::VolumeStats, width: usize, pal: &ThemePalette) -> Line<'static> {
    let pct = v.used_pct();
    let mount = pad_to_cols(&v.mount_point, 6);
    let tail = format!(
        " {:>3.0}% {}/{}",
        pct,
        format_bytes_compact(v.used_bytes),
        format_bytes_compact(v.total_bytes)
    );
    let bar_w = width.saturating_sub(mount.width() + tail.width() + 1).min(24);
    let col = if pct >= 90.0 {
        pal.crit
    } else if pct >= 75.0 {
        pal.warn
    } else {
        pal.disk
    };
    let mut spans = vec![Span::styled(format!("{mount} "), Style::default().fg(pal.text))];
    if bar_w >= 2 {
        spans.extend(single_bar_spans(pct / 100.0, bar_w, col, pal.track));
    }
    spans.push(Span::styled(tail, Style::default().fg(pal.muted)));
    Line::from(spans)
}

fn smart_summary_line(ctx: &RenderContext<'_>, width: usize, pal: &ThemePalette) -> Line<'static> {
    if ctx.smart_in_flight {
        return Line::from(Span::styled(
            "NVMe SMART · querying...",
            Style::default().fg(pal.warn),
        ));
    }
    if let Some(reading) = ctx.smart {
        if let Some(snap) = reading.value() {
            if let Some(h) = snap.devices.iter().find_map(|d| d.health.as_ref()) {
                let t = h
                    .temperature_c
                    .map(|c| ctx.ui.temp_unit.format_temp(c))
                    .unwrap_or_else(|| "--".into());
                let text = format!(
                    "NVMe · {t} · {}% wear · {}h",
                    h.percentage_used, h.power_on_hours
                );
                return Line::from(Span::styled(
                    truncate_str(&text, width),
                    Style::default().fg(if h.critical_warning != 0 {
                        pal.crit
                    } else {
                        pal.ok
                    }),
                ));
            }
        }
    }
    Line::from(Span::styled(
        truncate_str("NVMe SMART · press 3→s to query", width),
        Style::default().fg(pal.muted),
    ))
}

fn render_thermal_card(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let temp_alert = ctx.hw.hardware.value().is_some_and(|h| {
        h.temperatures
            .iter()
            .any(|t| t.value.is_finite() && t.value >= ctx.ui.temp_warn_c as f64)
    });
    let mut left_spans = vec![
        Span::styled(
            " Thermal & Fans ",
            Style::default()
                .fg(if temp_alert { pal.crit } else { pal.thermal })
                .add_modifier(Modifier::BOLD),
        ),
        reading_badge_span(&ctx.hw.hardware, &pal),
    ];
    if temp_alert {
        left_spans.push(Span::styled(
            " [HOT] ",
            Style::default()
                .fg(pal.tab_active_fg)
                .bg(pal.crit)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let right_title = overall_peak_temp(ctx).map(|t| {
        Line::from(Span::styled(
            format!(" Peak {} ", ctx.ui.temp_unit.format_temp(t)),
            Style::default()
                .fg(temp_color(t, ctx.ui.temp_warn_c, &pal))
                .add_modifier(Modifier::BOLD),
        ))
    });

    let border_col = if temp_alert { pal.crit } else { pal.border };
    let block = card_block(area, Line::from(left_spans), right_title, border_col);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines = Vec::new();
    match ctx.hw.hardware.value() {
        Some(h) => {
            let w = inner.width as usize;
            let max_rows = inner.height as usize;
            // Shared bar width across every thermal & fan row so right-hand values align vertically
            let aligned_bar_w = w.saturating_sub(20).min(22);

            let fan_rows = build_fan_gauge_lines(&h.fan_status, w, aligned_bar_w, &pal, 2);
            let temp_budget = max_rows.saturating_sub(fan_rows.len());

            let mut temp_rows = Vec::new();
            for (grp, short) in [
                (ThermalGroup::Cpu, "CPU "),
                (ThermalGroup::Gpu, "GPU "),
                (ThermalGroup::Storage, "SSD "),
                (ThermalGroup::Battery, "BAT "),
                (ThermalGroup::System, "SYS "),
            ] {
                if temp_rows.len() >= temp_budget {
                    break;
                }
                if let Some(peak) = peak_temp_for_group(&h.temperatures, grp) {
                    temp_rows.push(thermal_gauge_line(short, peak, aligned_bar_w, ctx, &pal));
                }
            }
            if temp_rows.is_empty() && temp_budget > 0 {
                temp_rows.push(Line::from(Span::styled(
                    "Temperatures: no verified sensors yet",
                    Style::default().fg(pal.muted),
                )));
            }

            lines.extend(temp_rows);
            lines.extend(fan_rows);
        }
        None => {
            lines.push(Line::from(Span::styled(
                format!("Status: {}", format_reading_state(&ctx.hw.hardware)),
                Style::default().fg(pal.muted),
            )));
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn thermal_gauge_line(
    label: &str,
    celsius: f64,
    bar_w: usize,
    ctx: &RenderContext<'_>,
    pal: &ThemePalette,
) -> Line<'static> {
    let val_str = format!("  {:>6}", ctx.ui.temp_unit.format_temp(celsius));
    let col = temp_color(celsius, ctx.ui.temp_warn_c, pal);
    let mut spans = vec![Span::styled(
        format!("{label} "),
        Style::default().fg(pal.muted),
    )];
    if bar_w >= 2 {
        spans.extend(single_bar_spans(
            (celsius / 100.0).clamp(0.0, 1.0),
            bar_w,
            col,
            pal.track,
        ));
    }
    spans.push(Span::styled(
        val_str,
        Style::default().fg(col).add_modifier(Modifier::BOLD),
    ));
    Line::from(spans)
}

fn build_fan_gauge_lines(
    fan_status: &FanStatus,
    width: usize,
    aligned_bar_w: usize,
    pal: &ThemePalette,
    max_fans: usize,
) -> Vec<Line<'static>> {
    match fan_status {
        FanStatus::Fanless { verified_by } => vec![Line::from(vec![
            Span::styled("Fans ", Style::default().fg(pal.muted)),
            Span::styled(
                format!(
                    "Fanless ({})",
                    truncate_str(verified_by, width.saturating_sub(16))
                ),
                Style::default().fg(pal.ok),
            ),
        ])],
        FanStatus::Fans { fans } => fans
            .iter()
            .take(max_fans)
            .map(|f| {
                let lbl = format!("Fan{} ", f.index);
                let cur_opt = f.current_rpm.filter(|v| v.is_finite());
                let max = f.max_rpm.filter(|m| m.is_finite() && *m > 0.0);
                let cur_s = cur_opt
                    .map(|v| format!("{v:.0}"))
                    .unwrap_or_else(|| "--".into());
                let tail = match max {
                    Some(m) => format!("  {cur_s}/{m:.0} RPM"),
                    None => format!("  {cur_s} RPM"),
                };
                let bar_w = aligned_bar_w.min(width.saturating_sub(lbl.width() + tail.width()));
                let ratio = match (cur_opt, max) {
                    (Some(cur), Some(m)) => (cur / m).clamp(0.0, 1.0),
                    _ => 0.0,
                };
                let val_color = if cur_opt.is_some() { pal.text } else { pal.muted };
                let mut spans = vec![Span::styled(lbl, Style::default().fg(pal.muted))];
                if bar_w >= 2 {
                    spans.extend(single_bar_spans(ratio, bar_w, pal.accent, pal.track));
                }
                spans.push(Span::styled(tail, Style::default().fg(val_color)));
                Line::from(spans)
            })
            .collect(),
        FanStatus::Unavailable { reason } => vec![Line::from(Span::styled(
            truncate_str(&format!("Fans: {reason}"), width),
            Style::default().fg(pal.muted),
        ))],
    }
}

fn render_power_card(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let left_title = Line::from(vec![
        Span::styled(
            " GPU · Power · Devices ",
            Style::default().fg(pal.power).add_modifier(Modifier::BOLD),
        ),
        reading_badge_span(&ctx.hw.power, &pal),
    ]);
    let right_title = headline_power_watts(ctx)
        .map(|w| {
            Line::from(Span::styled(
                format!(" {w:.1}W "),
                Style::default().fg(pal.power).add_modifier(Modifier::BOLD),
            ))
        })
        .or_else(|| {
            ctx.hw
                .power
                .value()
                .and_then(|p| p.charge_pct)
                .map(|pct| {
                    Line::from(Span::styled(
                        format!(" {pct:.0}% "),
                        Style::default().fg(pal.ok).add_modifier(Modifier::BOLD),
                    ))
                })
        });

    let block = card_block(area, left_title, right_title, pal.border);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let w = inner.width as usize;
    let mut lines = Vec::new();

    // 1. GPU utilization gauge + frequency
    if let Some(g) = ctx.hw.gpu.value() {
        if let Some(dev) = g.devices.first() {
            let lbl = format!("{} ", pad_to_cols(&dev.name, 10));
            let util_opt = dev.device_util_pct.filter(|u| u.is_finite());
            let util_s = util_opt
                .map(|u| format!("{u:>3.0}%"))
                .unwrap_or_else(|| " --%".into());
            let freq_s = ctx
                .hw
                .soc
                .value()
                .and_then(|s| s.gpu_active_freq_mhz)
                .map(|m| format!(" · {m:.0}MHz"))
                .unwrap_or_default();
            let tail = format!(" {util_s}{freq_s}");
            let bar_w = w.saturating_sub(lbl.width() + tail.width()).min(18);
            let mut spans = vec![Span::styled(lbl, Style::default().fg(pal.text))];
            if bar_w >= 2 {
                let ratio = util_opt.map(|u| (u / 100.0).clamp(0.0, 1.0)).unwrap_or(0.0);
                spans.extend(single_bar_spans(ratio, bar_w, pal.accent, pal.track));
            }
            spans.push(Span::styled(tail, Style::default().fg(pal.muted)));
            lines.push(Line::from(spans));
        }
    }

    // 2. SoC Power domains (Apple Silicon) or GPU Memory
    if let Some(soc) = ctx.hw.soc.value() {
        let mut p_parts = Vec::new();
        let mut segs = Vec::new();
        let colors = [pal.cpu, pal.accent, pal.mem, pal.disk];
        for (i, d) in soc.power_domains.iter().take(4).enumerate() {
            let c = colors[i % colors.len()];
            match (d.state, d.watts) {
                (PowerDomainState::Valid, Some(wt)) => {
                    p_parts.push(format!("{} {wt:.1}W", d.name));
                    segs.push((wt, c));
                }
                (PowerDomainState::Held, Some(wt)) => {
                    p_parts.push(format!("{} ~{wt:.1}W", d.name));
                    segs.push((wt, c));
                }
                _ => {}
            }
        }
        if !p_parts.is_empty() {
            let summary = p_parts.join(" ");
            let lbl = "SoC Power  ";
            let bar_w = w
                .saturating_sub(lbl.width() + summary.width() + 2)
                .min(14);
            let mut spans = vec![Span::styled(lbl, Style::default().fg(pal.muted))];
            let consumed = if bar_w >= 4 {
                let total_w: f64 = segs.iter().map(|(v, _)| *v).sum::<f64>().max(1.0);
                spans.extend(segmented_bar_spans(&segs, total_w, bar_w, pal.track));
                spans.push(Span::raw(" "));
                lbl.width() + bar_w + 1
            } else {
                lbl.width()
            };
            spans.push(Span::styled(
                truncate_str(&summary, w.saturating_sub(consumed)),
                Style::default().fg(pal.text),
            ));
            lines.push(Line::from(spans));
        }
    }

    // 3. Power source / Internal battery
    match ctx.hw.power.value() {
        Some(p) => {
            if p.has_internal_battery {
                let pct_opt = p.charge_pct.filter(|v| v.is_finite());
                let batt_col = match pct_opt {
                    Some(pct) if pct <= 15.0 => pal.crit,
                    Some(pct) if pct <= 30.0 => pal.warn,
                    Some(_) => pal.ok,
                    None => pal.muted,
                };
                let pct_s = pct_opt
                    .map(|v| format!("{v:.0}%"))
                    .unwrap_or_else(|| "--%".into());
                let net_w = p
                    .battery_net_power_w
                    .map(|wt| format!(" {wt:+.1}W"))
                    .unwrap_or_default();
                let tail = format!(" {pct_s} ({}){net_w}", battery_status_label(p));
                let lbl = "Battery    ";
                let bar_w = w.saturating_sub(lbl.width() + tail.width()).min(14);
                let mut spans = vec![Span::styled(lbl, Style::default().fg(pal.muted))];
                if bar_w >= 2 {
                    let ratio = pct_opt.map(|v| (v / 100.0).clamp(0.0, 1.0)).unwrap_or(0.0);
                    spans.extend(single_bar_spans(ratio, bar_w, batt_col, pal.track));
                }
                spans.push(Span::styled(
                    tail,
                    Style::default().fg(if pct_opt.is_some() { pal.text } else { pal.muted }),
                ));
                lines.push(Line::from(spans));
            } else {
                let sys_in = p
                    .system_input_power_w
                    .map(|wt| format!("In {wt:.2}W · "))
                    .unwrap_or_default();
                lines.push(Line::from(vec![
                    Span::styled("Power      ", Style::default().fg(pal.muted)),
                    Span::styled(
                        format!("{sys_in}{} (No Battery)", p.power_source.label()),
                        Style::default().fg(pal.text),
                    ),
                ]));
            }
        }
        None => {
            lines.push(Line::from(Span::styled(
                format!("Power: {}", format_reading_state(&ctx.hw.power)),
                Style::default().fg(pal.muted),
            )));
        }
    }

    // 4. Shared GPU Mem + Bluetooth peripherals
    let mut extra_parts = Vec::new();
    if let Some(dev) = ctx.hw.gpu.value().and_then(|g| g.devices.first()) {
        if let Some(shared) = dev.shared_mem_in_use_bytes {
            extra_parts.push(format!("Shared {}", format_bytes_compact(shared)));
        } else if let (Some(vu), Some(vt)) = (dev.vram_used_bytes, dev.vram_total_bytes) {
            extra_parts.push(format!(
                "VRAM {}/{}",
                format_bytes_compact(vu),
                format_bytes_compact(vt)
            ));
        }
    }
    if let Some(bt) = ctx.hw.bluetooth.value() {
        for d in bt.devices.iter().take(2) {
            extra_parts.push(format!(
                "BT {} [{}]",
                truncate_str(&d.name, 14),
                d.format_battery_summary()
            ));
        }
    }
    if !extra_parts.is_empty() {
        lines.push(Line::from(Span::styled(
            truncate_str(&extra_parts.join(" · "), w),
            Style::default().fg(pal.accent),
        )));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

// ============================================================================
// HUD Right-Side Drawer Cards (Style C)
// ============================================================================

fn render_hud_hw_thermal_drawer(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let temp_alert = ctx.hw.hardware.value().is_some_and(|h| {
        h.temperatures
            .iter()
            .any(|t| t.value.is_finite() && t.value >= ctx.ui.temp_warn_c as f64)
    });
    let mut left_spans = vec![
        Span::styled(
            " Hardware & Thermal ",
            Style::default()
                .fg(if temp_alert { pal.crit } else { pal.thermal })
                .add_modifier(Modifier::BOLD),
        ),
        reading_badge_span(&ctx.hw.hardware, &pal),
    ];
    if temp_alert {
        left_spans.push(Span::styled(
            "[HOT] ",
            Style::default()
                .fg(pal.tab_active_fg)
                .bg(pal.crit)
                .add_modifier(Modifier::BOLD),
        ));
    }

    let border_col = if temp_alert { pal.crit } else { pal.border };
    let block = card_block(area, Line::from(left_spans), None, border_col);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let w = inner.width as usize;
    let max_rows = inner.height as usize;
    let mut lines = Vec::new();

    // GPU row
    if let Some(dev) = ctx.hw.gpu.value().and_then(|g| g.devices.first()) {
        let util_opt = dev.device_util_pct.filter(|u| u.is_finite());
        let util_s = util_opt
            .map(|u| format!("{u:>3.0}%"))
            .unwrap_or_else(|| " --%".into());
        let freq = ctx
            .hw
            .soc
            .value()
            .and_then(|s| s.gpu_active_freq_mhz)
            .map(|m| format!(" · {m:.0}MHz"))
            .unwrap_or_default();
        let tail = format!(" {util_s}{freq}");
        let lbl = format!("GPU  {} ", pad_to_cols(&dev.name, 9));
        let bar_w = w.saturating_sub(lbl.width() + tail.width()).min(14);
        let mut spans = vec![Span::styled(lbl, Style::default().fg(pal.muted))];
        if bar_w >= 2 {
            let ratio = util_opt.map(|u| (u / 100.0).clamp(0.0, 1.0)).unwrap_or(0.0);
            spans.extend(single_bar_spans(ratio, bar_w, pal.accent, pal.track));
        }
        spans.push(Span::styled(
            tail,
            Style::default().fg(if util_opt.is_some() { pal.text } else { pal.muted }),
        ));
        lines.push(Line::from(spans));
    }

    // SoC Power row
    if let Some(soc) = ctx.hw.soc.value() {
        let p_str = soc
            .power_domains
            .iter()
            .filter_map(|d| match (d.state, d.watts) {
                (PowerDomainState::Valid, Some(wt)) => Some(format!("{} {wt:.1}W", d.name)),
                (PowerDomainState::Held, Some(wt)) => Some(format!("{} ~{wt:.1}W", d.name)),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" · ");
        if !p_str.is_empty() {
            lines.push(Line::from(vec![
                Span::styled("SoC  ", Style::default().fg(pal.muted)),
                Span::styled(
                    truncate_str(&p_str, w.saturating_sub(5)),
                    Style::default().fg(pal.power),
                ),
            ]));
        }
    }

    // Thermal groups + Fans (aligned bars)
    if let Some(h) = ctx.hw.hardware.value() {
        let aligned_bar_w = w.saturating_sub(19).min(18);
        for (grp, short) in [
            (ThermalGroup::Cpu, "CPU "),
            (ThermalGroup::Gpu, "GPU "),
            (ThermalGroup::Storage, "SSD "),
            (ThermalGroup::Battery, "BAT "),
        ] {
            if lines.len() + 2 >= max_rows {
                break;
            }
            if let Some(peak) = peak_temp_for_group(&h.temperatures, grp) {
                lines.push(thermal_gauge_line(short, peak, aligned_bar_w, ctx, &pal));
            }
        }
        for fl in build_fan_gauge_lines(&h.fan_status, w, aligned_bar_w, &pal, 1) {
            if lines.len() < max_rows {
                lines.push(fl);
            }
        }
    }

    // Power / Battery row
    if lines.len() < max_rows {
        if let Some(p) = ctx.hw.power.value() {
            if p.has_internal_battery {
                let pct_opt = p.charge_pct.filter(|v| v.is_finite());
                let batt_col = match pct_opt {
                    Some(pct) if pct <= 15.0 => pal.crit,
                    Some(pct) if pct <= 30.0 => pal.warn,
                    Some(_) => pal.ok,
                    None => pal.muted,
                };
                let pct_s = pct_opt
                    .map(|v| format!("{v:.0}%"))
                    .unwrap_or_else(|| "--%".into());
                let net_w = p
                    .battery_net_power_w
                    .map(|wt| format!(" {wt:+.1}W"))
                    .unwrap_or_default();
                let tail = format!(" {pct_s}{net_w}");
                let lbl = "Batt ";
                let bar_w = w.saturating_sub(lbl.width() + tail.width()).min(18);
                let mut spans = vec![Span::styled(lbl, Style::default().fg(pal.muted))];
                if bar_w >= 2 {
                    let ratio = pct_opt.map(|v| (v / 100.0).clamp(0.0, 1.0)).unwrap_or(0.0);
                    spans.extend(single_bar_spans(ratio, bar_w, batt_col, pal.track));
                }
                spans.push(Span::styled(
                    tail,
                    Style::default().fg(if pct_opt.is_some() { pal.text } else { pal.muted }),
                ));
                lines.push(Line::from(spans));
            } else {
                let sys_in = p
                    .system_input_power_w
                    .map(|wt| format!(" · In {wt:.2}W"))
                    .unwrap_or_default();
                lines.push(Line::from(vec![
                    Span::styled("Pwr  ", Style::default().fg(pal.muted)),
                    Span::styled(
                        truncate_str(
                            &format!("{}{sys_in} · No Battery", p.power_source.label()),
                            w.saturating_sub(5),
                        ),
                        Style::default().fg(pal.text),
                    ),
                ]));
            }
        }
    }

    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("Status: {}", format_reading_state(&ctx.hw.hardware)),
            Style::default().fg(pal.muted),
        )));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_hud_storage_net_drawer(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let left_title = Line::from(vec![
        Span::styled(
            " Storage & Network ",
            Style::default().fg(pal.disk).add_modifier(Modifier::BOLD),
        ),
        reading_badge_span(&ctx.core.disks, &pal),
    ]);
    let block = card_block(area, left_title, None, pal.border);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let w = inner.width as usize;
    let mut lines = Vec::new();

    if let Some(d) = ctx.core.disks.value() {
        lines.push(Line::from(vec![
            Span::styled("Disk ", Style::default().fg(pal.muted)),
            Span::styled("R ", Style::default().fg(pal.disk_read)),
            Span::styled(
                format!("{:<10} ", format_rate(d.total_read_bytes_per_sec)),
                Style::default().fg(pal.text),
            ),
            Span::styled("W ", Style::default().fg(pal.disk_write)),
            Span::styled(
                format_rate(d.total_write_bytes_per_sec),
                Style::default().fg(pal.text),
            ),
        ]));
        if let Some(v) = d.volumes.first() {
            lines.push(volume_gauge_line(v, w, &pal));
        }
    }

    if let Some(n) = ctx.core.network.value() {
        let iface = n.primary_interface.as_deref().unwrap_or("en*");
        let iface_lbl = format!("{} ", pad_to_cols(iface, 5));
        let route = match (&n.primary_ipv4, &n.default_gateway) {
            (Some(ip), Some(gw)) => format!("{ip} · GW {gw}"),
            (Some(ip), None) => ip.clone(),
            _ => "No active IPv4".into(),
        };
        lines.push(Line::from(vec![
            Span::styled(iface_lbl.clone(), Style::default().fg(pal.net)),
            Span::styled(
                truncate_str(&route, w.saturating_sub(iface_lbl.width())),
                Style::default().fg(pal.text),
            ),
        ]));

        let mut wifi_row: Vec<Span<'static>> = Vec::new();
        if let Some(wifi) = ctx.hw.wifi.value() {
            if wifi.associated {
                wifi_row.push(Span::styled("WiFi ", Style::default().fg(pal.muted)));
                wifi_row.extend(wifi_signal_bars(wifi.rssi_dbm, &pal));
                if let Some(r) = wifi.rssi_dbm {
                    wifi_row.push(Span::styled(format!(" {r}dBm"), Style::default().fg(pal.text)));
                }
                if let Some(tx) = wifi.tx_rate_mbps {
                    wifi_row.push(Span::styled(format!(" {tx:.0}M"), Style::default().fg(pal.accent)));
                }
            }
        }
        if let (Some(tcp), Some(udp)) = (n.tcp_sockets, n.udp_sockets) {
            if !wifi_row.is_empty() {
                wifi_row.push(Span::styled(" · ", Style::default().fg(pal.border)));
            }
            wifi_row.push(Span::styled(
                format!("TCP {tcp} UDP {udp}"),
                Style::default().fg(pal.muted),
            ));
        }
        if !wifi_row.is_empty() {
            lines.push(Line::from(wifi_row));
        }
    }

    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("Status: {}", format_reading_state(&ctx.core.disks)),
            Style::default().fg(pal.muted),
        )));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_hud_peripherals_drawer(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let left_title = Line::from(Span::styled(
        " Peripherals & Health ",
        Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
    ));
    let block = card_block(area, left_title, None, pal.border);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let w = inner.width as usize;
    let max_rows = inner.height as usize;
    let mut lines = Vec::new();

    if let Some(bt) = ctx.hw.bluetooth.value() {
        for d in bt.devices.iter().take(2) {
            if lines.len() + 1 >= max_rows {
                break;
            }
            let summary = d.format_battery_summary();
            if let Some(pct) = d.battery_pct {
                let lbl = format!("BT   {} ", pad_to_cols(&d.name, 15));
                let tail = format!(" {pct:>3}%");
                let bar_w = w.saturating_sub(lbl.width() + tail.width()).min(14);
                let col = if pct <= 15 {
                    pal.crit
                } else if pct <= 30 {
                    pal.warn
                } else {
                    pal.ok
                };
                let mut spans = vec![Span::styled(lbl, Style::default().fg(pal.text))];
                if bar_w >= 2 {
                    spans.extend(single_bar_spans(pct as f64 / 100.0, bar_w, col, pal.track));
                }
                spans.push(Span::styled(tail, Style::default().fg(col)));
                lines.push(Line::from(spans));
            } else {
                let name = truncate_str(&d.name, 15);
                lines.push(Line::from(vec![
                    Span::styled("BT   ", Style::default().fg(pal.muted)),
                    Span::styled(
                        truncate_str(&format!("{name}  {summary}"), w.saturating_sub(5)),
                        Style::default().fg(pal.accent),
                    ),
                ]));
            }
        }
    }

    if lines.len() < max_rows {
        lines.push(smart_summary_line(ctx, w, &pal));
    }
    if lines.len() < max_rows {
        lines.push(Line::from(Span::styled(
            truncate_str("Procs · p: Top Procs here · 6: full (0% idle CPU)", w),
            Style::default().fg(pal.muted),
        )));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_hud_top_procs_drawer(frame: &mut Frame, area: Rect, ctx: &RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let left_title = Line::from(vec![
        Span::styled(
            " Top Processes ",
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
        ),
        reading_badge_span(ctx.procs, &pal),
    ]);
    let right_title = Some(Line::from(Span::styled(
        " p:hide · 6:full ",
        Style::default().fg(pal.muted),
    )));
    let block = card_block(area, left_title, right_title, pal.border);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let w = inner.width as usize;
    let max_rows = inner.height as usize;
    let mut lines = Vec::new();

    match ctx.procs.value() {
        Some(snap) => {
            let mut list: Vec<_> = snap.processes.iter().collect();
            list.sort_by(|a, b| {
                b.cpu_pct
                    .unwrap_or(-1.0)
                    .total_cmp(&a.cpu_pct.unwrap_or(-1.0))
                    .then_with(|| b.rss_bytes.cmp(&a.rss_bytes))
            });
            // Columns: PID (6) + " " + NAME (flex) + " " + CPU% (6) + " " + RSS (7)
            let name_w = w.saturating_sub(22).clamp(6, 22);
            for p in list.into_iter().take(max_rows) {
                let cpu_s = p
                    .cpu_pct
                    .map(|c| format!("{c:>5.1}%"))
                    .unwrap_or_else(|| "   --%".into());
                let cpu_col = p
                    .cpu_pct
                    .map(|c| pct_color_pal(c, &pal))
                    .unwrap_or(pal.muted);
                let rss_s = format!("{:>7}", format_bytes_compact(p.rss_bytes));
                lines.push(Line::from(vec![
                    Span::styled(format!("{:>6} ", p.pid), Style::default().fg(pal.muted)),
                    Span::styled(
                        format!("{} ", pad_to_cols(&p.name, name_w)),
                        Style::default().fg(pal.text),
                    ),
                    Span::styled(cpu_s, Style::default().fg(cpu_col)),
                    Span::styled(format!(" {rss_s}"), Style::default().fg(pal.muted)),
                ]));
            }
            if lines.is_empty() {
                lines.push(Line::from(Span::styled(
                    "No processes captured",
                    Style::default().fg(pal.muted),
                )));
            }
        }
        None => {
            lines.push(Line::from(Span::styled(
                format!(
                    "Scanning processes ({}) — press p to hide",
                    format_reading_state(ctx.procs)
                ),
                Style::default().fg(pal.muted),
            )));
        }
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

// ============================================================================
// [2] CPU & Memory Detail
// ============================================================================

fn render_cpu_mem(frame: &mut Frame, area: Rect, ctx: &mut RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let mut lines = Vec::new();
    lines.push(Line::from(Span::styled(
        "CPU Detail",
        Style::default().fg(pal.cpu).add_modifier(Modifier::BOLD),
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
                lines.push(Line::from(Span::styled(
                    format!("Perf Levels: {lvls}"),
                    Style::default().fg(pal.muted),
                )));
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
            let agg_w = (area.width as usize).saturating_sub(6).clamp(16, 60);
            lines.push(Line::from(segmented_bar_spans(
                &[
                    (c.user_pct, pal.cpu),
                    ((c.system_pct + c.nice_pct).max(0.0), pal.cpu_sys),
                ],
                100.0,
                agg_w,
                pal.track,
            )));
            lines.push(Line::from(""));
            let bar_w = (area.width as usize).saturating_sub(36).min(40);
            for core in &c.cores {
                let mut row = vec![Span::styled(
                    format!("Core {:>2} ", core.core_index),
                    Style::default().fg(pal.muted),
                )];
                if bar_w >= 4 {
                    row.push(Span::styled(
                        pct_bar(core.total_pct, bar_w),
                        Style::default().fg(pct_color_pal(core.total_pct, &pal)),
                    ));
                }
                row.push(Span::raw(format!(
                    " {:5.1}% (u:{:4.1} s:{:4.1})",
                    core.total_pct, core.user_pct, core.system_pct
                )));
                lines.push(Line::from(row));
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
        Style::default().fg(pal.mem).add_modifier(Modifier::BOLD),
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
            let bar_w = (area.width as usize).saturating_sub(6).clamp(16, 60);
            lines.push(Line::from(segmented_bar_spans(
                &[
                    (m.app_bytes as f64, pal.mem),
                    (m.wired_bytes as f64, pal.mem_wired),
                    (m.compressed_bytes as f64, pal.mem_comp),
                    (m.cached_files_bytes as f64, pal.mem_cached),
                ],
                m.total_bytes.max(1) as f64,
                bar_w,
                pal.track,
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
    let block = card_block(
        area,
        Line::from(Span::styled(
            " CPU & Memory ",
            Style::default().fg(pal.cpu).add_modifier(Modifier::BOLD),
        )),
        None,
        pal.border,
    );
    let p = Paragraph::new(lines).block(block).scroll((scroll, 0));
    frame.render_widget(p, area);
}

// ============================================================================
// [3] Disks Detail
// ============================================================================

fn render_disks(frame: &mut Frame, area: Rect, ctx: &mut RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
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
                Style::default().fg(pal.disk).add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::from(Span::styled(
                format!(
                    "{:<16} {:<6} {:>12} {:>12} {:>8} {:>8} {:>11} {:>11}",
                    "Device", "Type", "Read/s", "Write/s", "R IOPS", "W IOPS", "Total R", "Total W"
                ),
                Style::default().fg(pal.muted),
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
                Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::from(Span::styled(
                format!(
                    "{:<22} {:<8} {:>11} {:>11} {:>11} {:>7}",
                    "Mount", "FS", "Used", "Avail", "Total", "Use%"
                ),
                Style::default().fg(pal.muted),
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
        Style::default().fg(pal.ok).add_modifier(Modifier::BOLD),
    )));
    if ctx.smart_in_flight {
        lines.push(Line::from(Span::styled(
            "Querying NVMe SMART health logs...",
            Style::default().fg(pal.warn),
        )));
    }
    match ctx.smart {
        None => {
            if !ctx.smart_in_flight {
                lines.push(Line::from(Span::styled(
                    "Not queried yet (press 's' to run non-root NVMe SMART check)",
                    Style::default().fg(pal.muted),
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
    let block = card_block(
        area,
        Line::from(Span::styled(
            " Disks & Volumes ",
            Style::default().fg(pal.disk).add_modifier(Modifier::BOLD),
        )),
        None,
        pal.border,
    );
    let p = Paragraph::new(lines).block(block).scroll((scroll, 0));
    frame.render_widget(p, area);
}

// ============================================================================
// [4] Network Detail
// ============================================================================

fn render_network(frame: &mut Frame, area: Rect, ctx: &mut RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let mut lines = Vec::new();

    lines.push(Line::from(Span::styled(
        "Wi-Fi Link (CoreWLAN · link rate in Mbps, never requests Location permission)",
        Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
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
            let mut row1 = vec![Span::raw(format!("{}  ", w.interface_name))];
            row1.extend(wifi_signal_bars(w.rssi_dbm, &pal));
            row1.push(Span::raw(format!(
                "  SSID:{ssid}  Link:{rate} ({phy})  {ch} / {band} / {width}"
            )));
            lines.push(Line::from(row1));
            lines.push(Line::from(Span::styled(
                format!("Signal RSSI:{rssi}   Noise:{noise}   SNR:{snr}"),
                Style::default().fg(pal.muted),
            )));
        }
        Some(w) => {
            let state = if w.power_on {
                "not associated"
            } else {
                "powered off"
            };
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
            lines.push(Line::from(vec![
                Span::raw("Physical (en*) Total:  "),
                Span::styled(
                    format!("↓ {}   ", format_rate(n.physical_rx_bytes_per_sec)),
                    Style::default().fg(pal.net).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("↑ {}", format_rate(n.physical_tx_bytes_per_sec)),
                    Style::default().fg(pal.net_tx).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "   (tunnels/bridges listed separately)",
                    Style::default().fg(pal.muted),
                ),
            ]));
            let gw = n.default_gateway.as_deref().unwrap_or("--");
            let ip = n.primary_ipv4.as_deref().unwrap_or("--");
            let pif = n.primary_interface.as_deref().unwrap_or("--");
            let tcp = n.tcp_sockets.map(|v| v.to_string()).unwrap_or("--".into());
            let udp = n.udp_sockets.map(|v| v.to_string()).unwrap_or("--".into());
            lines.push(Line::from(Span::styled(
                format!("Route: Primary={pif} ({ip})   Gateway={gw}   Sockets: TCP {tcp} / UDP {udp}"),
                Style::default().fg(pal.muted),
            )));

            let chart_w = (area.width as usize).saturating_sub(6).min(76);
            if chart_w >= 16 {
                let (up_rows, lo_rows) = braille_mirror_lines(
                    &ctx.history.net_rx_bps,
                    &ctx.history.net_tx_bps,
                    chart_w,
                    2,
                    2,
                    None,
                );
                for row in up_rows {
                    lines.push(Line::from(Span::styled(row, Style::default().fg(pal.net))));
                }
                push_mirror_axis_dual(&mut lines, "RX", pal.net, "TX", pal.net_tx, chart_w, &pal);
                for row in lo_rows {
                    lines.push(Line::from(Span::styled(row, Style::default().fg(pal.net_tx))));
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
            lines.push(Line::from(Span::styled(
                format!(
                    "{:<10} {:<8} {:<5} {:<15} {:>11} {:>11} {:>11} {:>11}",
                    "Interface", "Kind", "State", "IPv4", "RX/s", "TX/s", "Total RX", "Total TX"
                ),
                Style::default().fg(pal.muted),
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
    let block = card_block(
        area,
        Line::from(Span::styled(
            " Network Interfaces ",
            Style::default().fg(pal.net).add_modifier(Modifier::BOLD),
        )),
        None,
        pal.border,
    );
    let p = Paragraph::new(lines).block(block).scroll((scroll, 0));
    frame.render_widget(p, area);
}

// ============================================================================
// [5] Hardware & Capabilities Detail
// ============================================================================

fn render_hardware(frame: &mut Frame, area: Rect, ctx: &mut RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let mut lines = Vec::new();

    // 1. GPU section (IOAccelerator)
    lines.push(Line::from(Span::styled(
        "GPU Devices (IOAccelerator)",
        Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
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
            Style::default().fg(pal.disk).add_modifier(Modifier::BOLD),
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
        Style::default().fg(pal.power).add_modifier(Modifier::BOLD),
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
            .fg(pal.thermal)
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
                    Style::default().fg(pal.disk).add_modifier(Modifier::BOLD),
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
                    let t_col = temp_color(t.value, ctx.ui.temp_warn_c, &pal);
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
                            Style::default().fg(pal.crit).add_modifier(Modifier::BOLD),
                        )));
                    } else {
                        lines.push(Line::from(Span::styled(
                            row_str,
                            Style::default().fg(t_col),
                        )));
                    }
                }
            }

            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "Backend Capabilities",
                Style::default().fg(pal.ok).add_modifier(Modifier::BOLD),
            )));
            for cap in &h.capabilities {
                let color = match cap.status {
                    CapabilityStatus::Available => pal.ok,
                    CapabilityStatus::Degraded => pal.warn,
                    CapabilityStatus::Unavailable => pal.muted,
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

    // 5. Wireless / Bluetooth Peripherals (independent of SMC/IOHID hardware state)
    if let Some(bt) = ctx.hw.bluetooth.value() {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Wireless / Bluetooth Peripherals (HID + AirPods/Audio, zero-sudo)",
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
        )));
        if bt.devices.is_empty() {
            lines.push(Line::from("  No battery-reporting wireless peripherals connected"));
        } else {
            for d in &bt.devices {
                let tr = d.transport.as_deref().unwrap_or("Bluetooth");
                lines.push(Line::from(format!(
                    "  {} {:<20} [{}]",
                    pad_to_cols(&d.name, 28),
                    d.format_battery_summary(),
                    tr
                )));
            }
        }
    }

    let inner_h = area.height.saturating_sub(2) as usize;
    let scroll = ctx.ui.clamp_scroll(lines.len(), inner_h);
    let block = card_block(
        area,
        Line::from(Span::styled(
            " Hardware Telemetry & Capabilities ",
            Style::default()
                .fg(pal.thermal)
                .add_modifier(Modifier::BOLD),
        )),
        None,
        pal.border,
    );
    let p = Paragraph::new(lines).block(block).scroll((scroll, 0));
    frame.render_widget(p, area);
}

// ============================================================================
// [6] Processes (On-demand scan active only on this tab; responsive columns)
// ============================================================================

fn render_processes(frame: &mut Frame, area: Rect, ctx: &mut RenderContext<'_>) {
    let pal = ctx.ui.theme.palette();
    let mode_lbl = if ctx.ui.proc_tree { "tree" } else { "flat" };
    let block = card_block(
        area,
        Line::from(Span::styled(
            format!(
                " Processes (on-demand · {} · sort: {}) ",
                mode_lbl,
                ctx.ui.proc_sort.label()
            ),
            Style::default().fg(pal.accent).add_modifier(Modifier::BOLD),
        )),
        None,
        pal.border,
    );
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
        ))
        .style(Style::default().fg(pal.muted));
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
        let current_idx = ctx.ui.proc_selected_key.and_then(|key| {
            ordered
                .iter()
                .position(|(_, p)| (p.pid, p.start_time_sec, p.start_time_usec) == key)
        });

        let resolved_idx = if select_first {
            Some(0)
        } else if let Some(idx) = current_idx {
            let next = (idx as isize + nav_delta as isize)
                .clamp(0, (ordered.len() - 1) as isize) as usize;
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
                if selected_idx == Some(idx) {
                    row.style(sel_style)
                } else {
                    row
                }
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
                if selected_idx == Some(idx) {
                    row.style(sel_style)
                } else {
                    row
                }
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
                if selected_idx == Some(idx) {
                    row.style(sel_style)
                } else {
                    row
                }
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

/// Truncates and right-pads a string to an exact terminal display width (safe for wide CJK glyphs).
fn pad_to_cols(s: &str, target_cols: usize) -> String {
    let mut out = truncate_str(s, target_cols);
    let w = out.width();
    if w < target_cols {
        out.push_str(&" ".repeat(target_cols - w));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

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

    #[test]
    fn render_cockpit_hud_and_compact_across_sizes_and_themes() {
        let core = CoreDomainSnapshot::warming_up();
        let hw = HardwareDomainSnapshot::warming_up();
        let procs = Reading::WarmingUp;
        let history = HistorySeries::new();

        for layout in [LayoutMode::Cockpit, LayoutMode::Clean, LayoutMode::Hud] {
            for theme in [
                ThemePreset::Macos,
                ThemePreset::Nord,
                ThemePreset::Amber,
                ThemePreset::Tokyo,
                ThemePreset::Mono,
            ] {
                for (w, h) in [(120u16, 36u16), (100, 24), (80, 24), (24, 8)] {
                    let mut cfg = AppConfig::default();
                    cfg.layout = layout;
                    cfg.theme = theme;
                    let mut ui = UiState::from_config(&cfg);
                    let backend = TestBackend::new(w, h);
                    let mut terminal = Terminal::new(backend).unwrap();
                    let mut ctx = RenderContext {
                        host_arch: "arm64",
                        os_version: "macOS 27.2.1",
                        interval_ms: 1000,
                        core: &core,
                        hw: &hw,
                        procs: &procs,
                        smart: None,
                        smart_in_flight: false,
                        history: &history,
                        ui: &mut ui,
                    };
                    terminal.draw(|f| render_app(f, &mut ctx)).unwrap();
                    let buf = terminal.backend().buffer();
                    let mut all_text = String::new();
                    for y in 0..h {
                        for x in 0..w {
                            all_text.push_str(buf[(x, y)].symbol());
                        }
                    }
                    assert!(all_text.contains("istat"), "header missing on {w}x{h}");
                    if w >= 80 && h >= 24 {
                        // Top bar must never drop LIVE status, and footer must never clip ?:Help or q:Quit
                        let top_row: String = (0..w).map(|x| buf[(x, 0)].symbol()).collect();
                        let bot_row: String = (0..w).map(|x| buf[(x, h - 1)].symbol()).collect();
                        assert!(
                            top_row.contains("LIVE"),
                            "top bar lost LIVE on {w}x{h} ({layout:?}): {top_row:?}"
                        );
                        assert!(
                            bot_row.contains("?:Help") && bot_row.contains("q:Quit"),
                            "footer clipped help/quit on {w}x{h} ({layout:?}): {bot_row:?}"
                        );
                    }
                    if w >= 100 && h >= 24 {
                        match layout {
                            LayoutMode::Cockpit | LayoutMode::Clean => {
                                assert!(all_text.contains("Thermal & Fans"));
                                assert!(all_text.contains("Disk I/O"));
                            }
                            LayoutMode::Hud => {
                                assert!(all_text.contains("Network Oscilloscope"));
                                assert!(all_text.contains("Hardware & Thermal"));
                            }
                        }
                    }
                }
            }
        }

        // Verify HUD on-demand Top Processes drawer renders cleanly when toggled on
        let mut cfg = AppConfig::default();
        cfg.layout = LayoutMode::Hud;
        let mut ui = UiState::from_config(&cfg);
        ui.hud_show_procs = true;
        let mut terminal = Terminal::new(TestBackend::new(104, 30)).unwrap();
        let mut ctx = RenderContext {
            host_arch: "arm64",
            os_version: "macOS 27.2.1",
            interval_ms: 1000,
            core: &core,
            hw: &hw,
            procs: &procs,
            smart: None,
            smart_in_flight: false,
            history: &history,
            ui: &mut ui,
        };
        terminal.draw(|f| render_app(f, &mut ctx)).unwrap();
        let buf = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..30 {
            for x in 0..104 {
                text.push_str(buf[(x, y)].symbol());
            }
        }
        assert!(text.contains("Top Processes"));
        assert!(text.contains("p:hide"));
    }

    #[test]
    fn help_overlay_fits_cleanly_without_clipping() {
        let core = CoreDomainSnapshot::warming_up();
        let hw = HardwareDomainSnapshot::warming_up();
        let procs = Reading::WarmingUp;
        let history = HistorySeries::new();
        let mut ui = UiState::from_config(&AppConfig::default());
        ui.show_help = true;
        let backend = TestBackend::new(100, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut ctx = RenderContext {
            host_arch: "arm64",
            os_version: "macOS 27.2.1 (26C123)",
            interval_ms: 1000,
            core: &core,
            hw: &hw,
            procs: &procs,
            smart: None,
            smart_in_flight: false,
            history: &history,
            ui: &mut ui,
        };
        terminal.draw(|f| render_app(f, &mut ctx)).unwrap();
        let buf = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..24 {
            for x in 0..100 {
                text.push_str(buf[(x, y)].symbol());
            }
            text.push('\n');
        }
        assert!(text.contains("Themes: macos · nord · amber · tokyo · mono"));
        assert!(text.contains("Cycle layout"));
        assert!(text.contains("Toggle on-demand Top Processes"));
    }

    #[test]
    fn pad_to_cols_handles_wide_cjk_exact_width() {
        let padded = pad_to_cols("磁盘", 6);
        assert_eq!(padded.width(), 6);
        let truncated = pad_to_cols("中文测试卷", 5);
        assert_eq!(truncated.width(), 5);
    }
}
