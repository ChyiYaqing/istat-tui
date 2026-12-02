use crate::collect::battery::IoKitBatterySampler;
use crate::collect::bluetooth::IoKitBluetoothSampler;
use crate::collect::cpu::MachCpuSampler;
use crate::collect::disk::IoKitDiskSampler;
use crate::collect::gpu::IoAcceleratorGpuSampler;
use crate::collect::ioreport::IoReportSampler;
use crate::collect::memory::MachMemorySampler;
use crate::collect::network::SysctlNetworkSampler;
use crate::collect::process::LibprocProcessSampler;
use crate::collect::smart::query_nvme_smart_all;
use crate::collect::spike::HardwareSampler;
use crate::collect::wifi::CoreWlanWifiSampler;
use crate::collect::{host_arch, os_version};
use crate::model::{
    CoreDomainSnapshot, FullSnapshot, HardwareDomainSnapshot, ProcessSnapshot, Reading, RingBuffer,
    Sample, SmartSnapshot, UnavailableReason,
};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const HISTORY_CAPACITY: usize = 120;

/// Overwrite-latest slot: writers replace the previous snapshot unconditionally;
/// UI readers only clone the `Arc` under lock.
pub struct LatestSlot<T> {
    inner: Mutex<Option<Arc<T>>>,
}

impl<T> LatestSlot<T> {
    pub fn new(initial: Option<T>) -> Self {
        Self {
            inner: Mutex::new(initial.map(Arc::new)),
        }
    }

    pub fn store(&self, value: T) {
        if let Ok(mut guard) = self.inner.lock() {
            *guard = Some(Arc::new(value));
        }
    }

    pub fn load(&self) -> Option<Arc<T>> {
        self.inner.lock().ok().and_then(|g| g.clone())
    }
}

#[derive(Debug, Clone)]
pub struct HistorySeries {
    pub cpu_pct: RingBuffer<Option<f64>>,
    pub mem_pct: RingBuffer<Option<f64>>,
    pub net_rx_bps: RingBuffer<Option<f64>>,
    pub net_tx_bps: RingBuffer<Option<f64>>,
    pub disk_read_bps: RingBuffer<Option<f64>>,
    pub disk_write_bps: RingBuffer<Option<f64>>,
}

impl HistorySeries {
    pub fn new() -> Self {
        Self {
            cpu_pct: RingBuffer::new(HISTORY_CAPACITY),
            mem_pct: RingBuffer::new(HISTORY_CAPACITY),
            net_rx_bps: RingBuffer::new(HISTORY_CAPACITY),
            net_tx_bps: RingBuffer::new(HISTORY_CAPACITY),
            disk_read_bps: RingBuffer::new(HISTORY_CAPACITY),
            disk_write_bps: RingBuffer::new(HISTORY_CAPACITY),
        }
    }

    pub fn push_core(&mut self, core: &CoreDomainSnapshot) {
        self.cpu_pct.push(core.cpu.value().map(|c| c.total_pct));
        self.mem_pct.push(core.memory.value().map(|m| m.used_pct()));
        self.net_rx_bps
            .push(core.network.value().and_then(|n| n.physical_rx_bytes_per_sec));
        self.net_tx_bps
            .push(core.network.value().and_then(|n| n.physical_tx_bytes_per_sec));
        self.disk_read_bps
            .push(core.disks.value().and_then(|d| d.total_read_bytes_per_sec));
        self.disk_write_bps
            .push(core.disks.value().and_then(|d| d.total_write_bytes_per_sec));
    }
}

struct SmartQueueState {
    pending: bool,
    in_flight: bool,
}

struct SharedControl {
    shutdown: AtomicBool,
    generation: AtomicU64,
    smart_generation: AtomicU64,
    // Dynamic sampling interval for core thread (in ms), plus version counter to wake on change.
    core_interval_ms: AtomicU64,
    core_interval_ver: AtomicU64,
    // Dedicated Condvar for timer threads (core & hardware): notified on shutdown or interval change.
    timer_lock: Mutex<()>,
    timer_cv: Condvar,
    // Dedicated Condvar and session epoch for on-demand process scanner.
    process_active: AtomicBool,
    process_session: AtomicU64,
    proc_lock: Mutex<()>,
    proc_cv: Condvar,
    // Dedicated serialized queue for on-demand NVMe SMART queries (at most one in-flight).
    smart_state: Mutex<SmartQueueState>,
    smart_cv: Condvar,
}

