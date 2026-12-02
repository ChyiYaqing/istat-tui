use crate::model::{Reading, RingBuffer, UnavailableReason};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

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

pub fn format_rate(bps: Option<f64>) -> String {
    match bps {
        None => "--".to_string(),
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

pub fn reading_badge_span<T>(reading: &Reading<T>) -> Span<'static> {
    match reading {
        Reading::Valid(_) => Span::styled("", Style::default()),
        Reading::WarmingUp => Span::styled(" [warming]", Style::default().fg(Color::Yellow)),
        Reading::Stale { .. } => Span::styled(" [stale]", Style::default().fg(Color::LightRed)),
        Reading::Unavailable { reason } => {
            let label = match reason {
                UnavailableReason::HardwareMissing => " [n/a]",
                UnavailableReason::PermissionDenied => " [perm]",
                UnavailableReason::Unsupported(_) => " [unsup]",
                UnavailableReason::ReadFailed(_) => " [err]",
            };
            Span::styled(label, Style::default().fg(Color::DarkGray))
        }
    }
}

/// Renders a compact unicode sparkline preserving `None` samples as blank spaces (never fake zeros).
pub fn sparkline_string(series: &RingBuffer<Option<f64>>, width: usize, max_override: Option<f64>) -> String {
    const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    if width == 0 {
        return String::new();
    }
    let items: Vec<Option<f64>> = series.iter().copied().collect();
    let start = items.len().saturating_sub(width);
    let slice = &items[start..];

    let max_val = max_override.unwrap_or_else(|| {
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

/// Renders a high-resolution Unicode Braille (2x4 dot matrix per cell) trend chart.
/// Preserves `None` and non-finite (`NaN`/`±∞`) samples as blank gaps (never fake zeros)
/// and interpolates vertical steps between adjacent valid points for smooth curves.
pub fn braille_chart_lines(
    series: &RingBuffer<Option<f64>>,
    width_cells: usize,
    height_rows: usize,
    max_override: Option<f64>,
) -> Vec<String> {
    if width_cells == 0 || height_rows == 0 {
        return Vec::new();
    }
    const LEFT_BITS: [u8; 4] = [0x01, 0x02, 0x04, 0x40];
    const RIGHT_BITS: [u8; 4] = [0x08, 0x10, 0x20, 0x80];

    let x_dots = width_cells * 2;
    let y_dots = height_rows * 4;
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

    let mut grid = vec![vec![0u8; width_cells]; height_rows];
    let x_pad = x_dots.saturating_sub(slice.len());
    let mut prev_y: Option<usize> = None;

    for (idx, item) in slice.iter().enumerate() {
        let Some(v) = item.filter(|x| x.is_finite()) else {
            prev_y = None;
            continue;
        };
        let x = x_pad + idx;
        let cell_x = x / 2;
        let sub_x = x % 2;
        let ratio = (v.max(0.0) / max_val).clamp(0.0, 1.0);
        // y=0 is top, y=(y_dots-1) is bottom
        let y = ((1.0 - ratio) * (y_dots - 1) as f64).round() as usize;
        let y = y.min(y_dots - 1);

        let (y_lo, y_hi) = match prev_y {
            Some(py) => (py.min(y), py.max(y)),
            None => (y, y),
        };
        for yy in y_lo..=y_hi {
            let cell_y = yy / 4;
            let sub_y = yy % 4;
            let bit = if sub_x == 0 {
                LEFT_BITS[sub_y]
            } else {
                RIGHT_BITS[sub_y]
            };
            grid[cell_y][cell_x] |= bit;
        }
        prev_y = Some(y);
    }

    grid.into_iter()
        .map(|row| {
            row.into_iter()
                .map(|mask| char::from_u32(0x2800 + mask as u32).unwrap_or(' '))
                .collect()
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

pub fn pct_color(pct: f64) -> Color {
    if pct >= 85.0 {
        Color::Red
    } else if pct >= 60.0 {
        Color::Yellow
    } else {
        Color::Green
    }
}

pub fn kv_line(label: &str, value: String, color: Color) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{label:<14}"), Style::default().fg(Color::DarkGray)),
        Span::styled(value, Style::default().fg(color)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn braille_chart_respects_dimensions_and_none_gaps() {
        let mut buf = RingBuffer::new(10);
        buf.push(Some(0.0));
        buf.push(Some(100.0));
        buf.push(None);
        buf.push(Some(50.0));

        let rows = braille_chart_lines(&buf, 4, 2, Some(100.0));
        assert_eq!(rows.len(), 2);
        for row in &rows {
            assert_eq!(row.chars().count(), 4);
        }
        // First 4 x-pixels (cells 0 and 1) are padded empty -> blank braille U+2800
        assert_eq!(rows[0].chars().next(), Some('\u{2800}'));
        assert_eq!(rows[1].chars().next(), Some('\u{2800}'));
        // Non-empty curve dots must appear in right cells
        assert!(rows.iter().any(|r| r.chars().any(|c| c != '\u{2800}')));

        // Non-finite samples (NaN / +inf) must be ignored as gaps without plotting dots or poisoning scale
        let mut bad = RingBuffer::new(4);
        bad.push(Some(f64::NAN));
        bad.push(Some(f64::INFINITY));
        bad.push(Some(f64::NEG_INFINITY));
        bad.push(None);
        let blank_rows = braille_chart_lines(&bad, 2, 2, None);
        assert!(blank_rows
            .iter()
            .all(|r| r.chars().all(|c| c == '\u{2800}')));
    }
}
