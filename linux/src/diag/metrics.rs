//! Metrics counters and the 1 Hz system sampler.
//!
//! The data plane only touches atomic counters; nothing in the frame path
//! formats, allocates, or locks a mutex. A single sampler thread turns the
//! counters plus `/proc` and `/sys` into an immutable [`Snapshot`] once per
//! second, and the TUI or headless printer reads only that snapshot.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use crate::ffi;
use crate::net::protocol::StreamParams;

/// Upper bound on reported cores; `/proc/stat` beyond this is ignored.
pub const CPU_CORES_MAX: usize = 128;

/// One published diagnostics snapshot. All text-free; the TUI formats.
#[derive(Clone, Debug)]
pub struct Snapshot {
    /// Wall-clock milliseconds when the snapshot was taken.
    pub published_millis: i64,
    /// Frames received from the network in the last second.
    pub fps_receive: u32,
    /// Frames the pipeline accepted in the last second.
    pub fps_decode: u32,
    /// Frames the sink branch consumed in the last second.
    pub fps_sink: u32,
    /// Stream bitrate in the last second, kbps.
    pub bitrate_kbps: u32,
    /// Pipeline queue depth at publish time.
    pub queue_depth: u32,
    /// Pipeline queue capacity.
    pub queue_capacity: u32,
    /// Frames dropped in the last second.
    pub frames_dropped_second: u32,
    /// Frames dropped since start or reset.
    pub frames_dropped_total: u64,
    /// Completed sessions since start; one per successful handshake.
    pub session_count: u64,
    /// Round-trip time of the latest answered PING, milliseconds.
    pub rtt_ms: u32,
    /// Receive-to-sink latency estimate, milliseconds.
    pub latency_ms_estimate: u32,
    /// Per-core CPU percent, only `core_count` entries meaningful.
    pub cpu_percent: [u32; CPU_CORES_MAX],
    /// Number of cores reported.
    pub core_count: usize,
    /// Process-available memory minus free, MiB.
    pub memory_used_mb: u32,
    /// Total rx throughput across physical interfaces, Mbps.
    pub net_rx_mbps: f32,
    /// Battery percent when a battery is present.
    pub battery_percent: Option<u8>,
    /// Battery temperature, Celsius, when reported.
    pub battery_temp_c: Option<f32>,
    /// `true` when any mains supply is online.
    pub power_ac: bool,
    /// Highest thermal zone temperature, Celsius, when reported.
    pub thermal_max_c: Option<f32>,
    /// Recording write rate in the last second, Mbps.
    pub record_mbps: f32,
    /// Recording state reported by the pipeline.
    pub record_active: bool,
    /// Free space in the recording directory, GiB, when configured.
    pub free_storage_gb: Option<f32>,
    /// Current stream parameters, when a session is live.
    pub stream_params: Option<StreamParams>,
    /// Lines currently retained in the log ring.
    pub log_lines: u32,
}

impl Snapshot {
    /// A snapshot with all-zero counters, used before the first sample.
    #[must_use]
    pub fn empty() -> Self {
        Snapshot {
            published_millis: 0,
            fps_receive: 0,
            fps_decode: 0,
            fps_sink: 0,
            bitrate_kbps: 0,
            queue_depth: 0,
            queue_capacity: 0,
            frames_dropped_second: 0,
            frames_dropped_total: 0,
            session_count: 0,
            rtt_ms: 0,
            latency_ms_estimate: 0,
            cpu_percent: [0; CPU_CORES_MAX],
            core_count: 0,
            memory_used_mb: 0,
            net_rx_mbps: 0.0,
            battery_percent: None,
            battery_temp_c: None,
            power_ac: false,
            thermal_max_c: None,
            record_mbps: 0.0,
            record_active: false,
            free_storage_gb: None,
            stream_params: None,
            log_lines: 0,
        }
    }
}

