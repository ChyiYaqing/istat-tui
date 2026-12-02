use ratatui::style::Color;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TempUnit {
    Celsius,
    Fahrenheit,
}

impl TempUnit {
    pub fn toggle(self) -> Self {
        match self {
            TempUnit::Celsius => TempUnit::Fahrenheit,
            TempUnit::Fahrenheit => TempUnit::Celsius,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            TempUnit::Celsius => "c",
            TempUnit::Fahrenheit => "f",
        }
    }

    pub fn symbol(self) -> &'static str {
        match self {
            TempUnit::Celsius => "°C",
            TempUnit::Fahrenheit => "°F",
        }
    }

    pub fn convert(self, celsius: f64) -> f64 {
        match self {
            TempUnit::Celsius => celsius,
            TempUnit::Fahrenheit => celsius * 9.0 / 5.0 + 32.0,
        }
    }

    pub fn format_temp(self, celsius: f64) -> String {
        format!("{:.1}{}", self.convert(celsius), self.symbol())
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "c" | "celsius" => Some(TempUnit::Celsius),
            "f" | "fahrenheit" => Some(TempUnit::Fahrenheit),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutMode {
    /// Style A: Precision Cockpit (2x3 rounded dashboard cards with area/mirror graphs & segmented bars)
    Cockpit,
    /// Style B: Clean Instrument (minimal 2x3 rounded cards with hairline progress bars & airy hierarchy)
    Clean,
    /// Style C: iStat Menus HUD (menubar telemetry strip + large left oscilloscopes + right hardware drawer)
    Hud,
}

impl LayoutMode {
    pub fn toggle(self) -> Self {
        match self {
            LayoutMode::Cockpit => LayoutMode::Clean,
            LayoutMode::Clean => LayoutMode::Hud,
            LayoutMode::Hud => LayoutMode::Cockpit,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            LayoutMode::Cockpit => "cockpit",
            LayoutMode::Clean => "clean",
            LayoutMode::Hud => "hud",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            LayoutMode::Cockpit => "Cockpit",
            LayoutMode::Clean => "Clean",
            LayoutMode::Hud => "HUD",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "cockpit" | "dashboard" | "grid" => Some(LayoutMode::Cockpit),
            "clean" | "minimal" | "instrument" => Some(LayoutMode::Clean),
            "hud" | "focus" | "istat" => Some(LayoutMode::Hud),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemePreset {
    Macos,
    Nord,
    Amber,
    Tokyo,
    Mono,
}

#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub border: Color,
    pub text: Color,
    pub muted: Color,
    pub track: Color,
    pub accent: Color,
    pub cpu: Color,
    pub cpu_sys: Color,
    pub mem: Color,
    pub mem_wired: Color,
    pub mem_comp: Color,
    pub mem_cached: Color,
    pub disk: Color,
    pub disk_read: Color,
    pub disk_write: Color,
    pub net: Color,
    pub net_tx: Color,
    pub power: Color,
    pub thermal: Color,
    pub ok: Color,
    pub warn: Color,
    pub crit: Color,
    pub tab_active_fg: Color,
    pub tab_active_bg: Color,
}

impl ThemePreset {
    pub fn next(self) -> Self {
        match self {
            ThemePreset::Macos => ThemePreset::Nord,
            ThemePreset::Nord => ThemePreset::Amber,
            ThemePreset::Amber => ThemePreset::Tokyo,
            ThemePreset::Tokyo => ThemePreset::Mono,
            ThemePreset::Mono => ThemePreset::Macos,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ThemePreset::Macos => "macos",
            ThemePreset::Nord => "nord",
            ThemePreset::Amber => "amber",
            ThemePreset::Tokyo => "tokyo",
            ThemePreset::Mono => "mono",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "macos" | "default" => Some(ThemePreset::Macos),
            "nord" | "ocean" => Some(ThemePreset::Nord),
            "amber" => Some(ThemePreset::Amber),
            "tokyo" | "tokyonight" => Some(ThemePreset::Tokyo),
            "mono" => Some(ThemePreset::Mono),
            _ => None,
        }
    }

    pub fn palette(self) -> ThemePalette {
        match self {
            ThemePreset::Macos => ThemePalette {
                border: Color::Rgb(72, 79, 88),
                text: Color::Rgb(230, 237, 243),
                muted: Color::Rgb(139, 148, 158),
                track: Color::Rgb(48, 54, 61),
                accent: Color::Rgb(88, 166, 255),
                cpu: Color::Rgb(88, 166, 255),
                cpu_sys: Color::Rgb(248, 81, 73),
                mem: Color::Rgb(188, 140, 255),
                mem_wired: Color::Rgb(240, 136, 62),
                mem_comp: Color::Rgb(210, 153, 34),
                mem_cached: Color::Rgb(110, 118, 129),
                disk: Color::Rgb(227, 179, 65),
                disk_read: Color::Rgb(63, 185, 80),
                disk_write: Color::Rgb(240, 136, 62),
                net: Color::Rgb(63, 185, 80),
                net_tx: Color::Rgb(57, 197, 207),
                power: Color::Rgb(121, 192, 255),
                thermal: Color::Rgb(255, 123, 114),
                ok: Color::Rgb(63, 185, 80),
                warn: Color::Rgb(210, 153, 34),
                crit: Color::Rgb(248, 81, 73),
                tab_active_fg: Color::Rgb(13, 17, 23),
                tab_active_bg: Color::Rgb(88, 166, 255),
            },
            ThemePreset::Nord => ThemePalette {
                border: Color::Rgb(76, 86, 106),
                text: Color::Rgb(236, 239, 244),
                muted: Color::Rgb(129, 161, 193),
                track: Color::Rgb(59, 66, 82),
                accent: Color::Rgb(136, 192, 208),
                cpu: Color::Rgb(136, 192, 208),
                cpu_sys: Color::Rgb(191, 97, 106),
                mem: Color::Rgb(180, 142, 173),
                mem_wired: Color::Rgb(208, 135, 112),
                mem_comp: Color::Rgb(235, 203, 139),
                mem_cached: Color::Rgb(129, 161, 193),
                disk: Color::Rgb(235, 203, 139),
                disk_read: Color::Rgb(163, 190, 140),
                disk_write: Color::Rgb(208, 135, 112),
                net: Color::Rgb(163, 190, 140),
                net_tx: Color::Rgb(143, 188, 187),
                power: Color::Rgb(129, 161, 193),
                thermal: Color::Rgb(208, 135, 112),
                ok: Color::Rgb(163, 190, 140),
                warn: Color::Rgb(235, 203, 139),
                crit: Color::Rgb(191, 97, 106),
                tab_active_fg: Color::Rgb(46, 52, 64),
                tab_active_bg: Color::Rgb(136, 192, 208),
            },
            ThemePreset::Amber => ThemePalette {
                border: Color::Rgb(110, 80, 28),
                text: Color::Rgb(255, 232, 184),
                muted: Color::Rgb(176, 136, 64),
                track: Color::Rgb(64, 47, 18),
                accent: Color::Rgb(255, 176, 0),
                cpu: Color::Rgb(255, 176, 0),
                cpu_sys: Color::Rgb(255, 92, 51),
                mem: Color::Rgb(255, 209, 102),
                mem_wired: Color::Rgb(255, 128, 0),
                mem_comp: Color::Rgb(224, 159, 62),
                mem_cached: Color::Rgb(148, 115, 56),
                disk: Color::Rgb(255, 196, 61),
                disk_read: Color::Rgb(255, 209, 102),
                disk_write: Color::Rgb(255, 107, 53),
                net: Color::Rgb(255, 196, 61),
                net_tx: Color::Rgb(255, 140, 0),
                power: Color::Rgb(255, 224, 130),
                thermal: Color::Rgb(255, 107, 53),
                ok: Color::Rgb(255, 209, 102),
                warn: Color::Rgb(255, 140, 0),
                crit: Color::Rgb(255, 72, 56),
                tab_active_fg: Color::Rgb(24, 16, 4),
                tab_active_bg: Color::Rgb(255, 176, 0),
            },
            ThemePreset::Tokyo => ThemePalette {
                border: Color::Rgb(65, 72, 104),
                text: Color::Rgb(192, 202, 245),
                muted: Color::Rgb(122, 162, 247),
                track: Color::Rgb(41, 46, 66),
                accent: Color::Rgb(125, 207, 255),
                cpu: Color::Rgb(125, 207, 255),
                cpu_sys: Color::Rgb(247, 118, 142),
                mem: Color::Rgb(187, 154, 247),
                mem_wired: Color::Rgb(255, 158, 100),
                mem_comp: Color::Rgb(224, 175, 104),
                mem_cached: Color::Rgb(86, 95, 137),
                disk: Color::Rgb(224, 175, 104),
                disk_read: Color::Rgb(158, 206, 106),
                disk_write: Color::Rgb(255, 158, 100),
                net: Color::Rgb(158, 206, 106),
                net_tx: Color::Rgb(125, 207, 255),
                power: Color::Rgb(122, 162, 247),
                thermal: Color::Rgb(247, 118, 142),
                ok: Color::Rgb(158, 206, 106),
                warn: Color::Rgb(224, 175, 104),
                crit: Color::Rgb(247, 118, 142),
                tab_active_fg: Color::Rgb(26, 27, 38),
                tab_active_bg: Color::Rgb(125, 207, 255),
            },
            ThemePreset::Mono => ThemePalette {
                border: Color::DarkGray,
                text: Color::White,
                muted: Color::DarkGray,
                track: Color::DarkGray,
                accent: Color::White,
                cpu: Color::White,
                cpu_sys: Color::Gray,
                mem: Color::White,
                mem_wired: Color::Gray,
                mem_comp: Color::Gray,
                mem_cached: Color::DarkGray,
                disk: Color::White,
                disk_read: Color::White,
                disk_write: Color::Gray,
                net: Color::White,
                net_tx: Color::Gray,
                power: Color::White,
                thermal: Color::White,
                ok: Color::White,
                warn: Color::Gray,
                crit: Color::Red,
                tab_active_fg: Color::Black,
                tab_active_bg: Color::White,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppConfig {
    pub interval_ms: u64,
    pub temp_unit: TempUnit,
    pub theme: ThemePreset,
    pub layout: LayoutMode,
    /// Alert highlight threshold for CPU usage % (default 80)
    pub cpu_warn_pct: u8,
    /// Alert highlight threshold for Memory usage % (default 85)
    pub mem_warn_pct: u8,
    /// Alert highlight threshold for temperature in Celsius (default 85)
    pub temp_warn_c: u8,
    /// Hide virtual disk images (DMG/sparsebundle) in Disks view
    pub hide_virtual_disks: bool,
    /// Hide down/inactive network interfaces in Network view
    pub hide_inactive_interfaces: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            interval_ms: 1000,
            temp_unit: TempUnit::Celsius,
            theme: ThemePreset::Macos,
            layout: LayoutMode::Cockpit,
            cpu_warn_pct: 80,
            mem_warn_pct: 85,
            temp_warn_c: 85,
            hide_virtual_disks: false,
            hide_inactive_interfaces: false,
        }
    }
}

impl AppConfig {
    pub fn config_path() -> Option<PathBuf> {
        // Per XDG Base Directory spec, XDG_CONFIG_HOME is only valid if non-empty and absolute.
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            let p = Path::new(&xdg);
            if !xdg.is_empty() && p.is_absolute() {
                return Some(p.join("istat").join("config.toml"));
            }
        }
        let home = std::env::var_os("HOME")?;
        if home.is_empty() {
            return None;
        }
        Some(PathBuf::from(home).join(".config").join("istat").join("config.toml"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        match fs::read_to_string(&path) {
            Ok(text) => Self::parse_toml(&text),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> Result<PathBuf, String> {
        let path = Self::config_path().ok_or_else(|| "HOME / XDG_CONFIG_HOME not set".to_string())?;
        let parent = path
            .parent()
            .ok_or_else(|| format!("invalid config path {}", path.display()))?;
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create config dir {}: {e}", parent.display()))?;

        // Create a unique exclusive temp file (O_CREAT | O_EXCL) so concurrent saves never race
        // and pre-existing symlinks are never followed. Clean up on any failure.
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let content = self.to_toml();

        let mut tmp_path = None;
        let mut tmp_file = None;
        for _ in 0..16 {
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let candidate = parent.join(format!(".config.toml.tmp.{pid}.{nanos}.{seq}"));
            match OpenOptions::new().write(true).create_new(true).open(&candidate) {
                Ok(f) => {
                    tmp_path = Some(candidate);
                    tmp_file = Some(f);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(format!("failed to create temp config {}: {e}", candidate.display()));
                }
            }
        }

        let (tmp, mut file) = match (tmp_path, tmp_file) {
            (Some(p), Some(f)) => (p, f),
            _ => return Err("failed to allocate unique temp config file".into()),
        };

        let write_res = file
            .write_all(content.as_bytes())
            .and_then(|()| file.sync_all());
        drop(file);
        if let Err(e) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(format!("failed to write {}: {e}", tmp.display()));
        }
        if let Err(e) = fs::rename(&tmp, &path) {
            let _ = fs::remove_file(&tmp);
            return Err(format!("failed to persist {}: {e}", path.display()));
        }
        Ok(path)
    }

    /// Parses the flat root-table TOML subset supported by `istat`.
    /// Keys inside nested `[table]` sections are ignored; TOML numeric underscores (`1_000`) are accepted.
    pub fn parse_toml(input: &str) -> Self {
        let mut cfg = Self::default();
        let mut in_root_table = true;

        for raw_line in input.lines() {
            let line = strip_toml_comment(raw_line).trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                in_root_table = false;
                continue;
            }
            if !in_root_table {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let raw_val = v.trim();
            match key {
                "interval_ms" => {
                    let clean = raw_val.replace('_', "");
                    if let Ok(ms) = clean.parse::<u64>() {
                        cfg.interval_ms = ms.clamp(250, 10_000);
                    }
                }
                "temp_unit" => {
                    if let Some(s) = parse_toml_string(raw_val) {
                        if let Some(u) = TempUnit::from_str(&s) {
                            cfg.temp_unit = u;
                        }
                    }
                }
                "theme" => {
                    if let Some(s) = parse_toml_string(raw_val) {
                        if let Some(t) = ThemePreset::from_str(&s) {
                            cfg.theme = t;
                        }
                    }
                }
                "layout" => {
                    if let Some(s) = parse_toml_string(raw_val) {
                        if let Some(l) = LayoutMode::from_str(&s) {
                            cfg.layout = l;
                        }
                    }
                }
                "cpu_warn_pct" => {
                    if let Ok(v) = raw_val.replace('_', "").parse::<i64>() {
                        cfg.cpu_warn_pct = v.clamp(10, 100) as u8;
                    }
                }
                "mem_warn_pct" => {
                    if let Ok(v) = raw_val.replace('_', "").parse::<i64>() {
                        cfg.mem_warn_pct = v.clamp(10, 100) as u8;
                    }
                }
                "temp_warn_c" => {
                    if let Ok(v) = raw_val.replace('_', "").parse::<i64>() {
                        cfg.temp_warn_c = v.clamp(40, 120) as u8;
                    }
                }
                "hide_virtual_disks" => {
                    if let Ok(b) = raw_val.parse::<bool>() {
                        cfg.hide_virtual_disks = b;
                    }
                }
                "hide_inactive_interfaces" => {
                    if let Ok(b) = raw_val.parse::<bool>() {
                        cfg.hide_inactive_interfaces = b;
                    }
                }
                _ => {}
            }
        }
        cfg
    }

    pub fn to_toml(&self) -> String {
        format!(
            "# istat-tui configuration\n\
             interval_ms = {}\n\
             temp_unit = \"{}\"\n\
             theme = \"{}\"\n\
             layout = \"{}\"\n\
             cpu_warn_pct = {}\n\
             mem_warn_pct = {}\n\
             temp_warn_c = {}\n\
             hide_virtual_disks = {}\n\
             hide_inactive_interfaces = {}\n",
            self.interval_ms.clamp(250, 10_000),
            self.temp_unit.as_str(),
            self.theme.as_str(),
            self.layout.as_str(),
            self.cpu_warn_pct.clamp(10, 100),
            self.mem_warn_pct.clamp(10, 100),
            self.temp_warn_c.clamp(40, 120),
            self.hide_virtual_disks,
            self.hide_inactive_interfaces,
        )
    }
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '#' => return &line[..idx],
                _ => {}
            }
        }
    }
    line
}

fn parse_toml_string(raw: &str) -> Option<String> {
    if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        Some(raw[1..raw.len() - 1].to_string())
    } else if raw.len() >= 2 && raw.starts_with('\'') && raw.ends_with('\'') {
        Some(raw[1..raw.len() - 1].to_string())
    } else {
        None
    }
}

/// Supported interactive sampling interval presets (in ms) for `+` / `-` stepping.
pub const INTERVAL_PRESETS_MS: &[u64] = &[500, 1000, 2000, 5000];

pub fn step_interval_faster(current_ms: u64) -> u64 {
    for &p in INTERVAL_PRESETS_MS.iter().rev() {
        if p < current_ms {
            return p;
        }
    }
    current_ms.min(INTERVAL_PRESETS_MS[0])
}

pub fn step_interval_slower(current_ms: u64) -> u64 {
    for &p in INTERVAL_PRESETS_MS {
        if p > current_ms {
            return p;
        }
    }
    current_ms.max(*INTERVAL_PRESETS_MS.last().unwrap_or(&5000))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_toml_roundtrip_and_clamping() {
        let cfg = AppConfig {
            interval_ms: 500,
            temp_unit: TempUnit::Fahrenheit,
            theme: ThemePreset::Nord,
            layout: LayoutMode::Hud,
            cpu_warn_pct: 75,
            mem_warn_pct: 90,
            temp_warn_c: 88,
            hide_virtual_disks: true,
            hide_inactive_interfaces: true,
        };
        let encoded = cfg.to_toml();
        let parsed = AppConfig::parse_toml(&encoded);
        assert_eq!(parsed, cfg);

        let noisy = "# comment\ninterval_ms = 1_500 # underscores\ntemp_unit = 'F'\ntheme = \"amber\"\nlayout = \"hud\"\n[other]\ntheme = \"mono\"\ninterval_ms = 500\n";
        let parsed_noisy = AppConfig::parse_toml(noisy);
        assert_eq!(parsed_noisy.interval_ms, 1500);
        assert_eq!(parsed_noisy.temp_unit, TempUnit::Fahrenheit);
        assert_eq!(parsed_noisy.theme, ThemePreset::Amber);
        assert_eq!(parsed_noisy.layout, LayoutMode::Hud);

        // Legacy theme names remain backward-compatible; all 3 layout presets parse cleanly
        assert_eq!(ThemePreset::from_str("default"), Some(ThemePreset::Macos));
        assert_eq!(ThemePreset::from_str("ocean"), Some(ThemePreset::Nord));
        assert_eq!(LayoutMode::from_str("clean"), Some(LayoutMode::Clean));
        assert_eq!(LayoutMode::Cockpit.toggle(), LayoutMode::Clean);
        assert_eq!(LayoutMode::Clean.toggle(), LayoutMode::Hud);
        assert_eq!(LayoutMode::Hud.toggle(), LayoutMode::Cockpit);

        let escaped_table = "interval_ms = 1_500\n[\"a\\\"#b\"]\ninterval_ms = 500\n";
        let parsed_escaped = AppConfig::parse_toml(escaped_table);
        assert_eq!(parsed_escaped.interval_ms, 1500);

        let clamped = AppConfig::parse_toml(
            "interval_ms = 50\ncpu_warn_pct = 256\nmem_warn_pct = -5\ntemp_warn_c = 999\n",
        );
        assert_eq!(clamped.interval_ms, 250);
        assert_eq!(clamped.cpu_warn_pct, 100);
        assert_eq!(clamped.mem_warn_pct, 10);
        assert_eq!(clamped.temp_warn_c, 120);
    }

    #[test]
    fn temp_unit_conversion_and_interval_stepping() {
        assert!((TempUnit::Fahrenheit.convert(0.0) - 32.0).abs() < 1e-6);
        assert!((TempUnit::Fahrenheit.convert(100.0) - 212.0).abs() < 1e-6);
        assert_eq!(TempUnit::Celsius.format_temp(42.34), "42.3°C");
        assert_eq!(TempUnit::Fahrenheit.format_temp(0.0), "32.0°F");

        assert_eq!(step_interval_faster(1000), 500);
        assert_eq!(step_interval_faster(500), 500);
        assert_eq!(step_interval_faster(250), 250);
        assert_eq!(step_interval_slower(1000), 2000);
        assert_eq!(step_interval_slower(5000), 5000);
        assert_eq!(step_interval_slower(10_000), 10_000);
    }
}
