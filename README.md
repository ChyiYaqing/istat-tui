# istat-tui (`istat`)

macOS terminal TUI system monitor written in Rust, built for **Apple Silicon (M1–M4)** and **Intel Macs** (macOS 13+), running **without `sudo`**.

## Features (Phase 1 – Phase 5)

- **Zero-sudo native collectors**:
  - **CPU & Load**: Mach `host_processor_info` (per-logical-core + aggregate + `hw.perflevel*` topology + load averages) with RAII Mach port ownership and `mach_continuous_time` sleep detection.
  - **Memory & Pressure**: Mach `host_statistics64` with explicit formula `app(internal-purgeable) + wired + compressed`, swap usage, and `kern.memorystatus_vm_pressure_level`.
  - **GPU (`IOAccelerator`)**: Read-only IORegistry telemetry covering Apple Silicon AGX (`Device`/`Renderer`/`Tiler` utilization + unified shared memory), Intel iGPU (shared memory), and AMD dGPU (VRAM, zero `IOServiceOpen` wakeups).
  - **Apple Silicon SoC Telemetry (`IOReport` + `pmgr`)**: Runtime `dlopen` of `libIOReport.dylib` + `pmgr` DVFS tables (auto-normalizing Hz and M4 kHz entries) for E/P-Cluster and GPU residency/frequency, plus coalesced-bucket power integration and frozen-channel detection.
  - **Thermal & Fans**: `AppleSMC` (80-byte ABI, `sp78`/`sp87`/`fpe2`/`flt `) + persistent `IOHIDEventSystem` client (with `CFGetTypeID` validation), grouped thermal sensors (`CPU`/`GPU`/`Storage`/`Battery`/`System`), and fanless MacBook Air recognition.
  - **Battery, Power & Wireless Peripherals (HID + AirPods/Audio)**: `IOPowerSources` + `AppleSmartBattery` (`BatteryData` health + `PowerTelemetryData` `SystemPowerIn`/`SystemLoad`), read-only per-key IORegistry Bluetooth HID battery (`AppleDeviceManagementHIDEventService` — Magic Mouse/Keyboard/Trackpad), plus slow-cadence (30s, 2s-timeout) Bluetooth audio battery (`SPBluetoothDataType` for AirPods Left/Right/Case & Beats, zero MAC/serial exposure).
  - **Disks & On-Demand NVMe SMART**: `IOBlockStorageDriver` physical I/O separated from virtual disk images (toggle hiding virtual devices with `v`), APFS container-checked volume deduplication, plus non-root NVMe SMART Health Log (`NVMeSMARTLib` `SMARTReadData` 512B parser) running on an on-demand serialized worker (`s` in `[3] Disks` or `--dump-sensors`).
  - **Network & Optional CoreWLAN Wi-Fi**: `NET_RT_IFLIST2` physical (`en*`) traffic separated from VPN tunnels/bridges (toggle hiding inactive interfaces with `v`), native `getifaddrs` per-interface IPv4, `NET_RT_DUMP` global default IPv4 gateway, `net.inet.{tcp,udp}.pcbcount` active socket counts, plus optional `CoreWLAN` Wi-Fi link metrics (`RSSI`, `noise`, `SNR`, `Tx Rate`, channel/band/width, PHY mode) with per-sample `autoreleasepool` and zero Location Services prompts. Disable Wi-Fi with `--no-default-features`.
  - **Processes (Tree + Verified Signal Management)**: On-demand `libproc` scanner (runs only while `[6] Processes` is active), sortable by CPU (`c`), RSS (`m`), PID (`p`), live `/` filter, iterative cycle-safe Process Tree view (`T`), identity-pinned row selection (`j`/`k`), and visibility-gated confirmation for `SIGTERM` (`x`) / `SIGKILL` (`K`) with PID `<= 1`/self protection and pre-signal start-time re-verification (note: Darwin lacks an unprivileged atomic `pidfd_send_signal` syscall, so start-time re-verification narrows but cannot eliminate the PID-reuse race window before `kill(2)`).