/// Atomic counters shared by all threads.
///
/// Every field is a plain atomic; no locks, no allocation, no formatting.
pub struct MetricsHub {
    frames_received: AtomicU64,
    frames_decoded: AtomicU64,
    frames_sink: AtomicU64,
    frames_dropped: AtomicU64,
    keyframes: AtomicU64,
    bytes_received: AtomicU64,
    session_count: AtomicU64,
    control_received: AtomicU64,
    control_sent: AtomicU64,
    rtt_us: AtomicU64,
    latency_us: AtomicU64,
    queue_depth: AtomicU64,
    recording_bytes: AtomicU64,
    record_active: AtomicBool,
    queue_capacity: AtomicU8,
}

impl MetricsHub {
    /// Creates a zeroed hub.
    #[must_use]
    pub fn new() -> Self {
        MetricsHub {
            frames_received: AtomicU64::new(0),
            frames_decoded: AtomicU64::new(0),
            frames_sink: AtomicU64::new(0),
            frames_dropped: AtomicU64::new(0),
            keyframes: AtomicU64::new(0),
            bytes_received: AtomicU64::new(0),
            session_count: AtomicU64::new(0),
            control_received: AtomicU64::new(0),
            control_sent: AtomicU64::new(0),
            rtt_us: AtomicU64::new(0),
            latency_us: AtomicU64::new(0),
            queue_depth: AtomicU64::new(0),
            recording_bytes: AtomicU64::new(0),
            record_active: AtomicBool::new(false),
            queue_capacity: AtomicU8::new(0),
        }
    }

    /// Counts one received frame of `frame_bytes`.
    pub fn count_frame_received(&self, frame_bytes: u64) {
        self.frames_received.fetch_add(1, Ordering::Relaxed);
        self.bytes_received.fetch_add(frame_bytes, Ordering::Relaxed);
    }

    /// Counts one frame accepted by the pipeline.
    pub fn count_frame_decoded(&self) {
        self.frames_decoded.fetch_add(1, Ordering::Relaxed);
    }

    /// Counts one frame consumed by the sink branch.
    pub fn count_frame_sink(&self) {
        self.frames_sink.fetch_add(1, Ordering::Relaxed);
    }

    /// Counts one keyframe received.
    pub fn count_keyframe(&self) {
        self.keyframes.fetch_add(1, Ordering::Relaxed);
    }

    /// Counts one dropped frame.
    pub fn count_frame_dropped(&self) {
        self.frames_dropped.fetch_add(1, Ordering::Relaxed);
    }

    /// Counts one completed handshake.
    pub fn count_session(&self) {
        self.session_count.fetch_add(1, Ordering::Relaxed);
    }

    /// Counts one received control message.
    pub fn count_control_received(&self) {
        self.control_received.fetch_add(1, Ordering::Relaxed);
    }

    /// Counts one sent control message.
    pub fn count_control_sent(&self) {
        self.control_sent.fetch_add(1, Ordering::Relaxed);
    }

    /// Publishes the latest PING round-trip time.
    pub fn publish_rtt_us(&self, rtt_us: u64) {
        self.rtt_us.store(rtt_us.min(u32::MAX as u64) as u64, Ordering::Relaxed);
    }

    /// Publishes the latest receive-to-sink latency estimate.
    pub fn publish_latency_us(&self, latency_us: u64) {
        self.latency_us.store(latency_us.min(u32::MAX as u64), Ordering::Relaxed);
    }

    /// Publishes the current pipeline queue depth.
    pub fn publish_queue_depth(&self, queue_depth: u32) {
        self.queue_depth.store(u64::from(queue_depth), Ordering::Relaxed);
    }

    /// Counts one frame entering the pipeline queue.
    pub fn frame_queued(&self) {
        self.queue_depth.fetch_add(1, Ordering::Relaxed);
    }

    /// Counts one frame leaving the pipeline queue.
    pub fn frame_dequeued(&self) {
        self.queue_depth.fetch_sub(1, Ordering::Relaxed);
    }