impl SharedControl {
    fn new(core_interval_ms: u64) -> Self {
        Self {
            shutdown: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            smart_generation: AtomicU64::new(0),
            core_interval_ms: AtomicU64::new(core_interval_ms),
            core_interval_ver: AtomicU64::new(0),
            timer_lock: Mutex::new(()),
            timer_cv: Condvar::new(),
            process_active: AtomicBool::new(false),
            process_session: AtomicU64::new(0),
            proc_lock: Mutex::new(()),
            proc_cv: Condvar::new(),
            smart_state: Mutex::new(SmartQueueState {
                pending: false,
                in_flight: false,
            }),
            smart_cv: Condvar::new(),
        }
    }

    fn bump_generation(&self) {
        self.generation.fetch_add(1, Ordering::Release);
    }

    fn bump_smart_generation(&self) {
        self.smart_generation.fetch_add(1, Ordering::Release);
        self.bump_generation();
    }

    /// Waits accurately until `deadline` or shutdown, immune to spurious wakeups.
    fn wait_timer_until(&self, deadline: Instant) {
        let Ok(mut guard) = self.timer_lock.lock() else {
            return;
        };
        while !self.shutdown.load(Ordering::Acquire) {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline.saturating_duration_since(now);
            match self.timer_cv.wait_timeout(guard, remaining) {
                Ok((g, _)) => guard = g,
                Err(e) => guard = e.into_inner().0,
            }
        }
    }

    /// Waits for core thread until `deadline`, shutdown, or interval version change.
    fn wait_core_until(&self, deadline: Instant, interval_ver: u64) {
        let Ok(mut guard) = self.timer_lock.lock() else {
            return;
        };
        while !self.shutdown.load(Ordering::Acquire)
            && self.core_interval_ver.load(Ordering::Acquire) == interval_ver
        {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline.saturating_duration_since(now);
            match self.timer_cv.wait_timeout(guard, remaining) {
                Ok((g, _)) => guard = g,
                Err(e) => guard = e.into_inner().0,
            }
        }
    }

    /// Waits for process thread until `deadline`, shutdown, deactivation, or session change.
    fn wait_proc_until(&self, deadline: Instant, session: u64) {
        let Ok(mut guard) = self.proc_lock.lock() else {
            return;
        };
        while !self.shutdown.load(Ordering::Acquire)
            && self.process_active.load(Ordering::Acquire)
            && self.process_session.load(Ordering::Acquire) == session
        {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline.saturating_duration_since(now);
            match self.proc_cv.wait_timeout(guard, remaining) {
                Ok((g, _)) => guard = g,
                Err(e) => guard = e.into_inner().0,
            }
        }
    }

    fn wait_proc_until_active(&self) {
        let Ok(mut guard) = self.proc_lock.lock() else {
            return;
        };
        while !self.shutdown.load(Ordering::Acquire) && !self.process_active.load(Ordering::Acquire)
        {
            match self.proc_cv.wait(guard) {
                Ok(g) => guard = g,
                Err(e) => guard = e.into_inner(),
            }
        }
    }

    /// Serializes session validation and snapshot publication under `proc_lock`
    /// so an in-flight scan can never overwrite a newer session's `WarmingUp` slot.
    fn publish_proc_if_current(
        &self,
        session: u64,
        slot: &LatestSlot<Reading<ProcessSnapshot>>,
        snap: Reading<ProcessSnapshot>,
    ) {
        let Ok(_guard) = self.proc_lock.lock() else {
            return;
        };
        if !self.shutdown.load(Ordering::Acquire)
            && self.process_active.load(Ordering::Acquire)
            && self.process_session.load(Ordering::Acquire) == session
        {
            slot.store(snap);
            self.bump_generation();
        }
    }

