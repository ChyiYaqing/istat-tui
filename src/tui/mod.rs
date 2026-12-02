pub mod layout;
pub mod widgets;

use crate::collect::process::send_signal_verified;
use crate::config::{AppConfig, LayoutMode, step_interval_faster, step_interval_slower};
use crate::model::{CoreDomainSnapshot, HardwareDomainSnapshot, ProcessSnapshot, Reading};
use crate::sampler::{HistorySeries, SamplerEngine};
use crate::tui::layout::{PendingKill, ProcessSort, RenderContext, Tab, UiState, render_app};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use serde::Serialize;
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

struct FrozenFrame {
    core: Arc<CoreDomainSnapshot>,
    hw: Arc<HardwareDomainSnapshot>,
    procs: Arc<Reading<ProcessSnapshot>>,
    history: HistorySeries,
}

pub fn run_tui(config: AppConfig) -> io::Result<()> {
    let interval = Duration::from_millis(config.interval_ms.clamp(250, 10_000));
    let mut engine = SamplerEngine::start(interval);
    let mut ui = UiState::from_config(&config);

    let mut terminal = ratatui::init();
    let result = run_loop(&mut terminal, &mut engine, &mut ui);
    ratatui::restore();
    engine.stop();
    result
}

fn run_loop(
    terminal: &mut ratatui::DefaultTerminal,
    engine: &mut SamplerEngine,
    ui: &mut UiState,
) -> io::Result<()> {
    let mut last_gen = u64::MAX;
    let mut last_smart_gen = engine.smart_generation();
    let mut dirty = true;
    let mut frozen: Option<FrozenFrame> = None;

    loop {
        if ui.expire_status_if_needed() {
            dirty = true;
        }

        let curr_gen = engine.generation();
        let curr_smart_gen = engine.smart_generation();
        let smart_updated = curr_smart_gen != last_smart_gen;
        let should_draw = if ui.paused {
            dirty || smart_updated
        } else {
            dirty || curr_gen != last_gen || smart_updated
        };

        if should_draw {
            let (core, hw, procs, history) = if ui.paused {
                let f = frozen.get_or_insert_with(|| FrozenFrame {
                    core: engine.core_snapshot(),
                    hw: engine.hardware_snapshot(),
                    procs: engine.process_snapshot(),
                    history: engine.history_clone(),
                });
                (
                    Arc::clone(&f.core),
                    Arc::clone(&f.hw),
                    Arc::clone(&f.procs),
                    f.history.clone(),
                )
            } else {
                frozen = None;
                (
                    engine.core_snapshot(),
                    engine.hardware_snapshot(),
                    engine.process_snapshot(),
                    engine.history_clone(),
                )
            };

            let smart = engine.smart_snapshot();
            let smart_in_flight = engine.smart_in_flight();

            let mut ctx = RenderContext {
                host_arch: &engine.host_arch,
                os_version: &engine.os_version,
                interval_ms: engine.interval.as_millis() as u64,
                core: &core,
                hw: &hw,
                procs: &procs,
                smart: smart.as_deref(),
                smart_in_flight,
                history: &history,
                ui,
            };
            terminal.draw(|frame| render_app(frame, &mut ctx))?;
            if !ui.paused {
                last_gen = curr_gen;
            }
            last_smart_gen = curr_smart_gen;
            dirty = false;
        }

        // Blocking poll with timeout prevents busy-spinning while staying responsive to input
        if event::poll(Duration::from_millis(120))? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    if handle_key(key.code, key.modifiers, ui, engine) {
                        return Ok(());
                    }
                    if !ui.paused {
                        frozen = None;
                    }
                    dirty = true;
                }
                Event::Resize(_, _) => {
                    ui.kill_prompt_visible = false;
                    dirty = true;
                }
                _ => {}
            }
        }
    }
}

fn needs_process_scanner(ui: &UiState) -> bool {
    ui.tab == Tab::Processes
        || (ui.tab == Tab::Overview && ui.layout == LayoutMode::Hud && ui.hud_show_procs)
}