    /// Records `bytes` written by the recording branch.
    pub fn count_recording_bytes(&self, bytes: u64) {
        self.recording_bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    /// Publishes the pipeline recording state.
    pub fn publish_record_active(&self, active: bool) {
        self.record_active.store(active, Ordering::Relaxed);
    }

    /// Publishes the pipeline queue capacity for display.
    pub fn publish_queue_capacity(&self, queue_capacity: u8) {
        self.queue_capacity.store(queue_capacity, Ordering::Relaxed);
    }

    /// Returns frames received since start or reset.
    #[must_use]
    pub fn frames_received(&self) -> u64 {
        self.frames_received.load(Ordering::Relaxed)
    }

    /// Returns frames accepted by the pipeline since start or reset.
    #[must_use]
    pub fn frames_decoded(&self) -> u64 {
        self.frames_decoded.load(Ordering::Relaxed)
    }

    /// Returns frames consumed by the sink branch since start or reset.
    #[must_use]
    pub fn frames_sink(&self) -> u64 {
        self.frames_sink.load(Ordering::Relaxed)
    }

    /// Returns frames dropped since start or reset.
    #[must_use]
    pub fn frames_dropped(&self) -> u64 {
        self.frames_dropped.load(Ordering::Relaxed)
    }

    /// Returns the current PING round-trip time, microseconds.
    #[must_use]
    pub fn rtt_us(&self) -> u64 {
        self.rtt_us.load(Ordering::Relaxed)
    }

    /// Zeroes the cumulative counters, as requested by the TUI `s` key.
    pub fn reset_counters(&self) {
        for counter in [
            &self.frames_received,
            &self.frames_decoded,
            &self.frames_sink,
            &self.frames_dropped,
            &self.keyframes,
            &self.bytes_received,
            &self.session_count,
            &self.control_received,
            &self.control_sent,
        ] {
            counter.store(0, Ordering::Relaxed);
        }
    }

    /// Reads the counters needed to build a snapshot delta.
    fn counters(&self) -> Counters {
        Counters {
            frames_received: self.frames_received.load(Ordering::Relaxed),
            frames_decoded: self.frames_decoded.load(Ordering::Relaxed),
            frames_sink: self.frames_sink.load(Ordering::Relaxed),
            frames_dropped: self.frames_dropped.load(Ordering::Relaxed),
            bytes_received: self.bytes_received.load(Ordering::Relaxed),
            session_count: self.session_count.load(Ordering::Relaxed),
            recording_bytes: self.recording_bytes.load(Ordering::Relaxed),
        }
    }
}

impl Default for MetricsHub {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy)]
struct Counters {
    frames_received: u64,
    frames_decoded: u64,
    frames_sink: u64,
    frames_dropped: u64,
    bytes_received: u64,
    session_count: u64,
    recording_bytes: u64,
}

/// The store of the newest snapshot for readers.
#[derive(Debug, Default)]
pub struct SnapshotStore {
    snapshot: Mutex<Snapshot>,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self::empty()
    }
}

impl SnapshotStore {
    /// Creates a store holding an empty snapshot.
    #[must_use]
    pub fn new() -> Self {
        SnapshotStore {
            snapshot: Mutex::new(Snapshot::empty()),
        }
    }

    /// Publishes `snapshot` for all readers.
    pub fn publish(&self, snapshot: Snapshot) {
        *self.snapshot.lock().expect("snapshot lock is not poisoned") = snapshot;
    }

    /// Returns the newest snapshot.
    #[must_use]
    pub fn latest(&self) -> Snapshot {
        self.snapshot
            .lock()
            .expect("snapshot lock is not poisoned")
            .clone()
    }
}