    fn notify_shutdown(&self) {
        {
            let _g = self.timer_lock.lock();
            self.timer_cv.notify_all();
        }
        {
            let _g = self.proc_lock.lock();
            self.proc_cv.notify_all();
        }
        {
            let _g = self.smart_state.lock();
            self.smart_cv.notify_all();
        }
    }
}

pub struct SamplerEngine {
    core_slot: Arc<LatestSlot<CoreDomainSnapshot>>,
    hw_slot: Arc<LatestSlot<HardwareDomainSnapshot>>,
    proc_slot: Arc<LatestSlot<Reading<ProcessSnapshot>>>,
    smart_slot: Arc<LatestSlot<Reading<SmartSnapshot>>>,
    smart_handle: Mutex<Option<JoinHandle<()>>>,
    history: Arc<Mutex<HistorySeries>>,
    control: Arc<SharedControl>,
    handles: Vec<JoinHandle<()>>,
    pub host_arch: String,
    pub os_version: String,
    pub interval: Duration,
}

impl SamplerEngine {
    pub fn start(interval: Duration) -> Self {
        let core_slot = Arc::new(LatestSlot::new(Some(CoreDomainSnapshot::warming_up())));
        let hw_slot = Arc::new(LatestSlot::new(Some(HardwareDomainSnapshot::warming_up())));
        let proc_slot = Arc::new(LatestSlot::new(Some(Reading::WarmingUp)));
        let smart_slot = Arc::new(LatestSlot::new(None));
        let history = Arc::new(Mutex::new(HistorySeries::new()));
        let init_ms = interval.as_millis().clamp(250, 60_000) as u64;
        let control = Arc::new(SharedControl::new(init_ms));

        let mut handles = Vec::with_capacity(3);

        // 1. Core domain thread: CPU, Memory, Network, Disk I/O
        {
            let slot = Arc::clone(&core_slot);
            let hist = Arc::clone(&history);
            let ctrl = Arc::clone(&control);
            handles.push(
                thread::Builder::new()
                    .name("istat-core".into())
                    .spawn(move || {
                        let mut cpu = MachCpuSampler::new();
                        let mem = MachMemorySampler::new();
                        let mut net = SysctlNetworkSampler::new();
                        let mut disk = IoKitDiskSampler::new();

                        // Initial baseline immediately
                        let snap = CoreDomainSnapshot {
                            cpu: cpu.sample(),
                            memory: mem.sample(),
                            network: net.sample(),
                            disks: disk.sample(),
                        };
                        if let Ok(mut h) = hist.lock() {
                            h.push_core(&snap);
                        }
                        slot.store(snap);
                        ctrl.bump_generation();

                        // Quick warm-up tick after 250ms so user sees first real delta promptly
                        let ver0 = ctrl.core_interval_ver.load(Ordering::Acquire);
                        let warmup_deadline = Instant::now() + interval.min(Duration::from_millis(250));
                        ctrl.wait_core_until(warmup_deadline, ver0);

                        let mut next_tick = Instant::now();
                        while !ctrl.shutdown.load(Ordering::Acquire) {
                            let ver = ctrl.core_interval_ver.load(Ordering::Acquire);
                            let cur_interval =
                                Duration::from_millis(ctrl.core_interval_ms.load(Ordering::Acquire));

                            let snap = CoreDomainSnapshot {
                                cpu: cpu.sample(),
                                memory: mem.sample(),
                                network: net.sample(),
                                disks: disk.sample(),
                            };
                            if let Ok(mut h) = hist.lock() {
                                h.push_core(&snap);
                            }
                            slot.store(snap);
                            ctrl.bump_generation();

                            let now = Instant::now();
                            next_tick += cur_interval;
                            if next_tick <= now {
                                next_tick = now + cur_interval;
                            }
                            ctrl.wait_core_until(next_tick, ver);
                            if ctrl.core_interval_ver.load(Ordering::Acquire) != ver {
                                next_tick = Instant::now();
                            }
                        }
                    })
                    .expect("spawn istat-core thread"),
            );
        }

        // 2. Hardware domain thread with exact tick-aligned cadences (3s GPU/IOReport, 6s Power/Wi-Fi/Thermal, 9s Bluetooth HID)
        {
            let slot = Arc::clone(&hw_slot);
            let ctrl = Arc::clone(&control);
            let hw_interval = Duration::from_secs(3);
            handles.push(
                thread::Builder::new()
                    .name("istat-hw".into())
                    .spawn(move || {
                        let battery = IoKitBatterySampler::new();
                        let gpu = IoAcceleratorGpuSampler::new();
                        let mut ioreport = IoReportSampler::new();
                        let wifi = CoreWlanWifiSampler::new();
                        let mut bt = IoKitBluetoothSampler::new();
                        let mut hw = HardwareSampler::new(ioreport.capability_detail());

                        let mut cached_power = battery.sample();
                        let mut cached_wifi = wifi.sample();
                        let mut cached_hw = hw.sample();
                        let mut cached_bt = bt.sample_with_cancel(|| ctrl.shutdown.load(Ordering::Acquire));

                        // Immediate initial baseline
                        let snap = HardwareDomainSnapshot {
                            power: cached_power.clone(),
                            gpu: gpu.sample(),
                            soc: ioreport.sample(),
                            wifi: cached_wifi.clone(),
                            bluetooth: cached_bt.clone(),
                            hardware: cached_hw.clone(),
                        };
                        slot.store(snap);
                        ctrl.bump_generation();

                        // Quick 300ms warm-up so Apple Silicon IOReport gets its first real delta promptly
                        ctrl.wait_timer_until(Instant::now() + Duration::from_millis(300));

                        let mut next_tick = Instant::now();
                        let mut tick_count: u64 = 0;
                        while !ctrl.shutdown.load(Ordering::Acquire) {
                            if tick_count > 0 && tick_count % 2 == 0 {
                                cached_power = battery.sample();
                                cached_wifi = wifi.sample();
                                cached_hw = hw.sample();
                            }
                            if tick_count > 0 && tick_count % 3 == 0 {
                                cached_bt =
                                    bt.sample_with_cancel(|| ctrl.shutdown.load(Ordering::Acquire));
                            }
                            let snap = HardwareDomainSnapshot {
                                power: cached_power.clone(),
                                gpu: gpu.sample(),
                                soc: ioreport.sample(),
                                wifi: cached_wifi.clone(),
                                bluetooth: cached_bt.clone(),
                                hardware: cached_hw.clone(),
                            };
                            slot.store(snap);
                            ctrl.bump_generation();

                            tick_count = tick_count.wrapping_add(1);
                            let now = Instant::now();
                            next_tick += hw_interval;
                            if next_tick <= now {
                                next_tick = now + hw_interval;
                            }
                            ctrl.wait_timer_until(next_tick);
                        }
                    })
                    .expect("spawn istat-hw thread"),
            );
        }

        // 3. On-demand Process scanner thread with session-epoch cancellation
        {
            let slot = Arc::clone(&proc_slot);
            let ctrl = Arc::clone(&control);
            let proc_interval = interval.max(Duration::from_secs(1));
            handles.push(
                thread::Builder::new()
                    .name("istat-proc".into())
                    .spawn(move || {
                        let mut sampler = LibprocProcessSampler::new();
                        let mut current_session: Option<u64> = None;

                        while !ctrl.shutdown.load(Ordering::Acquire) {
                            if !ctrl.process_active.load(Ordering::Acquire) {
                                if current_session.is_some() {
                                    sampler.clear_baseline();
                                    current_session = None;
                                }
                                ctrl.wait_proc_until_active();
                                continue;
                            }

                            let session = ctrl.process_session.load(Ordering::Acquire);
                            let is_cancelled = || {
                                ctrl.shutdown.load(Ordering::Acquire)
                                    || !ctrl.process_active.load(Ordering::Acquire)
                                    || ctrl.process_session.load(Ordering::Acquire) != session
                            };

                            if current_session != Some(session) {
                                sampler.clear_baseline();
                                current_session = Some(session);

                                // First baseline capture (scan outside lock, publish serialized under proc_lock)
                                if let Some(first) = sampler.sample_with_cancel(&is_cancelled) {
                                    ctrl.publish_proc_if_current(session, &slot, first);
                                }
                                ctrl.wait_proc_until(
                                    Instant::now() + Duration::from_millis(300),
                                    session,
                                );
                                if is_cancelled() {
                                    continue;
                                }
                            }

                            if let Some(snap) = sampler.sample_with_cancel(&is_cancelled) {
                                ctrl.publish_proc_if_current(session, &slot, snap);
                            }
                            ctrl.wait_proc_until(Instant::now() + proc_interval, session);
                        }
                    })
                    .expect("spawn istat-proc thread"),
            );
        }

        Self {
            core_slot,
            hw_slot,
            proc_slot,
            smart_slot,
            smart_handle: Mutex::new(None),
            history,
            control,
            handles,
            host_arch: host_arch(),
            os_version: os_version(),
            interval,
        }
    }