- **Responsive 6-tab TUI (`1`–`6` / `Tab`), 3 Overview Layouts, TrueColor Themes & Persistence**:
  - **3 Overview Layouts (`l` key)** on `≥100×24` terminals:
    - **Precision Cockpit (Style A, default)**: 2×3 padded rounded cards with right-aligned hero metrics, **solid 2×4 Unicode Braille area charts** (CPU/Memory), **shared-scale RX/TX & R/W mirror oscilloscopes** with dual-colored center axes, textured proportional segmented bars (`█`/`▓`/`▒`/`░`), logical-core micro-bar array (`▁..█`), aligned thermal & fan gauges, and 4-bar Wi-Fi signal strength (`▂▄▆█`).
    - **Clean Instrument (Style B)**: centered minimal header + airy 2×3 rounded cards with hairline progress bars (`━╸╍┈─`), bold hero metrics, and compact area/mirror waveforms.
    - **iStat Menus HUD (Style C)**: compact macOS-menubar-style top telemetry strip + left high-resolution oscilloscopes + right vertical hardware/storage/peripherals drawer, with an on-demand live **Top Processes** drawer toggle (`p` key, zero idle CPU overhead when off).
    - Automatic grapheme-aware single-column compact fallback on `80×24` and narrow terminals.
  - Configurable alert highlights (`cpu_warn_pct`, `mem_warn_pct`, `temp_warn_c`) showing `[ALERT]` / `[HOT]` badges and red borders when thresholds are exceeded.
  - Live controls: `l` (cycle `Cockpit`/`Clean`/`HUD` layout), `p` (in HUD: toggle live Top Processes drawer), `Space` (Pause/Resume), `+`/`-` (live sampling interval `500ms`/`1000ms`/`2000ms`/`5000ms`), `u` (`°C`/`°F`), `t` (5 TrueColor themes: `macos`/`nord`/`amber`/`tokyo`/`mono`), `v` (hide virtual disks / inactive interfaces), `W` (save preferences to `~/.config/istat/config.toml`), `?` (Help modal), `s` (on-demand NVMe SMART on Disks tab).
- **CLI & Diagnostics**:
  - `istat [-i <ms>]` — Launch interactive TUI (reads `~/.config/istat/config.toml`; `-i` overrides interval).
  - `istat --once [--json] [--with-processes] [--window-ms 500]` — Two-sample measured snapshot (`--json` omits Wi-Fi SSID).
  - `istat --dump-sensors [--json]` — Full hardware & sensor diagnostic report (omits serial numbers and SSID/BSSID).
  - `istat --bench <seconds> [-i <ms>] [--json]` — Headless real-sampler + full-layout render performance benchmark.

## Verified Real-Hardware & Performance Matrix (Zero `sudo`)

| Metric / Capability | Intel MBP (`x86_64`, macOS 13.7.8) | Mac Mini M4 (`arm64`, macOS 27.2.1) | MacBook Air M2 (`arm64`, macOS 27.2.1) |
| --- | --- | --- | --- |
| Unit & 3-Machine Fixture Tests (default / `--no-default-features`) | 34/34 · 34/34 | 34/34 · 34/34 | 34/34 · 34/34 |
| 1000ms Overview Avg CPU (budget `≤ 1.0%`) | `0.60%` | `1.00%` | `0.78%` |
| 500ms Overview Avg CPU (budget `< 2.0%`) | `0.89%` | `1.39%` | `0.86%` |
| Max RSS / Render Latency (p50 / p95) | `6.6 MiB` · `890 / 895 µs` | `15.0 MiB` · `875 / 917 µs` | `15.3 MiB` · `520 / 635 µs` |
| NVMe SMART (`SMARTReadData`) | Yes (`PCI-Express`, ~10ms) | Yes (`Apple Fabric`, ~6ms) | Yes (`Apple Fabric`, ~5ms) |
| CoreWLAN Wi-Fi / Route / Sockets | Yes (`en0` + IPv4/GW + TCP/UDP) | Yes (`en1` + IPv4/GW + TCP/UDP) | Yes (`en0` + IPv4/GW + TCP/UDP) |
| Bluetooth HID Battery (`IORegistry`) | Supported | Supported | Yes (`Magic Mouse 2 = 83%`) |

## Build, Install & Distribution

```bash
# Build native release binary targeting macOS 13+
MACOSX_DEPLOYMENT_TARGET=13.0 cargo build --release

# Minimal build without CoreWLAN Wi-Fi feature
MACOSX_DEPLOYMENT_TARGET=13.0 cargo build --release --no-default-features

# Combine x86_64 + arm64 release slices into a single macOS 13+ Universal Binary
./scripts/build-universal.sh <x86_64-bin> <arm64-bin> target/universal/istat

# Install locally (/usr/local/bin or ~/.local/bin)
./scripts/install.sh
```

- **CI / Release Automation**: [.github/workflows/ci.yml](.github/workflows/ci.yml) and [.github/workflows/release.yml](.github/workflows/release.yml) run dual-arch tests, assemble the `lipo` Universal Binary, and publish release tarballs with SHA256 checksums.
- **Homebrew Formula Template**: [packaging/homebrew/istat.rb](packaging/homebrew/istat.rb)
- **Sanitized Real-Hardware Replay Fixtures**: [fixtures/real_machines_sanitized.json](fixtures/real_machines_sanitized.json)