/// Runs the 1 Hz sampler until `shutdown` is set, publishing into `store`.
///
/// `stream_params_provider` lets the pipeline report the live caps, and
/// `log_lines_provider` reports the log ring usage.
pub fn run_sampler(
    metrics: &MetricsHub,
    store: &SnapshotStore,
    recording_directory: Option<&std::path::Path>,
    shutdown: &AtomicBool,
    stream_params_provider: impl Fn() -> Option<StreamParams> + Send + 'static,
    log_lines_provider: impl Fn() -> u32 + Send + 'static,
) {
    let context = SamplerContext {
        metrics,
        recording_directory,
        stream_params: &stream_params_provider,
        log_lines: &log_lines_provider,
    };
    let mut system = SystemSample::initial();
    let mut previous_counters = metrics.counters();
    while !shutdown.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_secs(1));
        let counters = metrics.counters();
        let current_system = SystemSample::read();
        let snapshot = build_snapshot(
            &context,
            &previous_counters,
            &counters,
            &system,
            &current_system,
        );
        store.publish(snapshot);
        previous_counters = counters;
        system = current_system;
    }
}

/// Everything the snapshot builder needs that is not a counter sample.
struct SamplerContext<'a> {
    metrics: &'a MetricsHub,
    recording_directory: Option<&'a std::path::Path>,
    stream_params: &'a (dyn Fn() -> Option<StreamParams>),
    log_lines: &'a (dyn Fn() -> u32),
}

fn build_snapshot(
    context: &SamplerContext<'_>,
    previous: &Counters,
    current: &Counters,
    previous_system: &SystemSample,
    current_system: &SystemSample,
) -> Snapshot {
    let metrics = context.metrics;
    let mut cpu_percent = [0u32; CPU_CORES_MAX];
    let core_count = current_system.core_count.min(CPU_CORES_MAX);
    for core_index in 0..core_count {
        cpu_percent[core_index] = core_percent(previous_system, current_system, core_index);
    }
    let bytes_delta = current.bytes_received.saturating_sub(previous.bytes_received);
    let queue_depth = u32::try_from(metrics.queue_depth.load(Ordering::Relaxed)).unwrap_or(0);
    let queue_capacity = u32::from(metrics.queue_capacity.load(Ordering::Relaxed));
    Snapshot {
        published_millis: crate::time_util::epoch_millis_now().unwrap_or_default(),
        fps_receive: u32::try_from(current.frames_received - previous.frames_received)
            .unwrap_or(u32::MAX),
        fps_decode: u32::try_from(current.frames_decoded - previous.frames_decoded)
            .unwrap_or(u32::MAX),
        fps_sink: u32::try_from(current.frames_sink - previous.frames_sink).unwrap_or(u32::MAX),
        bitrate_kbps: u32::try_from(bytes_delta * 8 / 1000).unwrap_or(u32::MAX),
        queue_depth,
        queue_capacity,
        frames_dropped_second: u32::try_from(current.frames_dropped - previous.frames_dropped)
            .unwrap_or(u32::MAX),
        frames_dropped_total: current.frames_dropped,
        session_count: current.session_count,
        rtt_ms: u32::try_from(metrics.rtt_us() / 1000).unwrap_or(0),
        latency_ms_estimate: u32::try_from(
            metrics
                .latency_us
                .load(Ordering::Relaxed)
                .saturating_div(1000),
        )
        .unwrap_or(0),
        cpu_percent,
        core_count,
        memory_used_mb: current_system.memory_used_mb,
        net_rx_mbps: rx_mbps_delta(previous_system, current_system),
        battery_percent: current_system.battery_percent,
        battery_temp_c: current_system.battery_temp_c,
        power_ac: current_system.power_ac,
        thermal_max_c: current_system.thermal_max_c,
        record_mbps: record_mbps(previous, current),
        record_active: metrics.record_active.load(Ordering::Relaxed),
        free_storage_gb: context.recording_directory.and_then(|directory| {
            ffi::statvfs_free_bytes(directory)
                .ok()
                .map(|bytes| bytes as f32 / (1024.0 * 1024.0 * 1024.0))
        }),
        stream_params: (context.stream_params)(),
        log_lines: (context.log_lines)(),
    }
}

fn record_mbps(previous: &Counters, current: &Counters) -> f32 {
    let bytes_delta = current.recording_bytes.saturating_sub(previous.recording_bytes);
    bytes_delta as f32 * 8.0 / 1_000_000.0
}