    /// Lazily spawns the serialized SMART worker thread on first request and queues at most one query.
    pub fn trigger_smart_refresh(&self) {
        if self.control.shutdown.load(Ordering::Acquire) {
            return;
        }
        {
            let Ok(mut handle_guard) = self.smart_handle.lock() else {
                return;
            };
            if handle_guard.is_none() {
                let slot = Arc::clone(&self.smart_slot);
                let ctrl = Arc::clone(&self.control);
                match thread::Builder::new()
                    .name("istat-smart".into())
                    .spawn(move || {
                        loop {
                            {
                                let Ok(mut st) = ctrl.smart_state.lock() else {
                                    break;
                                };
                                while !ctrl.shutdown.load(Ordering::Acquire) && !st.pending {
                                    match ctrl.smart_cv.wait(st) {
                                        Ok(g) => st = g,
                                        Err(e) => st = e.into_inner(),
                                    }
                                }
                                if ctrl.shutdown.load(Ordering::Acquire) {
                                    st.pending = false;
                                    st.in_flight = false;
                                    break;
                                }
                                st.pending = false;
                                st.in_flight = true;
                            }
                            ctrl.bump_smart_generation();

                            let snap = query_nvme_smart_all();
                            if !ctrl.shutdown.load(Ordering::Acquire) {
                                slot.store(Reading::Valid(Sample::now(
                                    snap,
                                    None,
                                    "iokit:NVMeSMARTLib",
                                )));
                            }

                            if let Ok(mut st) = ctrl.smart_state.lock() {
                                st.in_flight = false;
                            }
                            ctrl.bump_smart_generation();
                        }
                    })
                {
                    Ok(jh) => *handle_guard = Some(jh),
                    Err(e) => {
                        self.smart_slot.store(Reading::Unavailable {
                            reason: UnavailableReason::ReadFailed(format!(
                                "failed to start SMART worker: {e}"
                            )),
                        });
                        self.control.bump_smart_generation();
                        return;
                    }
                }
            }
        }

        if let Ok(mut st) = self.control.smart_state.lock() {
            if !st.in_flight && !st.pending {
                st.pending = true;
                self.control.smart_cv.notify_one();
                self.control.bump_smart_generation();
            }
        }
    }

