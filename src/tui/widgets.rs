use crate::config::ThemePalette;
use crate::model::{CoreUsage, Reading, RingBuffer, UnavailableReason};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

const BRAILLE_LEFT_BITS: [u8; 4] = [0x01, 0x02, 0x04, 0x40];
const BRAILLE_RIGHT_BITS: [u8; 4] = [0x08, 0x10, 0x20, 0x80];

pub fn format_bytes(bytes: u64) -> String {
    format_bytes_u128(bytes as u128)
}

pub fn format_bytes_u128(bytes: u128) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut val = bytes as f64;
    let mut idx = 0usize;
    while val >= 1024.0 && idx < UNITS.len() - 1 {
        val /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{bytes} B")
    } else if val >= 100.0 {
        format!("{val:.0} {}", UNITS[idx])
    } else {
        format!("{val:.1} {}", UNITS[idx])
    }
}

/// Compact bytes format for dense dashboard metadata rows (e.g. `3.8G`, `573M`, `16.0G`).
pub fn format_bytes_compact(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "K", "M", "G", "T", "P"];
    let mut val = bytes as f64;
    let mut idx = 0usize;
    while val >= 1024.0 && idx < UNITS.len() - 1 {
        val /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{bytes}B")
    } else if val >= 100.0 {
        format!("{val:.0}{}", UNITS[idx])
    } else {
        format!("{val:.1}{}", UNITS[idx])
    }
}

pub fn format_rate(bps: Option<f64>) -> String {
    match bps {
        None => "--".to_string(),
        Some(v) if !v.is_finite() => "--".to_string(),
        Some(v) => {
            const UNITS: [&str; 5] = ["B/s", "KiB/s", "MiB/s", "GiB/s", "TiB/s"];
            let mut val = v.max(0.0);
            let mut idx = 0usize;
            while val >= 1024.0 && idx < UNITS.len() - 1 {
                val /= 1024.0;
                idx += 1;
            }
            if idx == 0 {
                format!("{val:.0} B/s")
            } else if val >= 100.0 {
                format!("{val:.0} {}", UNITS[idx])
            } else {
                format!("{val:.1} {}", UNITS[idx])
            }
        }
    }
}

/// Compact throughput format for card headers and HUD menubar strip (e.g. `1.4M`, `110K`, `0B`).
pub fn format_rate_compact(bps: Option<f64>) -> String {
    match bps {
        None => "--".to_string(),
        Some(v) if !v.is_finite() => "--".to_string(),
        Some(v) => {
            const UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
            let mut val = v.max(0.0);
            let mut idx = 0usize;
            while val >= 1024.0 && idx < UNITS.len() - 1 {
                val /= 1024.0;
                idx += 1;
            }
            if idx == 0 {
                format!("{val:.0}B")
            } else if val >= 100.0 {
                format!("{val:.0}{}", UNITS[idx])
            } else {
                format!("{val:.1}{}", UNITS[idx])
            }
        }
    }
}

pub fn format_reading_state<T>(reading: &Reading<T>) -> &'static str {
    match reading {
        Reading::Valid(_) => "ok",
        Reading::WarmingUp => "warming up",
        Reading::Unavailable { reason } => match reason {
            UnavailableReason::HardwareMissing => "no hardware",
            UnavailableReason::PermissionDenied => "permission denied",
            UnavailableReason::Unsupported(_) => "unsupported",
            UnavailableReason::ReadFailed(_) => "read error",
        },
        Reading::Stale { .. } => "stale",
    }
}

pub fn reading_badge_span<T>(reading: &Reading<T>, pal: &ThemePalette) -> Span<'static> {
    match reading {
        Reading::Valid(_) => Span::styled("", Style::default()),
        Reading::WarmingUp => Span::styled(" [warming]", Style::default().fg(pal.warn)),
        Reading::Stale { .. } => Span::styled(" [stale]", Style::default().fg(pal.crit)),
        Reading::Unavailable { reason } => {
            let label = match reason {
                UnavailableReason::HardwareMissing => " [n/a]",
                UnavailableReason::PermissionDenied => " [perm]",
                UnavailableReason::Unsupported(_) => " [unsup]",
                UnavailableReason::ReadFailed(_) => " [err]",
            };
            Span::styled(label, Style::default().fg(pal.muted))
        }
    }
}