fn core_percent(previous: &SystemSample, current: &SystemSample, core_index: usize) -> u32 {
    let previous_idle = previous.idle_ticks[core_index];
    let current_idle = current.idle_ticks[core_index];
    let previous_total = previous.total_ticks[core_index];
    let current_total = current.total_ticks[core_index];
    let total_delta = current_total.saturating_sub(previous_total);
    if total_delta == 0 {
        return 0;
    }
    let idle_delta = current_idle.saturating_sub(previous_idle);
    let busy_delta = total_delta - idle_delta.min(total_delta);
    ((busy_delta as u64 * 100) / total_delta as u64) as u32
}

fn rx_mbps_delta(previous: &SystemSample, current: &SystemSample) -> f32 {
    let bytes_delta = current.rx_bytes.saturating_sub(previous.rx_bytes);
    bytes_delta as f32 * 8.0 / 1_000_000.0
}

/// One reading of the `/proc` and `/sys` state the sampler needs.
#[derive(Clone)]
struct SystemSample {
    idle_ticks: Vec<u64>,
    total_ticks: Vec<u64>,
    core_count: usize,
    memory_used_mb: u32,
    rx_bytes: u64,
    battery_percent: Option<u8>,
    battery_temp_c: Option<f32>,
    power_ac: bool,
    thermal_max_c: Option<f32>,
}

impl SystemSample {
    fn initial() -> Self {
        let mut sample = SystemSample::read();
        // The first read has no baseline; present zeros for one second
        // rather than a 100% spike from a bogus delta.
        sample.idle_ticks.iter_mut().for_each(|tick| *tick = 0);
        sample.total_ticks.iter_mut().for_each(|tick| *tick = 0);
        sample.rx_bytes = 0;
        sample
    }

    fn read() -> Self {
        let (idle_ticks, total_ticks) = read_cpu_ticks();
        SystemSample {
            core_count: idle_ticks.len(),
            idle_ticks,
            total_ticks,
            memory_used_mb: read_memory_used_mb(),
            rx_bytes: read_rx_bytes(),
            battery_percent: read_battery_percent(),
            battery_temp_c: read_battery_temp_c(),
            power_ac: read_power_ac(),
            thermal_max_c: read_thermal_max_c(),
        }
    }
}

/// Parses per-core `idle` and `total` jiffies from `/proc/stat`.
fn read_cpu_ticks() -> (Vec<u64>, Vec<u64>) {
    let text = read_small_file("/proc/stat");
    let mut idle_ticks = Vec::new();
    let mut total_ticks = Vec::new();
    for line in text.split('\n') {
        if !line.starts_with("cpu") || line.starts_with("cpu ") {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        // One label plus at least four counter fields is a real cpuN line.
        if fields.len() < 5 {
            continue;
        }
        let mut total = 0u64;
        let mut idle = 0u64;
        for (field_index, field) in fields.iter().skip(1).enumerate() {
            let value = field.parse::<u64>().unwrap_or(0);
            total = total.saturating_add(value);
            // Fields 3 and 4 are `idle` and `iowait`.
            if field_index == 3 || field_index == 4 {
                idle = idle.saturating_add(value);
            }
        }
        idle_ticks.push(idle);
        total_ticks.push(total);
        if idle_ticks.len() >= CPU_CORES_MAX {
            break;
        }
    }
    (idle_ticks, total_ticks)
}

/// Reads used memory, MiB, from `/proc/meminfo`.
fn read_memory_used_mb() -> u32 {
    let text = read_small_file("/proc/meminfo");
    let mut total_kb = 0u64;
    let mut available_kb = 0u64;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest.trim().trim_end_matches(" kB").parse().unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            available_kb = rest.trim().trim_end_matches(" kB").parse().unwrap_or(0);
        }
    }
    u32::try_from(total_kb.saturating_sub(available_kb) / 1024).unwrap_or(0)
}