/// Returns `true` when the user requested quit.
fn handle_key(
    code: KeyCode,
    modifiers: KeyModifiers,
    ui: &mut UiState,
    engine: &mut SamplerEngine,
) -> bool {
    if modifiers.contains(KeyModifiers::CONTROL) && code == KeyCode::Char('c') {
        return true;
    }

    if let Some(pk) = ui.pending_kill.clone() {
        match code {
            KeyCode::Char('y') | KeyCode::Char('Y') if ui.kill_prompt_visible => {
                ui.pending_kill = None;
                ui.kill_prompt_visible = false;
                let sig_name = if pk.signal == libc::SIGKILL { "SIGKILL" } else { "SIGTERM" };
                match send_signal_verified(pk.pid, pk.start_time_sec, pk.start_time_usec, pk.signal)
                {
                    Ok(()) => ui.set_status(format!(
                        "Sent {sig_name} to PID {} ({})",
                        pk.pid, pk.name
                    )),
                    Err(e) => ui.set_status(format!("Signal failed: {e}")),
                }
            }
            _ => {
                ui.pending_kill = None;
                ui.kill_prompt_visible = false;
                ui.set_status("Cancelled process signal".into());
            }
        }
        return false;
    }

    if ui.show_help {
        match code {
            KeyCode::Char('?') | KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => {
                ui.show_help = false;
            }
            _ => {}
        }
        return false;
    }

    if ui.filter_mode {
        match code {
            KeyCode::Esc => {
                ui.proc_filter.clear();
                ui.filter_mode = false;
                ui.scroll = 0;
            }
            KeyCode::Enter => {
                ui.filter_mode = false;
                ui.scroll = 0;
            }
            KeyCode::Backspace => {
                ui.proc_filter.pop();
                ui.scroll = 0;
            }
            KeyCode::Char(ch) => {
                ui.proc_filter.push(ch);
                ui.scroll = 0;
            }
            _ => {}
        }
        return false;
    }

    let prev_tab = ui.tab;
    let prev_proc_needed = needs_process_scanner(ui);
    match code {
        KeyCode::Char('q') => return true,
        KeyCode::Char('?') => ui.show_help = true,
        KeyCode::Char(' ') => {
            ui.paused = !ui.paused;
            ui.set_status(if ui.paused {
                "Display paused (Space to resume)".into()
            } else {
                "Display resumed".into()
            });
        }
        KeyCode::Char('u') => {
            ui.temp_unit = ui.temp_unit.toggle();
            ui.set_status(format!("Temperature unit: {}", ui.temp_unit.symbol()));
        }
        KeyCode::Char('t') => {
            ui.theme = ui.theme.next();
            ui.set_status(format!("Theme: {}", ui.theme.as_str()));
        }
        KeyCode::Char('l') => {
            ui.layout = ui.layout.toggle();
            ui.set_status(format!("Overview layout: {}", ui.layout.label()));
        }
        KeyCode::Char('p') if ui.tab == Tab::Overview && ui.layout == LayoutMode::Hud => {
            ui.hud_show_procs = !ui.hud_show_procs;
            ui.set_status(if ui.hud_show_procs {
                "HUD drawer: live Top Processes (p to hide)".into()
            } else {
                "HUD drawer: Peripherals & Health (0% idle proc CPU)".into()
            });
        }
        KeyCode::Char('+') | KeyCode::Char('=') => {
            let cur = engine.interval.as_millis() as u64;
            let next_ms = step_interval_faster(cur);
            engine.set_interval(Duration::from_millis(next_ms));
            ui.set_status(format!("Sampling interval: {next_ms}ms"));
        }
        KeyCode::Char('-') | KeyCode::Char('_') => {
            let cur = engine.interval.as_millis() as u64;
            let next_ms = step_interval_slower(cur);
            engine.set_interval(Duration::from_millis(next_ms));
            ui.set_status(format!("Sampling interval: {next_ms}ms"));
        }
        KeyCode::Char('W') => {
            let cfg = AppConfig {
                interval_ms: engine.interval.as_millis() as u64,
                temp_unit: ui.temp_unit,
                theme: ui.theme,
                layout: ui.layout,
                cpu_warn_pct: ui.cpu_warn_pct,
                mem_warn_pct: ui.mem_warn_pct,
                temp_warn_c: ui.temp_warn_c,
                hide_virtual_disks: ui.hide_virtual_disks,
                hide_inactive_interfaces: ui.hide_inactive_interfaces,
            };
            match cfg.save() {
                Ok(path) => ui.set_status(format!("Saved config to {}", path.display())),
                Err(e) => ui.set_status(format!("Save failed: {e}")),
            }
        }
        KeyCode::Char('1') => ui.tab = Tab::Overview,
        KeyCode::Char('2') => ui.tab = Tab::CpuMem,
        KeyCode::Char('3') => ui.tab = Tab::Disks,
        KeyCode::Char('4') => ui.tab = Tab::Network,
        KeyCode::Char('5') => ui.tab = Tab::Hardware,
        KeyCode::Char('6') => ui.tab = Tab::Processes,
        KeyCode::Tab => ui.tab = ui.tab.next(),
        KeyCode::BackTab => ui.tab = ui.tab.prev(),
        KeyCode::Down | KeyCode::Char('j') => {
            if ui.tab == Tab::Processes {
                ui.proc_nav_delta = ui.proc_nav_delta.saturating_add(1);
            } else {
                ui.scroll = ui.scroll.saturating_add(1).min(ui.max_scroll);
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if ui.tab == Tab::Processes {
                ui.proc_nav_delta = ui.proc_nav_delta.saturating_sub(1);
            } else {
                ui.scroll = ui.scroll.saturating_sub(1);
            }
        }
        KeyCode::PageDown => {
            if ui.tab == Tab::Processes {
                ui.proc_nav_delta = ui.proc_nav_delta.saturating_add(10);
            } else {
                ui.scroll = ui.scroll.saturating_add(10).min(ui.max_scroll);
            }
        }
        KeyCode::PageUp => {
            if ui.tab == Tab::Processes {
                ui.proc_nav_delta = ui.proc_nav_delta.saturating_sub(10);
            } else {
                ui.scroll = ui.scroll.saturating_sub(10);
            }
        }
        KeyCode::Home | KeyCode::Char('g') => {
            ui.scroll = 0;
            ui.proc_select_first = true;
            ui.proc_nav_delta = 0;
        }
        KeyCode::Char('c') if ui.tab == Tab::Processes => {
            ui.proc_sort = ProcessSort::Cpu;
            ui.scroll = 0;
        }
        KeyCode::Char('m') if ui.tab == Tab::Processes => {
            ui.proc_sort = ProcessSort::Memory;
            ui.scroll = 0;
        }
        KeyCode::Char('p') if ui.tab == Tab::Processes => {
            ui.proc_sort = ProcessSort::Pid;
            ui.scroll = 0;
        }
        KeyCode::Char('T') if ui.tab == Tab::Processes => {
            ui.proc_tree = !ui.proc_tree;
            ui.scroll = 0;
            ui.set_status(if ui.proc_tree {
                "Process view: Tree".into()
            } else {
                "Process view: Flat".into()
            });
        }
        KeyCode::Char('x') if ui.tab == Tab::Processes => {
            if let Some((pid, start_sec, start_usec, name)) = ui.proc_selected_info.clone() {
                ui.kill_prompt_visible = false;
                ui.pending_kill = Some(PendingKill {
                    pid,
                    start_time_sec: start_sec,
                    start_time_usec: start_usec,
                    name,
                    signal: libc::SIGTERM,
                });
            } else {
                ui.set_status("Select a process with j/k before signaling".into());
            }
        }
        KeyCode::Char('K') if ui.tab == Tab::Processes => {
            if let Some((pid, start_sec, start_usec, name)) = ui.proc_selected_info.clone() {
                ui.kill_prompt_visible = false;
                ui.pending_kill = Some(PendingKill {
                    pid,
                    start_time_sec: start_sec,
                    start_time_usec: start_usec,
                    name,
                    signal: libc::SIGKILL,
                });
            } else {
                ui.set_status("Select a process with j/k before signaling".into());
            }
        }
        KeyCode::Char('/') if ui.tab == Tab::Processes => {
            ui.filter_mode = true;
        }
        KeyCode::Char('s') if ui.tab == Tab::Disks => {
            engine.trigger_smart_refresh();
        }
        KeyCode::Char('v') if ui.tab == Tab::Disks => {
            ui.hide_virtual_disks = !ui.hide_virtual_disks;
            ui.scroll = 0;
            ui.set_status(if ui.hide_virtual_disks {
                "Disks: hiding virtual disk images".into()
            } else {
                "Disks: showing all block devices".into()
            });
        }
        KeyCode::Char('v') if ui.tab == Tab::Network => {
            ui.hide_inactive_interfaces = !ui.hide_inactive_interfaces;
            ui.scroll = 0;
            ui.set_status(if ui.hide_inactive_interfaces {
                "Network: hiding inactive interfaces".into()
            } else {
                "Network: showing all interfaces".into()
            });
        }
        _ => {}
    }

    if ui.tab != prev_tab {
        ui.scroll = 0;
        ui.max_scroll = 0;
        ui.proc_selected_key = None;
        ui.proc_selected_info = None;
        ui.proc_nav_delta = 0;
        ui.proc_select_first = false;
        ui.pending_kill = None;
        ui.kill_prompt_visible = false;
    }
    let curr_proc_needed = needs_process_scanner(ui);
    if curr_proc_needed != prev_proc_needed {
        engine.set_process_active(curr_proc_needed);
    }

    false
}

#[derive(Debug, Clone, Serialize)]
pub struct BenchReport {
    pub host_arch: String,
    pub os_version: String,
    pub interval_ms: u64,
    pub duration_secs: f64,
    pub frames_rendered: usize,
    pub avg_cpu_pct: f64,
    pub max_rss_mib: f64,
    pub frame_p50_us: u64,
    pub frame_p95_us: u64,
    pub frame_max_us: u64,
}

fn process_cpu_seconds_and_rss_bytes() -> io::Result<(f64, u64)> {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let user_s = usage.ru_utime.tv_sec as f64 + usage.ru_utime.tv_usec as f64 / 1_000_000.0;
    let sys_s = usage.ru_stime.tv_sec as f64 + usage.ru_stime.tv_usec as f64 / 1_000_000.0;
    // On macOS, ru_maxrss is reported in bytes (process lifetime peak RSS).
    let rss = usage.ru_maxrss.max(0) as u64;
    Ok((user_s + sys_s, rss))
}

/// Headless real-sampler + full-layout render benchmark (`--bench <seconds>`).
/// Measures steady-state process CPU % (after 1s warm-up) and Ratatui frame render latency.
pub fn run_bench(seconds: u64, interval: Duration, config: &AppConfig) -> io::Result<BenchReport> {
    let mut engine = SamplerEngine::start(interval);
    let mut ui = UiState::from_config(config);
    let backend = TestBackend::new(120, 36);
    let Ok(mut terminal) = Terminal::new(backend);

    // Warm up 1s so initial IOReport/SMC setup does not skew steady-state budget
    std::thread::sleep(Duration::from_secs(1));

    let (cpu_start, _) = process_cpu_seconds_and_rss_bytes()?;
    let wall_start = Instant::now();
    let deadline = wall_start + Duration::from_secs(seconds.max(1));

    let mut last_gen = u64::MAX;
    let mut frame_us: Vec<u64> = Vec::new();

    while Instant::now() < deadline {
        let curr_gen = engine.generation();
        if curr_gen != last_gen {
            let t0 = Instant::now();
            let core = engine.core_snapshot();
            let hw = engine.hardware_snapshot();
            let procs = engine.process_snapshot();
            let smart = engine.smart_snapshot();
            let smart_in_flight = engine.smart_in_flight();
            let history = engine.history_clone();

            let mut ctx = RenderContext {
                host_arch: &engine.host_arch,
                os_version: &engine.os_version,
                interval_ms: engine.interval.as_millis() as u64,
                core: &core,
                hw: &hw,
                procs: &procs,
                smart: smart.as_deref(),
                smart_in_flight,
                history: &history,
                ui: &mut ui,
            };
            let Ok(_) = terminal.draw(|frame| render_app(frame, &mut ctx));
            frame_us.push(t0.elapsed().as_micros() as u64);
            last_gen = curr_gen;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let wall_secs = wall_start.elapsed().as_secs_f64().max(0.001);
    let (cpu_end, max_rss) = process_cpu_seconds_and_rss_bytes()?;
    let avg_cpu_pct = ((cpu_end - cpu_start).max(0.0) / wall_secs) * 100.0;

    let host_arch = engine.host_arch.clone();
    let os_version = engine.os_version.clone();
    let interval_ms = engine.interval.as_millis() as u64;
    engine.stop();

    frame_us.sort_unstable();
    let p50 = percentile(&frame_us, 50);
    let p95 = percentile(&frame_us, 95);
    let max_u = frame_us.last().copied().unwrap_or(0);

    Ok(BenchReport {
        host_arch,
        os_version,
        interval_ms,
        duration_secs: wall_secs,
        frames_rendered: frame_us.len(),
        avg_cpu_pct,
        max_rss_mib: max_rss as f64 / (1024.0 * 1024.0),
        frame_p50_us: p50,
        frame_p95_us: p95,
        frame_max_us: max_u,
    })
}

fn percentile(sorted: &[u64], pct: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() - 1) * pct) / 100;
    sorted[idx]
}