/// Renders a compact unicode sparkline preserving `None` samples as blank spaces (never fake zeros).
pub fn sparkline_string(
    series: &RingBuffer<Option<f64>>,
    width: usize,
    max_override: Option<f64>,
) -> String {
    const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    if width == 0 {
        return String::new();
    }
    let items: Vec<Option<f64>> = series.iter().copied().collect();
    let start = items.len().saturating_sub(width);
    let slice = &items[start..];

    let max_val = max_override
        .filter(|m| m.is_finite() && *m > 0.0)
        .unwrap_or_else(|| {
            slice
                .iter()
                .filter_map(|v| (*v).filter(|x| x.is_finite()))
                .fold(0.0_f64, f64::max)
                .max(1.0)
        });

    let mut out = String::with_capacity(width);
    for _ in 0..width.saturating_sub(slice.len()) {
        out.push(' ');
    }
    for item in slice {
        match item.filter(|v| v.is_finite()) {
            None => out.push(' '),
            Some(v) => {
                let ratio = (v.max(0.0) / max_val).clamp(0.0, 1.0);
                let idx = ((ratio * 7.0).round() as usize).min(7);
                out.push(BLOCKS[idx]);
            }
        }
    }
    out
}

/// Renders a solid-filled high-resolution Unicode Braille (2x4 dot matrix per cell) area chart.
/// Valid samples fill downward to the bottom baseline; `None` and non-finite (`NaN`/`±∞`) samples
/// remain blank `U+2800` gaps (never plotted as fake zeros).
pub fn braille_area_lines(
    series: &RingBuffer<Option<f64>>,
    width_cells: usize,
    height_rows: usize,
    max_override: Option<f64>,
) -> Vec<String> {
    if width_cells == 0 || height_rows == 0 {
        return Vec::new();
    }
    let x_dots = width_cells * 2;
    let items: Vec<Option<f64>> = series.iter().copied().collect();
    let start = items.len().saturating_sub(x_dots);
    let slice = &items[start..];

    let max_val = max_override
        .filter(|m| m.is_finite() && *m > 0.0)
        .unwrap_or_else(|| {
            slice
                .iter()
                .filter_map(|v| (*v).filter(|x| x.is_finite()))
                .fold(0.0_f64, f64::max)
                .max(1.0)
        });

    render_braille_fill(slice, width_cells, height_rows, max_val, false)
}

/// Renders a shared-scale dual symmetric Braille mirror oscilloscope:
/// `upper` fills upward from the center axis (RX / Disk Read), and `lower` fills downward from
/// the center axis (TX / Disk Write). Both channels share a single auto-scaled maximum so visual
/// proportions remain faithful.
pub fn braille_mirror_lines(
    upper: &RingBuffer<Option<f64>>,
    lower: &RingBuffer<Option<f64>>,
    width_cells: usize,
    upper_rows: usize,
    lower_rows: usize,
    max_override: Option<f64>,
) -> (Vec<String>, Vec<String>) {
    if width_cells == 0 || (upper_rows == 0 && lower_rows == 0) {
        return (Vec::new(), Vec::new());
    }
    let x_dots = width_cells * 2;
    let up_items: Vec<Option<f64>> = upper.iter().copied().collect();
    let lo_items: Vec<Option<f64>> = lower.iter().copied().collect();
    let up_slice = &up_items[up_items.len().saturating_sub(x_dots)..];
    let lo_slice = &lo_items[lo_items.len().saturating_sub(x_dots)..];

    let max_val = max_override
        .filter(|m| m.is_finite() && *m > 0.0)
        .unwrap_or_else(|| {
            let max_up = up_slice
                .iter()
                .filter_map(|v| (*v).filter(|x| x.is_finite()))
                .fold(0.0_f64, f64::max);
            let max_lo = lo_slice
                .iter()
                .filter_map(|v| (*v).filter(|x| x.is_finite()))
                .fold(0.0_f64, f64::max);
            max_up.max(max_lo).max(1.0)
        });

    let up_lines = if upper_rows > 0 {
        render_braille_fill(up_slice, width_cells, upper_rows, max_val, false)
    } else {
        Vec::new()
    };
    let lo_lines = if lower_rows > 0 {
        render_braille_fill(lo_slice, width_cells, lower_rows, max_val, true)
    } else {
        Vec::new()
    };
    (up_lines, lo_lines)
}