/// Sums receive bytes over all interfaces except the loopback.
fn read_rx_bytes() -> u64 {
    let text = read_small_file("/proc/net/dev");
    let mut rx_bytes = 0u64;
    for line in text.lines().skip(2) {
        let Some((name_part, counters_part)) = line.split_once(':') else {
            continue;
        };
        let name = name_part.trim();
        if name == "lo" {
            continue;
        }
        let mut fields = counters_part.split_whitespace();
        if let Some(first) = fields.next() {
            rx_bytes = rx_bytes.saturating_add(first.parse().unwrap_or(0));
        }
    }
    rx_bytes
}

/// Reads battery percent from `/sys/class/power_supply`.
fn read_battery_percent() -> Option<u8> {
    for supply in power_supply_names("Battery") {
        let capacity_text = read_small_file(&format!("/sys/class/power_supply/{supply}/capacity"));
        if let Ok(percent) = capacity_text.trim().parse::<u8>() {
            if percent <= 100 {
                return Some(percent);
            }
        }
    }
    None
}

/// Reads battery temperature, Celsius, from `/sys/class/power_supply`.
fn read_battery_temp_c() -> Option<f32> {
    for supply in power_supply_names("Battery") {
        let text = read_small_file(&format!("/sys/class/power_supply/{supply}/temp"));
        if let Ok(milli_c) = text.trim().parse::<f32>() {
            return Some(milli_c / 10.0);
        }
    }
    None
}

/// Returns `true` when any mains supply reports online.
fn read_power_ac() -> bool {
    for supply in power_supply_names("Mains") {
        let text = read_small_file(&format!("/sys/class/power_supply/{supply}/online"));
        if text.trim() == "1" {
            return true;
        }
    }
    false
}

/// Lists power supplies of `kind_text`, sorted for stable iteration.
fn power_supply_names(kind_text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") else {
        return names;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let type_text = read_small_file(&format!(
            "/sys/class/power_supply/{name}/type"
        ));
        if type_text.trim() == kind_text {
            names.push(name);
        }
    }
    names.sort();
    names
}

/// Returns the highest thermal zone temperature, Celsius.
fn read_thermal_max_c() -> Option<f32> {
    let mut max_c = None;
    let Ok(entries) = std::fs::read_dir("/sys/class/thermal") else {
        return None;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("thermal_zone") {
            continue;
        }
        let text = read_small_file(&format!("/sys/class/thermal/{name}/temp"));
        if let Ok(milli_c) = text.trim().parse::<f32>() {
            let celsius = milli_c / 1000.0;
            max_c = Some(max_c.map_or(celsius, |current: f32| current.max(celsius)));
        }
    }
    max_c
}

/// Reads a small sysfs/procfs file fully; errors become an empty string.
fn read_small_file(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::{MetricsHub, SnapshotStore};

    #[test]
    fn counters_accumulate_and_reset() {
        let hub = MetricsHub::new();
        hub.count_frame_received(1000);
        hub.count_frame_received(23);
        assert_eq!(hub.frames_received(), 2);
        hub.reset_counters();
        assert_eq!(hub.frames_received(), 0);
    }

    #[test]
    fn snapshot_store_publishes_latest() {
        let store = SnapshotStore::new();
        assert_eq!(store.latest().fps_receive, 0);
        let mut snapshot = super::Snapshot::empty();
        snapshot.fps_receive = 31;
        store.publish(snapshot);
        assert_eq!(store.latest().fps_receive, 31);
    }

    #[test]
    fn proc_stat_parser_reads_real_cores() {
        let (idle_ticks, total_ticks) = super::read_cpu_ticks();
        assert!(!idle_ticks.is_empty(), "the test host has at least one core");
        assert_eq!(idle_ticks.len(), total_ticks.len());
    }

    #[test]
    fn meminfo_parser_is_bounded() {
        let used_mb = super::read_memory_used_mb();
        assert!(used_mb < 1_000_000, "memory reading is plausible: {used_mb}");
    }
}