    pub fn smart_generation(&self) -> u64 {
        self.control.smart_generation.load(Ordering::Acquire)
    }

    pub fn smart_snapshot(&self) -> Option<Arc<Reading<SmartSnapshot>>> {
        self.smart_slot.load()
    }

    pub fn smart_in_flight(&self) -> bool {
        self.control
            .smart_state
            .lock()
            .map(|st| st.in_flight || st.pending)
            .unwrap_or(false)
    }

    pub fn set_interval(&mut self, interval: Duration) {
        let clamped_ms = interval.as_millis().clamp(250, 60_000) as u64;
        self.interval = Duration::from_millis(clamped_ms);
        self.control
            .core_interval_ms
            .store(clamped_ms, Ordering::Release);
        self.control.core_interval_ver.fetch_add(1, Ordering::AcqRel);
        if let Ok(_g) = self.control.timer_lock.lock() {
            self.control.timer_cv.notify_all();
        }
        self.control.bump_generation();
    }

    pub fn generation(&self) -> u64 {
        self.control.generation.load(Ordering::Acquire)
    }

    pub fn set_process_active(&self, active: bool) {
        let Ok(_guard) = self.control.proc_lock.lock() else {
            return;
        };
        let prev = self.control.process_active.swap(active, Ordering::AcqRel);
        if prev != active {
            self.control.process_session.fetch_add(1, Ordering::AcqRel);
            // Invalidate stale snapshot atomically under proc_lock before waking worker
            self.proc_slot.store(Reading::WarmingUp);
            self.control.bump_generation();
            self.control.proc_cv.notify_all();
        }
    }