fn render_braille_fill(
    slice: &[Option<f64>],
    width_cells: usize,
    height_rows: usize,
    max_val: f64,
    from_top: bool,
) -> Vec<String> {
    let x_dots = width_cells * 2;
    let y_dots = height_rows * 4;
    let mut grid = vec![vec![0u8; width_cells]; height_rows];
    let x_pad = x_dots.saturating_sub(slice.len());

    for (idx, item) in slice.iter().enumerate() {
        let Some(v) = item.filter(|x| x.is_finite()) else {
            continue;
        };
        let x = x_pad + idx;
        let cell_x = x / 2;
        let sub_x = x % 2;
        let ratio = (v.max(0.0) / max_val).clamp(0.0, 1.0);
        let (y_start, y_end) = if from_top {
            let depth = (ratio * (y_dots - 1) as f64).round() as usize;
            (0usize, depth.min(y_dots - 1))
        } else {
            let y_top = (((1.0 - ratio) * (y_dots - 1) as f64).round() as usize).min(y_dots - 1);
            (y_top, y_dots - 1)
        };

        for yy in y_start..=y_end {
            let cell_y = yy / 4;
            let sub_y = yy % 4;
            let bit = if sub_x == 0 {
                BRAILLE_LEFT_BITS[sub_y]
            } else {
                BRAILLE_RIGHT_BITS[sub_y]
            };
            grid[cell_y][cell_x] |= bit;
        }
    }

    grid.into_iter()
        .map(|row| {
            row.into_iter()
                .map(|mask| char::from_u32(0x2800 + mask as u32).unwrap_or(' '))
                .collect()
        })
        .collect()
}

/// Renders a proportional multi-segment bar whose total character width is guaranteed to equal
/// `width` exactly. Each segment gets its own distinct shading glyph (`█`, `▓`, `▒`) + color,
/// with `░` for the remaining track, so segments stay visually distinct even in monochrome mode.
pub fn segmented_bar_spans(
    segments: &[(f64, Color)],
    total: f64,
    width: usize,
    track_color: Color,
) -> Vec<Span<'static>> {
    const GLYPHS: [char; 4] = ['█', '▓', '▒', '▒'];
    let styled: Vec<(f64, Color, char)> = segments
        .iter()
        .enumerate()
        .map(|(i, &(v, c))| (v, c, GLYPHS[i.min(GLYPHS.len() - 1)]))
        .collect();
    segmented_bar_styled(&styled, total, width, '░', track_color, false)
}

/// Hairline multi-segment bar (`━╸╍┈─`) for Style B (`Clean Instrument`) layout.
/// Guaranteed total character width == `width`.
pub fn thin_segmented_bar_spans(
    segments: &[(f64, Color)],
    total: f64,
    width: usize,
    track_color: Color,
) -> Vec<Span<'static>> {
    const GLYPHS: [char; 4] = ['━', '╍', '┈', '┈'];
    let styled: Vec<(f64, Color, char)> = segments
        .iter()
        .enumerate()
        .map(|(i, &(v, c))| (v, c, GLYPHS[i.min(GLYPHS.len() - 1)]))
        .collect();
    segmented_bar_styled(&styled, total, width, '─', track_color, true)
}

/// Convenience wrapper for a single-metric hairline gauge bar (`━╸───`) for Style B.
pub fn thin_single_bar_spans(
    ratio: f64,
    width: usize,
    fill_color: Color,
    track_color: Color,
) -> Vec<Span<'static>> {
    let clamped = if ratio.is_finite() {
        ratio.clamp(0.0, 1.0)
    } else {
        0.0
    };
    thin_segmented_bar_spans(&[(clamped, fill_color)], 1.0, width, track_color)
}

fn segmented_bar_styled(
    segments: &[(f64, Color, char)],
    total: f64,
    width: usize,
    track_char: char,
    track_color: Color,
    cap_first_with_half: bool,
) -> Vec<Span<'static>> {
    if width == 0 {
        return Vec::new();
    }
    let clean: Vec<(f64, Color, char)> = segments
        .iter()
        .map(|&(v, c, g)| (if v.is_finite() && v > 0.0 { v } else { 0.0 }, c, g))
        .collect();
    let sum: f64 = clean.iter().map(|(v, _, _)| *v).sum();
    let denom = if total.is_finite() && total > 0.0 {
        total.max(sum)
    } else if sum > 0.0 {
        sum
    } else {
        return vec![Span::styled(
            track_char.to_string().repeat(width),
            Style::default().fg(track_color),
        )];
    };

    let mut spans = Vec::with_capacity(clean.len() + 1);
    let mut cum_val = 0.0_f64;
    let mut prev_col = 0usize;

    for (idx, (val, color, glyph)) in clean.into_iter().enumerate() {
        if val <= 0.0 {
            continue;
        }
        cum_val += val;
        let next_col = (((cum_val / denom).clamp(0.0, 1.0)) * width as f64).round() as usize;
        let next_col = next_col.min(width);
        let seg_w = next_col.saturating_sub(prev_col);
        if seg_w > 0 {
            let text = if cap_first_with_half && idx == 0 && seg_w >= 2 && next_col < width {
                format!("{}╸", glyph.to_string().repeat(seg_w - 1))
            } else {
                glyph.to_string().repeat(seg_w)
            };
            spans.push(Span::styled(text, Style::default().fg(color)));
            prev_col = next_col;
        }
    }

    let rem = width.saturating_sub(prev_col);
    if rem > 0 {
        spans.push(Span::styled(
            track_char.to_string().repeat(rem),
            Style::default().fg(track_color),
        ));
    }
    spans
}

/// Convenience wrapper for a single-metric horizontal gauge bar (`ratio` in `0.0..=1.0`).
pub fn single_bar_spans(
    ratio: f64,
    width: usize,
    fill_color: Color,
    track_color: Color,
) -> Vec<Span<'static>> {
    let clamped = if ratio.is_finite() {
        ratio.clamp(0.0, 1.0)
    } else {
        0.0
    };
    segmented_bar_styled(&[(clamped, fill_color, '█')], 1.0, width, '░', track_color, false)
}

/// Current local wall-clock time formatted as `HH:MM` using thread-safe `localtime_r`.
pub fn local_time_hhmm() -> String {
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut tm).is_null() {
            return String::new();
        }
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
    }
}

/// Renders a 1-row logical core micro-bar array (`▁▂▃▄▅▆▇█`), aggregating into `max_cols`
/// buckets (using bucket peak) when the host has more cores than available columns.
pub fn core_micro_bars(
    cores: &[CoreUsage],
    max_cols: usize,
    pal: &ThemePalette,
) -> Vec<Span<'static>> {
    const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    if cores.is_empty() || max_cols == 0 {
        return Vec::new();
    }
    let cols = cores.len().min(max_cols);
    let mut spans = Vec::with_capacity(cols);
    for col in 0..cols {
        let start = (col * cores.len()) / cols;
        let end = (((col + 1) * cores.len()) / cols).max(start + 1).min(cores.len());
        let peak_opt = cores[start..end]
            .iter()
            .filter_map(|c| c.total_pct.is_finite().then_some(c.total_pct))
            .reduce(f64::max);
        let Some(raw_peak) = peak_opt else {
            spans.push(Span::raw(" "));
            continue;
        };
        let peak = raw_peak.clamp(0.0, 100.0);
        let idx = ((peak / 100.0) * 7.0).round() as usize;
        let ch = BLOCKS[idx.min(7)];
        let color = if peak >= 85.0 {
            pal.crit
        } else if peak >= 60.0 {
            pal.warn
        } else {
            pal.cpu
        };
        spans.push(Span::styled(ch.to_string(), Style::default().fg(color)));
    }
    spans
}

/// Thermal gradient coloring aligned with the user's configured warning threshold.
/// Returns `pal.muted` for non-finite values and scales intermediate bands proportionally when
/// `warn_c` is configured low (e.g. 40–55°C).
pub fn temp_color(celsius: f64, warn_c: u8, pal: &ThemePalette) -> Color {
    if !celsius.is_finite() {
        return pal.muted;
    }
    let warn = warn_c as f64;
    let elevated = (warn - 13.0).max(warn * 0.80);
    let warm = 50.0_f64.min(warn * 0.65);
    if celsius >= warn {
        pal.crit
    } else if celsius >= elevated {
        pal.thermal
    } else if celsius >= warm {
        pal.warn
    } else {
        pal.ok
    }
}