    pub fn core_snapshot(&self) -> Arc<CoreDomainSnapshot> {
        self.core_slot
            .load()
            .unwrap_or_else(|| Arc::new(CoreDomainSnapshot::warming_up()))
    }

    pub fn hardware_snapshot(&self) -> Arc<HardwareDomainSnapshot> {
        self.hw_slot
            .load()
            .unwrap_or_else(|| Arc::new(HardwareDomainSnapshot::warming_up()))
    }

    pub fn process_snapshot(&self) -> Arc<Reading<ProcessSnapshot>> {
        self.proc_slot
            .load()
            .unwrap_or_else(|| Arc::new(Reading::WarmingUp))
    }

    pub fn history_clone(&self) -> HistorySeries {
        self.history
            .lock()
            .map(|h| h.clone())
            .unwrap_or_else(|_| HistorySeries::new())
    }

    pub fn stop(&mut self) {
        self.control.shutdown.store(true, Ordering::Release);
        self.control.notify_shutdown();
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
        if let Ok(mut guard) = self.smart_handle.lock() {
            if let Some(h) = guard.take() {
                let _ = h.join();
            }
        }
    }
}

impl Drop for SamplerEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Synchronous two-sample collection for `--once` / `--json` CLI modes with explicit measurement window.
pub fn collect_once(window: Duration, include_processes: bool) -> FullSnapshot {
    let mut cpu = MachCpuSampler::new();
    let mem = MachMemorySampler::new();
    let mut net = SysctlNetworkSampler::new();
    let mut disk = IoKitDiskSampler::new();
    let battery = IoKitBatterySampler::new();
    let gpu = IoAcceleratorGpuSampler::new();
    let mut ioreport = IoReportSampler::new();
    let wifi = CoreWlanWifiSampler::new();
    let mut bt = IoKitBluetoothSampler::new();
    let mut hw = HardwareSampler::new(ioreport.capability_detail());
    let mut proc_sampler = if include_processes {
        Some(LibprocProcessSampler::new())
    } else {
        None
    };

    let _ = cpu.sample();
    let _ = net.sample();
    let _ = disk.sample();
    let _ = ioreport.sample();
    if let Some(ref mut ps) = proc_sampler {
        let _ = ps.sample();
    }

    thread::sleep(window);

    let core = CoreDomainSnapshot {
        cpu: cpu.sample(),
        memory: mem.sample(),
        network: net.sample(),
        disks: disk.sample(),
    };
    let hardware = HardwareDomainSnapshot {
        power: battery.sample(),
        gpu: gpu.sample(),
        soc: ioreport.sample(),
        wifi: wifi.sample(),
        bluetooth: bt.sample(),
        hardware: hw.sample(),
    };
    let processes = proc_sampler.as_mut().map(|ps| ps.sample());

    let assembled_at_unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);

    FullSnapshot {
        host_arch: host_arch(),
        os_version: os_version(),
        assembled_at_unix_ms,
        core,
        hardware,
        processes,
    }
}