/// 4-bar Wi-Fi signal strength indicator (`▂▄▆█`) mapped from RSSI in dBm.
pub fn wifi_signal_bars(rssi_dbm: Option<i64>, pal: &ThemePalette) -> Vec<Span<'static>> {
    const GLYPHS: [&str; 4] = ["▂", "▄", "▆", "█"];
    let (lit, active_color) = match rssi_dbm {
        Some(r) if r >= -55 => (4, pal.ok),
        Some(r) if r >= -67 => (3, pal.ok),
        Some(r) if r >= -78 => (2, pal.warn),
        Some(r) if r >= -90 => (1, pal.crit),
        _ => (0, pal.track),
    };
    (0..4)
        .map(|i| {
            let color = if i < lit { active_color } else { pal.track };
            Span::styled(GLYPHS[i], Style::default().fg(color))
        })
        .collect()
}

pub fn pct_bar(pct: f64, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let clamped = pct.clamp(0.0, 100.0);
    let filled = ((clamped / 100.0) * width as f64).round() as usize;
    let empty = width.saturating_sub(filled);
    format!("{}{}", "█".repeat(filled), "░".repeat(empty))
}

pub fn pct_color_pal(pct: f64, pal: &ThemePalette) -> Color {
    if !pct.is_finite() {
        return pal.muted;
    }
    if pct >= 85.0 {
        pal.crit
    } else if pct >= 60.0 {
        pal.warn
    } else {
        pal.ok
    }
}

pub fn kv_line(label: &str, value: String, value_color: Color, label_color: Color) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{label:<14}"), Style::default().fg(label_color)),
        Span::styled(value, Style::default().fg(value_color)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ThemePreset;

    #[test]
    fn braille_area_and_mirror_respect_dimensions_and_none_gaps() {
        let mut buf = RingBuffer::new(10);
        buf.push(Some(0.0));
        buf.push(Some(100.0));
        buf.push(None);
        buf.push(Some(50.0));

        let rows = braille_area_lines(&buf, 4, 2, Some(100.0));
        assert_eq!(rows.len(), 2);
        for row in &rows {
            assert_eq!(row.chars().count(), 4);
        }
        // First 4 x-pixels (cells 0 and 1) are padded empty -> blank braille U+2800
        assert_eq!(rows[0].chars().next(), Some('\u{2800}'));
        assert_eq!(rows[1].chars().next(), Some('\u{2800}'));
        // Area fill at 100% must light up both top and bottom cells of x=5 (cell 2 right half)
        let c2_top = rows[0].chars().nth(2).unwrap() as u32 - 0x2800;
        let c2_bot = rows[1].chars().nth(2).unwrap() as u32 - 0x2800;
        assert_ne!(c2_top & 0x08, 0, "top-right dot should be set at 100%");
        assert_ne!(c2_bot & 0x80, 0, "bottom-right dot should be filled at 100%");
        // x=6 (cell 3 left half) is None -> left column bits must remain 0
        let c3_bot = rows[1].chars().nth(3).unwrap() as u32 - 0x2800;
        assert_eq!(c3_bot & 0x47, 0, "None gap must not plot dots");

        // Non-finite samples (NaN / +inf) must be ignored as gaps without plotting dots or poisoning scale
        let mut bad = RingBuffer::new(4);
        bad.push(Some(f64::NAN));
        bad.push(Some(f64::INFINITY));
        bad.push(Some(f64::NEG_INFINITY));
        bad.push(None);
        let blank_rows = braille_area_lines(&bad, 2, 2, None);
        assert!(blank_rows
            .iter()
            .all(|r| r.chars().all(|c| c == '\u{2800}')));

        // Shared-scale mirror oscilloscope: upper=100, lower=50
        let mut up = RingBuffer::new(4);
        let mut lo = RingBuffer::new(4);
        up.push(Some(100.0));
        lo.push(Some(50.0));
        let (up_rows, lo_rows) = braille_mirror_lines(&up, &lo, 2, 1, 1, None);
        assert_eq!(up_rows.len(), 1);
        assert_eq!(lo_rows.len(), 1);
        // Upper fills from bottom to top -> right-most cell right column has top dot (0x08) and bottom dot (0x80)
        let up_last = up_rows[0].chars().last().unwrap() as u32 - 0x2800;
        assert_eq!(up_last & 0xB8, 0xB8);
        // Lower fills downward from top -> right-most cell right column starts at top dot (0x08), does not reach 0x80 at 50%
        let lo_last = lo_rows[0].chars().last().unwrap() as u32 - 0x2800;
        assert_ne!(lo_last & 0x08, 0);
        assert_eq!(lo_last & 0x80, 0);
    }

    #[test]
    fn segmented_bar_exact_width_and_invariants() {
        let pal = ThemePreset::Macos.palette();
        let spans = segmented_bar_spans(
            &[
                (15.6, pal.cpu),
                (8.5, pal.cpu_sys),
                (f64::NAN, pal.warn),
                (-3.0, pal.crit),
            ],
            100.0,
            40,
            pal.track,
        );
        let total_chars: usize = spans.iter().map(|s| s.content.chars().count()).sum();
        assert_eq!(total_chars, 40);

        // Overflow sum > total must still clamp cleanly to exact width
        let over = segmented_bar_spans(&[(80.0, pal.cpu), (60.0, pal.cpu_sys)], 100.0, 20, pal.track);
        let over_chars: usize = over.iter().map(|s| s.content.chars().count()).sum();
        assert_eq!(over_chars, 20);
        // Distinct shading glyphs for primary (`█`) vs secondary (`▓`) segments
        assert!(over[0].content.contains('█'));
        assert!(over[1].content.contains('▓'));

        // Thin hairline bar for Style B (`Clean Instrument`) must preserve exact width
        let thin = thin_segmented_bar_spans(
            &[(30.0, pal.cpu), (15.0, pal.cpu_sys), (10.0, pal.mem_comp)],
            100.0,
            30,
            pal.track,
        );
        let thin_chars: usize = thin.iter().map(|s| s.content.chars().count()).sum();
        assert_eq!(thin_chars, 30);
        assert!(thin[0].content.ends_with('╸'));
    }

    #[test]
    fn core_micro_bars_and_wifi_signal_mapping() {
        let pal = ThemePreset::Macos.palette();
        let cores: Vec<CoreUsage> = (0..16)
            .map(|i| CoreUsage {
                core_index: i,
                total_pct: (i as f64) * 6.0,
                user_pct: (i as f64) * 5.0,
                system_pct: (i as f64),
                nice_pct: 0.0,
                idle_pct: (100.0 - (i as f64) * 6.0).max(0.0),
            })
            .collect();
        let bars = core_micro_bars(&cores, 8, &pal);
        assert_eq!(bars.len(), 8);
        // Last bucket contains core 15 (90%) -> critical color
        assert_eq!(bars[7].style.fg, Some(pal.crit));

        let strong = wifi_signal_bars(Some(-44), &pal);
        assert_eq!(strong.len(), 4);
        assert!(strong.iter().all(|s| s.style.fg == Some(pal.ok)));

        let weak = wifi_signal_bars(Some(-85), &pal);
        assert_eq!(weak[0].style.fg, Some(pal.crit));
        assert_eq!(weak[1].style.fg, Some(pal.track));

        // Non-finite inputs must never masquerade as green/zero
        assert_eq!(temp_color(f64::NAN, 85, &pal), pal.muted);
        assert_eq!(pct_color_pal(f64::NAN, &pal), pal.muted);
        // Low temp_warn_c (45C) still preserves intermediate warning & elevated bands
        assert_eq!(temp_color(25.0, 45, &pal), pal.ok);
        assert_eq!(temp_color(32.0, 45, &pal), pal.warn);
        assert_eq!(temp_color(38.0, 45, &pal), pal.thermal);
        assert_eq!(temp_color(45.0, 45, &pal), pal.crit);

        let nan_core = vec![CoreUsage {
            core_index: 0,
            total_pct: f64::NAN,
            user_pct: 0.0,
            system_pct: 0.0,
            nice_pct: 0.0,
            idle_pct: 0.0,
        }];
        let nan_bars = core_micro_bars(&nan_core, 4, &pal);
        assert_eq!(nan_bars[0].content, " ");
    }
}
